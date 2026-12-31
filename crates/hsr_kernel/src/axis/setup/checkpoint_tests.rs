//! The writer exits before the parent moves its .ckpt files to a different directory.
//! No fixture prefix, trace or other sidecar is passed to the reader by the writer.
use super::*;
use crate::axis::session::{Boundary, Session, Step};
use crate::simulator::strict::Reject;
use crate::vm::random::{RandomKind, RandomSource};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

#[allow(dead_code)]
mod axis_sources {
    use crate as hsr_kernel;
    include!("../../../tests/fixtures/axis_sources.rs");
}

const IDENTITY: &str = "554588df961c0d13cd68b274265f07024e89e4abbbde1b16e1ad31482780a029";

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
fn cold_checkpoint() {
    if let Some(dir) = env::var_os("HSR_CHECKPOINT_CHILD") {
        run_child(
            Path::new(&dir),
            env::var_os("HSR_CHECKPOINT_WRITE").is_some(),
        );
        return;
    }
    let root = env::temp_dir().join(format!("hsr-checkpoint-{}", std::process::id()));
    let (a, b) = (root.join("writer"), root.join("reader"));
    fs::create_dir(&root).unwrap();
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    let run = |dir: &Path, write| {
        let mut command = Command::new(env::current_exe().unwrap());
        command
            .args([
                "--ignored",
                "--nocapture",
                "--exact",
                "axis::setup::checkpoint_tests::cold_checkpoint",
            ])
            .env("RUST_MIN_STACK", "67108864")
            .env("HSR_CHECKPOINT_CHILD", dir)
            .env_remove("HSR_CHECKPOINT_WRITE");
        if write {
            command.env("HSR_CHECKPOINT_WRITE", "1");
        }
        let output = command.output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{text}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        for line in text.lines().filter(|s| s.starts_with("io ")) {
            println!("{line}");
        }
        let rows: Vec<_> = text
            .lines()
            .filter(|s| s.starts_with("cut "))
            .map(str::to_owned)
            .collect();
        assert!(
            !rows.is_empty(),
            "child did not exercise checkpoints: {text}"
        );
        rows
    };
    let expected = run(&a, true);
    for file in fs::read_dir(&a).unwrap() {
        let file = file.unwrap();
        assert_eq!(file.path().extension().unwrap(), "ckpt");
        fs::rename(file.path(), b.join(file.file_name())).unwrap();
    }
    fs::remove_dir(&a).unwrap();
    let actual = run(&b, false);
    for row in &actual {
        println!("{row}");
    }
    assert_eq!(actual, expected);
    fs::remove_dir_all(&root).unwrap();
}

fn evidence(name: &str, world: &Session<'_>, result: impl Serialize) {
    let snap = world.snapshot();
    let mut digest = Sha256::new();
    serde_json::to_writer(
        &mut digest,
        &json!([snap, world.trace(), world.first_zero_crit(), result]),
    )
    .unwrap();
    println!(
        "cut {name} tasks={} inputs={} cursor={} wave={} pending={:?} {:x}",
        world.task_count(),
        world.prefix().len(),
        snap.random_cursor,
        snap.wave,
        snap.pending_random.map(|p| p.id.kind),
        digest.finalize()
    );
}

fn advance_to_menu<'cfg>(world: &mut Session<'cfg>) -> Boundary<'cfg> {
    loop {
        match world.advance() {
            Boundary::Chance(p) => {
                world.resolve_random(&p.id, None).unwrap();
            }
            other => return other,
        }
    }
}

fn run_child(dir: &Path, write: bool) {
    let data = env::var_os("HSR_AXIS_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480"));
    let index = AbilityIndex::load_with_cache(&data, None).unwrap();
    let mut loader = GameDataLoader::with_ability_index(data, index.into());
    let peak: BattleInput = serde_json::from_str(include_str!(
        "../../../examples/axis480-peak-12-extreme-max.json"
    ))
    .unwrap();
    let moc = axis_sources::moc_30128041(peak.clone());
    let steps = axis_sources::peak_current_verdict();
    let mut scenarios = vec![
        (
            peak,
            71,
            steps,
            vec!["menu", "submitted", "enemy", "enemy2", "verdict"],
        ),
        (
            moc.clone(),
            117,
            vec![],
            vec!["root", "entry", "resolved", "wave", "auto", "script", "gap"],
        ),
    ];
    if let Some(path) = env::var_os("HSR_AXIS_FEEDBACK") {
        #[derive(Deserialize)]
        struct Recording {
            config: BattleInput,
            steps: Vec<Step>,
        }
        let file = PathBuf::from(path).join("moc-retarget-7f31ea53/recording.json");
        let rec: Recording = serde_json::from_slice(
            &fs::read(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display())),
        )
        .unwrap();
        assert_eq!(rec.steps.len(), 35);
        scenarios.push((rec.config, 117, rec.steps, vec!["retarget"]));
    }
    scenarios.push((moc, 117, vec![], vec!["on_add", "technique"]));
    for (config, seed, steps, names) in scenarios {
        if names[0] == "on_add" {
            let index = Arc::get_mut(loader.ability_index.as_mut().unwrap()).unwrap();
            for (ability, phase) in [
                ("StageAbility_BattleCommonRule", "OnAdd"),
                ("Avatar_Sparxie_00_SkillMazeInLevel", "OnStart"),
            ] {
                index.abilities.get_mut(ability).unwrap()[phase].as_array_mut().unwrap().insert(0,
                    json!({"$type":"RPG.GameCore.RandomConfig", "OddsList":[1,1], "TaskList":[[],[]]}));
            }
        }
        let mut prepared = config.prepare(&mut loader).unwrap();
        if !write {
            // A rebuild or prefix replay from this root cannot even start.
            prepared.sim.world.first_task_error = Some("poisoned pre-entry world".into());
            let gap = Session::from_prepared_before_entry(&prepared, seed, Default::default())
                .err()
                .unwrap();
            assert!(gap.detail.contains("poisoned"));
        }
        let cut = |name: &str, live: Option<&Session<'_>>| {
            let path = dir.join(format!("{name}.ckpt"));
            let start = std::time::Instant::now();
            let mut s = match live {
                Some(s) => {
                    s.save_checkpoint(&path, IDENTITY).unwrap();
                    s.fork()
                }
                None => Session::load_checkpoint(&prepared, &path, IDENTITY).unwrap(),
            };
            println!(
                "io {name} write={write} bytes={} elapsed={:?}",
                fs::metadata(&path).unwrap().len(),
                start.elapsed()
            );
            if name == "entry" && !write {
                let mut other = config.clone();
                other.max_turns += 1;
                let mut mismatched = prepared.clone();
                mismatched.config = &other;
                assert!(Session::load_checkpoint(&mismatched, &path, IDENTITY).is_err());
                assert!(Session::load_checkpoint(&prepared, &path, &"0".repeat(64)).is_err());
                let file = fs::read(&path).unwrap();
                assert!(s.save_checkpoint(&path, "invalid").is_err());
                assert_eq!(file, fs::read(&path).unwrap());
                // Recompute the digest so that inconsistent task depth reaches semantic validation.
                let mut data: ciborium::Value = ciborium::from_reader(&file[80..]).unwrap();
                let mut field = &mut data;
                for name in ["sim", "world", "task_depth"] {
                    field = &mut field
                        .as_map_mut()
                        .unwrap()
                        .iter_mut()
                        .find(|(k, _)| k.as_text() == Some(name))
                        .unwrap()
                        .1;
                }
                *field = ciborium::Value::from(121u32);
                let mut forged = file[..80].to_vec();
                ciborium::into_writer(&data, &mut forged).unwrap();
                let size = (forged.len() - 80) as u64;
                let digest = Sha256::digest(&forged[80..]);
                forged[40..48].copy_from_slice(&size.to_le_bytes());
                forged[48..80].copy_from_slice(&digest);
                fs::write(&path, forged).unwrap();
                let error = Session::load_checkpoint(&prepared, &path, IDENTITY)
                    .err()
                    .unwrap();
                assert!(error.contains("inconsistent checkpoint world"), "{error}");
            }
            evidence(name, &s, ());
            let boundary = s.advance();
            evidence("advance", &s, &boundary);
            match boundary {
                Boundary::Chance(p) => {
                    let mut wrong = p.id.clone();
                    wrong.attack += 1;
                    assert_eq!(s.resolve_random(&wrong, None), Err(Reject::WrongAnchor));
                    assert_eq!(s.advance(), Boundary::Chance(p.clone()));
                    if name != "script" {
                        let mut forced = s.fork();
                        let excluded = if name == "enemy2" {
                            let mut natural = s.fork();
                            natural.resolve_random(&p.id, None).unwrap();
                            Some(natural.trace().random[p.cursor as usize].selected)
                        } else {
                            None
                        };
                        let value = &p
                            .candidates
                            .iter()
                            .enumerate()
                            .find(|(i, c)| Some(*i) != excluded && c.probability > 0.)
                            .unwrap()
                            .1
                            .value;
                        let receipt = forced.resolve_random(&p.id, Some(value)).unwrap();
                        assert_eq!(
                            forced.trace().random[p.cursor as usize].source,
                            RandomSource::Forced
                        );
                        let next = advance_to_menu(&mut forced);
                        evidence("forced", &forced, (receipt, next));
                    } else {
                        assert!(s.finish_random_controls().is_err());
                    }
                    let receipt = s.resolve_random(&p.id, None).unwrap();
                    evidence("natural", &s, receipt);
                    if name == "script" {
                        assert_eq!(s.trace().remaining_random_script, Some(1));
                    } else {
                        let next = advance_to_menu(&mut s);
                        if name == "retarget" {
                            assert!(matches!(next, Boundary::Decision(_)));
                            assert_eq!(s.snapshot().random_cursor, 402);
                        }
                        evidence("next", &s, &next);
                    }
                    if name == "enemy2" {
                        let end = drive(&mut s, &steps);
                        assert!(matches!(end, Boundary::Terminal(_)));
                        assert_eq!(s.prefix(), steps);
                        evidence("finish", &s, end);
                    }
                }
                Boundary::Decision(d) => {
                    let step = &steps[s.prefix().len()];
                    assert_eq!(d.anchor, step.anchor);
                    let receipt = s.submit(step).unwrap();
                    evidence("submit", &s, receipt);
                }
                end => assert_eq!(s.advance(), end),
            }
        };
        if !write {
            for name in names {
                cut(name, None);
            }
            continue;
        }
        let mut s =
            Session::from_prepared_before_entry(&prepared, seed, Default::default()).unwrap();
        match names[0] {
            "menu" => {
                assert!(matches!(s.advance(), Boundary::Decision(_)));
                cut("menu", Some(&s));
                s.submit(&steps[0]).unwrap();
                cut("submitted", Some(&s));
                s.pause_enemy_targets(true).unwrap();
                // First shooting game: keep both four-way targets, not the earlier group lock-on.
                for (cursor, name) in [(2102, "enemy"), (2104, "enemy2")] {
                    let Boundary::Chance(p) = drive(&mut s, &steps) else {
                        panic!("missing {name}")
                    };
                    assert_eq!((p.cursor, s.prefix().len()), (cursor, 195));
                    assert_eq!(p.candidates.len(), 4);
                    cut(name, Some(&s));
                    s.resolve_random(&p.id, None).unwrap();
                }
                assert!(matches!(drive(&mut s, &steps), Boundary::Terminal(_)));
                assert_eq!(s.prefix(), steps);
                assert_eq!(
                    (s.trace().random.len(), s.trace().auto_ultras.len()),
                    (3645, 2)
                );
                cut("verdict", Some(&s));
            }
            "root" => {
                s.pause_crits(true).unwrap();
                s.pause_enemy_targets(true).unwrap();
                s.audit_deterministic_crits().unwrap();
                cut("root", Some(&s));
                loop {
                    let Boundary::Chance(p) = s.advance() else {
                        panic!("missing auto")
                    };
                    if p.cursor == 0 {
                        cut("entry", Some(&s));
                    }
                    if p.cursor == 24 {
                        cut("wave", Some(&s));
                    }
                    if p.cursor == 25 {
                        assert!(s.snapshot().in_elation_time && s.snapshot().wave == 2);
                        cut("auto", Some(&s));
                        s.set_random_script(vec![0.2, 0.7]).unwrap();
                        cut("script", Some(&s));
                        s.pause_crits(false).unwrap();
                        s.pause_enemy_targets(false).unwrap();
                        assert!(s.resolve_random(&p.id, None).is_err());
                        assert!(matches!(s.advance(), Boundary::Unknown(_)));
                        cut("gap", Some(&s));
                        break;
                    }
                    s.resolve_random(&p.id, None).unwrap();
                    if p.cursor == 0 {
                        cut("resolved", Some(&s));
                    }
                }
            }
            "retarget" => {
                for (i, step) in steps.iter().enumerate() {
                    assert!(matches!(s.advance(), Boundary::Decision(_)));
                    if i + 1 == steps.len() {
                        s.pause_retargets(true).unwrap();
                    }
                    s.submit(step).unwrap();
                }
                loop {
                    let Boundary::Chance(p) = s.advance() else {
                        panic!("missing retarget")
                    };
                    if p.cursor == 386 {
                        assert_eq!((p.id.kind, p.id.wave), (RandomKind::Retarget, 2));
                        cut("retarget", Some(&s));
                        break;
                    }
                    assert!(p.cursor < 386);
                    s.resolve_random(&p.id, None).unwrap();
                }
            }
            "on_add" => {
                s.pause_random_configs(true).unwrap();
                for name in names {
                    let Boundary::Chance(p) = s.advance() else {
                        panic!("missing {name}")
                    };
                    cut(name, Some(&s));
                    s.resolve_random(&p.id, None).unwrap();
                }
            }
            _ => unreachable!(),
        }
    }
}

fn drive<'cfg>(s: &mut Session<'cfg>, steps: &[Step]) -> Boundary<'cfg> {
    loop {
        match s.advance() {
            Boundary::Chance(p)
                if p.id.kind == RandomKind::EnemyTarget && !matches!(p.cursor, 2102 | 2104) =>
            {
                s.resolve_random(&p.id, None).unwrap();
            }
            Boundary::Decision(d) => {
                let step = &steps[s.prefix().len()];
                assert_eq!(d.anchor, step.anchor);
                s.submit(step).unwrap();
            }
            other => return other,
        }
    }
}
