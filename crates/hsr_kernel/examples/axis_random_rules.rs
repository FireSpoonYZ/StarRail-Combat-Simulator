//! Regression for two original planner reports, not a victory or seed-rate test.
//! HSR_AXIS_DATA=target/tbg-480 cargo run --release -p hsr_kernel --example axis_random_rules -- ../starrail/planner480/target/engine-feedback-480
use hsr_data::{AbilityIndex, GameDataLoader};
use hsr_kernel::{
    axis::{
        session::{replay_axis, Boundary, Outcome, Session, Step},
        BattleInput,
    },
    simulator::strict::{Reject, Window},
    vm::random::{RandomKind, RandomSource},
};
use serde::Deserialize;
use std::{env, fs, path::PathBuf};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Recording {
    config: BattleInput,
    search_seeds: Vec<u64>,
    steps: Vec<Step>,
}

fn run() -> Result<(), String> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [directory] = args.as_slice() else {
        return Err("usage: axis_random_rules <engine-feedback-480>".into());
    };
    let root = env::var_os("HSR_AXIS_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| "target/tbg-480".into());
    let index = AbilityIndex::load_with_cache(&root, None).map_err(|e| e.to_string())?;
    let mut loader = GameDataLoader::with_ability_index(root, index.into());
    let mut failures = Vec::new();
    for (name, kind) in [
        ("moc-retarget-7f31ea53", RandomKind::Retarget),
        ("peak-weight-b7652b24", RandomKind::RandomConfig),
    ] {
        let file = PathBuf::from(directory).join(name).join("recording.json");
        let bytes = fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        let recording: Recording =
            serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", file.display()))?;
        if let Err(error) = check(&mut loader, name, kind, recording) {
            eprintln!("{name}: {error}");
            failures.push(name);
        }
    }
    loader.release();
    if !failures.is_empty() {
        return Err(format!("failed: {}", failures.join(", ")));
    }
    Ok(())
}

fn check(
    loader: &mut GameDataLoader,
    name: &str,
    kind: RandomKind,
    recording: Recording,
) -> Result<(), String> {
    let (seed, count, cursor, end, menu) = match kind {
        RandomKind::Retarget => (117, 35, 386, 402, (2, 6, 49, "UID_1506", Window::Insert)),
        RandomKind::RandomConfig => (
            71,
            193,
            1756,
            1757,
            (1, 26, 188, "UID_1501", Window::Primary),
        ),
        _ => unreachable!(),
    };
    let Recording {
        config,
        steps,
        search_seeds,
    } = recording;
    assert_eq!(search_seeds, [seed], "{name}");
    assert_eq!(steps.len(), count, "{name}");
    let (summary, direct) = replay_axis(&config, loader, &steps, seed);
    let next = match summary.outcome {
        Outcome::Exhausted { next } => next,
        Outcome::Unknown(gap) => {
            return Err(format!(
                "{name} at step {}: {}",
                summary.consumed, gap.detail
            ))
        }
        other => return Err(format!("{name} at step {}: {other:?}", summary.consumed)),
    };
    assert_eq!(summary.consumed, count);
    assert_eq!(
        (
            next.wave,
            next.turn,
            next.action,
            next.actor.as_str(),
            next.window
        ),
        menu
    );
    let direct = direct.unwrap();
    let expected = direct.trace();
    println!("{name}: native {count} steps, cursor {cursor} -> {end}; Exhausted, next {menu:?}");
    assert_eq!(expected.random.len() as u64, end);
    let mut session = Session::new(&config, loader, seed).map_err(|g| g.detail)?;
    for (i, step) in steps.iter().enumerate() {
        assert!(
            matches!(session.advance(), Boundary::Decision(_)),
            "{name}: expected input {i}"
        );
        if i + 1 == count {
            if kind == RandomKind::Retarget {
                session.pause_retargets(true)?;
            } else {
                session.pause_random_configs(true)?;
            }
        }
        session
            .submit(step)
            .map_err(|e| format!("{name} input {i}: {e:?}"))?;
    }
    let mut checked = false;
    loop {
        let point = match session.advance() {
            Boundary::Chance(point) => point,
            Boundary::Decision(d) if d.anchor == next && !d.legal.is_empty() => break,
            Boundary::Unknown(gap) => return Err(gap.detail),
            other => return Err(format!("{name}: unexpected boundary {other:?}")),
        };
        let event = &expected.random[point.cursor as usize];
        assert_eq!(event.id, point.id);
        assert_eq!(event.candidates, point.candidates);
        assert_eq!(event.source, RandomSource::Natural);
        if point.cursor == cursor {
            checked = true;
            let mut wrong = point.id.clone();
            wrong.attack += 1;
            assert_eq!(
                session.resolve_random(&wrong, None),
                Err(Reject::WrongAnchor)
            );
            let invalid = if kind == RandomKind::Retarget {
                assert_eq!(
                    (point.id.kind, point.id.attack),
                    (RandomKind::Retarget, 100)
                );
                assert_eq!(
                    point.id.ability,
                    "Monster_W3_FigureBoss_00_New_PassiveSkill_Initiate"
                );
                assert_eq!(point.id.path, [3, 4]);
                assert_eq!(
                    point
                        .candidates
                        .iter()
                        .map(|c| c.value.as_str())
                        .collect::<Vec<_>>(),
                    [
                        "Monster_3003051_1",
                        "Monster_3003041_1",
                        "Monster_3003031_1"
                    ]
                );
                assert!(point.candidates.iter().all(|c| c.probability == 1.0 / 3.0));
                "Monster_3004012"
            } else {
                assert_eq!(
                    (point.id.kind, point.id.attack),
                    (RandomKind::RandomConfig, 254)
                );
                assert_eq!(point.id.ability, "Monster_W5_Gluttony_00_Skill07_Phase02");
                assert_eq!(point.id.path, [0, 0, 0, 2]);
                assert_eq!(
                    point
                        .candidates
                        .iter()
                        .map(|c| (c.value.as_str(), c.probability))
                        .collect::<Vec<_>>(),
                    [("0", 0.), ("1", 1.)]
                );
                "0"
            };
            assert!(matches!(
                session.resolve_random(&point.id, Some(invalid)),
                Err(Reject::Illegal(_))
            ));
            for candidate in point.candidates.iter().filter(|c| c.probability > 0.) {
                let mut fork = session.fork();
                fork.resolve_random(&point.id, Some(&candidate.value))
                    .map_err(|e| format!("{name}: {e:?}"))?;
                let trace = fork.trace();
                let draw = &trace.random[cursor as usize];
                assert_eq!(draw.source, RandomSource::Forced);
                assert_eq!(draw.selected_candidate(), Some(candidate));
            }
            assert_eq!(session.advance(), Boundary::Chance(point.clone()));
            assert_eq!(session.snapshot().random_cursor, cursor);
        }
        session
            .resolve_random(&point.id, None)
            .map_err(|e| format!("{name}: {e:?}"))?;
    }
    assert!(checked, "{name}: missed cursor {cursor}");
    let mut actual = session.trace();
    assert_eq!(actual.controls.len(), expected.controls.len() + 1);
    actual.controls = &actual.controls[..expected.controls.len()];
    assert!(serde_json::to_vec(&actual).unwrap() == serde_json::to_vec(&expected).unwrap());
    assert!(
        serde_json::to_value(session.snapshot()).unwrap()
            == serde_json::to_value(direct.snapshot()).unwrap()
    );
    println!("{name}: pre-draw forks and natural resume match native trace and snapshot");
    Ok(())
}

fn main() -> Result<(), String> {
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(run)
        .map_err(|e| e.to_string())?
        .join()
        .map_err(|_| "axis random rules assertion failed".to_string())?
}
