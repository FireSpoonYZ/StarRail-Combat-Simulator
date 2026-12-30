use super::*;
use hsr_kernel::{
    axis::{coverage::enable_all_pauses, session::Outcome},
    simulator::strict::Command,
    vm::random::RandomSource,
};
use std::collections::BTreeMap;

const DEMO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/peak-policy");

fn loader() -> GameDataLoader {
    let path = env::var_os("HSR_AXIS_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480"));
    let index = AbilityIndex::load_with_cache(&path, None).unwrap();
    GameDataLoader::with_ability_index(path, index.into())
}

#[test]
fn shipped_models_match_the_input_shape() {
    for name in ["model", "scratch", "linear", "stateless"] {
        let net = Network::load(&format!("{DEMO}/{name}.json")).unwrap();
        let menu = Menu {
            state: vec![0.; 104],
            actions: vec![vec![0.; 36]; 3],
        };
        let scores = net.scores(&menu);
        assert_eq!(scores.len(), 3);
        assert!(scores.iter().all(|s| s.is_finite() && *s == scores[0]));
    }
}

#[test]
#[ignore = "requires 4.8.0 data"]
fn greedy_and_frozen_replay_agree() {
    let cfg: BattleInput = serde_json::from_str(CONFIG).unwrap();
    let prepared = cfg.prepare(&mut loader()).unwrap();
    let net = Network::load(&format!("{DEMO}/model.json")).unwrap();
    let args = Args {
        save: Some(String::new()),
        ..Args::default()
    };
    let run = play(&prepared, &Policy::Learned(net), &args, 30001, 0).unwrap();
    assert_eq!(run.steps, frozen_steps());
    assert_eq!(run.timing.len(), 379);
    assert_eq!(run.row.choices, 223);
    assert!((run.row.av - 294.338850867).abs() < 1e-6);
    let review = prepared.verify_axis(&run.steps, &[], &[30001]).unwrap();
    let Outcome::Victory(ModeScore::Peak(score)) = &review[0].outcome else {
        panic!("no native victory")
    };
    assert_eq!(run.score.as_ref(), Some(score));
    assert_eq!(score.cycles, 0);
    assert_eq!(score.hard_target, Some(true));
    assert!(score.avatar_deaths.is_empty());
}

fn frozen_steps() -> Vec<Step> {
    read_steps(&format!("{DEMO}/axis-0.json")).unwrap()
}

// Conditional on the exact state before #31. Stop at legality of #41: later draws
// cannot change whether this input can be made. Key 0 means the segment passed.
fn enumerate(
    mut s: Session<'_>,
    steps: &[Step],
    weight: f64,
    cursor: u64,
    results: &mut BTreeMap<usize, (usize, f64)>,
) {
    loop {
        match s.advance() {
            Boundary::Decision(d) => {
                let i = s.prefix().len();
                let step = &steps[i];
                assert_eq!(d.anchor, step.anchor);
                let legal = d.legal.contains(&step.command);
                if !legal || i + 1 == steps.len() {
                    assert_eq!(s.trace().random.len() as u64, cursor);
                    if !legal {
                        assert!(
                            matches!(s.submit(step), Err(Reject::Illegal(e)) if e.contains("need 1 BP, have 0 BP + 0 boost"))
                        );
                    }
                    let leaf = results.entry(if legal { 0 } else { i + 1 }).or_default();
                    leaf.0 += 1;
                    leaf.1 += weight;
                    return;
                }
                s.submit(step).unwrap();
            }
            Boundary::Chance(p) => {
                assert_eq!(p.cursor, cursor, "unobserved random draw");
                let total: f64 = p.candidates.iter().map(|c| c.probability).sum();
                assert!((total - 1.).abs() < 1e-12);
                for c in p.candidates {
                    assert!((0.0..=1.0).contains(&c.probability));
                    if c.probability == 0. {
                        continue;
                    }
                    let mut child = s.fork();
                    child.resolve_random(&p.id, Some(&c.value)).unwrap();
                    enumerate(child, steps, weight * c.probability, cursor + 1, results);
                }
                return;
            }
            _ => panic!("unexpected boundary during fixed commands"),
        }
    }
}

#[test]
#[ignore = "4.8.0 data; run in release mode"]
fn conditional_bp() {
    let steps = frozen_steps();
    let cfg: BattleInput = serde_json::from_str(CONFIG).unwrap();
    let prepared = cfg.prepare(&mut loader()).unwrap();
    assert!(steps[30..41].iter().all(|step| {
        matches!(&step.command, Command::Cast { actor, .. } if actor == "UID_1501")
    }));
    for (seed, bp, cursor) in [(30001, 5, 365), (710099, 7, 366)] {
        let mut s = Session::from_prepared(&prepared, seed).unwrap();
        for step in &steps[..30] {
            assert!(matches!(s.advance(), Boundary::Decision(_)));
            s.submit(step).unwrap();
        }
        assert!(matches!(s.advance(), Boundary::Decision(_)));
        assert_eq!(s.player_view().unwrap().bp, bp);
        assert_eq!(s.snapshot().random_cursor, cursor);
        assert!(s
            .trace()
            .random
            .iter()
            .all(|e| e.source == RandomSource::Natural));
        enable_all_pauses(&mut s).unwrap();
        let mut results = BTreeMap::new();
        enumerate(s, &steps[..41], 1., cursor, &mut results);
        eprintln!("{seed}, {bp} BP, first illegal step (0 = passed): {results:?}");
        assert!((results.values().map(|(_, p)| p).sum::<f64>() - 1.).abs() < 1e-10);
        let expected: &[(usize, usize, f64)] = if bp == 5 {
            &[
                (0, 71680, 0.047313797314),
                (38, 512, 0.726495726496),
                (40, 8704, 0.226190476190),
            ]
        } else {
            &[(0, 102400, 0.547619047619), (40, 512, 0.452380952381)]
        };
        assert_eq!(results.len(), expected.len());
        for &(step, count, probability) in expected {
            assert_eq!(results[&step].0, count);
            assert!((results[&step].1 - probability).abs() < 1e-10);
        }
    }
}
