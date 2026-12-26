//! Rebuild frozen axes. No command is chosen from a holdout's menu.
use hsr_data::{AbilityIndex, GameDataLoader};
use hsr_kernel::{
    axis::{
        session::{replay_axis, verify_axis, Boundary, Outcome, PlayerAnchor, Session, Step},
        BattleInput,
    },
    priority_table::ActionKind,
    simulator::strict::{Command, Window},
    stage::modes::{ModeProgress, ModeScore},
    vm::random::{RandomKind, RandomSource},
};
use std::path::PathBuf;

#[allow(dead_code)]
#[path = "fixtures/axis_sources.rs"]
mod axis_sources;

fn review_input() -> (GameDataLoader, BattleInput) {
    let data = std::env::var_os("HSR_AXIS_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480"));
    let idx = AbilityIndex::load_with_cache(&data, None).unwrap();
    let loader = GameDataLoader::with_ability_index(data, idx.into());
    let config =
        serde_json::from_str(include_str!("../examples/axis480-peak-12-extreme-max.json")).unwrap();
    (loader, config)
}

#[test]
#[should_panic(expected = "wrong axis, order or sources")]
fn recorded_sources_reject_a_reordered_axis() {
    let mut original: Vec<Step> =
        serde_json::from_str(include_str!("fixtures/axis480-peak-cup-14.json")).unwrap();
    original.extend(
        serde_json::from_str::<Vec<Step>>(include_str!("fixtures/axis480-peak-timeout-tail.json"))
            .unwrap(),
    );
    let sources = include_str!("fixtures/axis480-peak-timeout-sources.json");
    assert_eq!(
        axis_sources::encode(&original, &axis_sources::peak_timeout()),
        sources
    );
    original.swap(0, 1);
    axis_sources::bind(original, sources);
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
fn player_view_hides_the_cup_at_both_decision_windows() {
    let (mut loader, config) = review_input();
    let full = axis_sources::peak_timeout();
    let fixed = &full[..14];
    let mut root = Session::new(&config, &mut loader, 71).unwrap();
    assert!(root.player_view().is_none());
    for step in &fixed[..11] {
        assert!(matches!(root.advance(), Boundary::Decision(_)));
        root.submit(step).unwrap();
    }
    assert!(matches!(root.advance(), Boundary::Decision(_)));
    for command in [Command::Wait, fixed[11].command.clone()] {
        let step = Step {
            anchor: fixed[11].anchor.clone(),
            command,
        };
        let play = |branch: &mut Session<'_>| {
            branch.submit(&step).unwrap();
            assert!(branch.player_view().is_none());
            assert!(matches!(branch.advance(), Boundary::Decision(_)));
        };
        let mut natural = root.fork();
        play(&mut natural);
        // Diagnostics identify an already committed event; the player never sees the draw.
        let draw = natural
            .trace()
            .random
            .into_iter()
            .find(|e| {
                e.id.ability == "Monster_W5_Gluttony_00_Skill03_Phase02"
                    && e.id.kind == RandomKind::RandomConfig
            })
            .unwrap();
        assert_eq!(draw.candidates.len(), 2);
        let mut other = root.fork();
        other
            .force_random(draw.id, draw.candidates[1 - draw.selected].value.clone())
            .unwrap();
        play(&mut other);
        let cup = |s: &Session<'_>| {
            s.snapshot()
                .modifiers
                .into_iter()
                .find(|m| m.name == "MMonster_W5_Gluttony_00_Part1_Game_Cup")
                .unwrap()
                .owner
                .to_owned()
        };
        assert_ne!(cup(&natural), cup(&other));
        assert_eq!(
            natural.decision().unwrap().anchor,
            other.decision().unwrap().anchor
        );
        let view = natural.player_view().unwrap();
        assert_eq!(view, other.player_view().unwrap());
        assert_eq!(view.prefix.len(), 12);
        for (shown, recorded) in view.prefix.iter().zip(natural.prefix()) {
            assert!(recorded.anchor.source.is_some());
            assert_eq!(shown.anchor, PlayerAnchor::from(&recorded.anchor));
            assert_eq!(shown.command, &recorded.command);
        }
        assert!(matches!(
            view.mode_progress,
            Some(ModeProgress::Peak { rounds_left: 3, .. })
        ));
        assert_eq!(view.bp, natural.snapshot().bp.current);
        assert_eq!(view.elation_points, natural.snapshot().elation_points);
        assert!(view.countdown_remaining_av.is_some() && view.elation_remaining_av.is_some());
        assert!(view
            .units
            .iter()
            .any(|u| u.name == "UID_1506" && u.markers.iter().any(|m| m.status_id == 250350102)));
        let boss = view
            .units
            .iter()
            .find(|u| u.name == "Monster_503501202")
            .unwrap();
        assert_eq!(boss.phase, Some(1));
        assert!(boss
            .markers
            .iter()
            .any(|m| m.status_id == 66000084 && m.layer > 0));
        assert!(boss
            .markers
            .iter()
            .any(|m| m.status_id == 40230552 && m.life_time.is_some()));
        let encoded = serde_json::to_string(&view).unwrap();
        for forbidden in [
            "Game_",
            "250350103",
            "250350104",
            "seed",
            "cursor",
            "pending_random",
            "source",
            "controls",
            "dynamic_values",
            "unavailable",
        ] {
            assert!(!encoded.contains(forbidden), "{forbidden}");
        }
        if step.command == Command::Wait {
            assert_eq!(view.anchor.window, Window::AfterAction);
        } else {
            assert_eq!(view.anchor, PlayerAnchor::from(&fixed[12].anchor));
            let cups = view.target_options("BattleEvent_20053", ActionKind::Ultimate, "Skill03");
            assert_eq!(cups.len(), 2);
            for id in ["Monster_503202301_1", "Monster_503203301_1"] {
                assert!(cups.iter().any(|targets| *targets == [id]));
            }
        }
        assert_eq!(natural.player_view().unwrap(), view);
        assert_eq!(
            natural.trace().random[draw.cursor as usize].selected,
            draw.selected
        );
    }
    for step in &full[11..35] {
        root.submit(step).unwrap();
        assert!(matches!(root.advance(), Boundary::Decision(_)));
    }
    let mut natural = root.fork();
    natural.submit(&full[35]).unwrap();
    assert!(matches!(natural.advance(), Boundary::Decision(_)));
    let draw = natural
        .trace()
        .random
        .into_iter()
        .find(|e| {
            e.id.ability == "Monster_W5_Gluttony_00_Skill03_Phase03"
                && e.id.kind == RandomKind::RandomConfig
        })
        .unwrap();
    assert_eq!(draw.candidates.len(), 4);
    let mut branches = draw
        .candidates
        .iter()
        .map(|candidate| {
            let mut branch = root.fork();
            branch
                .force_random(draw.id.clone(), candidate.value.clone())
                .unwrap();
            branch.submit(&full[35]).unwrap();
            branch
        })
        .collect::<Vec<_>>();
    for (n, step) in full[36..45].iter().enumerate() {
        let mut owners = std::collections::BTreeSet::new();
        for branch in &mut branches {
            assert!(matches!(branch.advance(), Boundary::Decision(_)));
            owners.insert(
                branch
                    .snapshot()
                    .modifiers
                    .into_iter()
                    .find(|m| m.name == "MMonster_W5_Gluttony_00_Part1_Game_Cup")
                    .unwrap()
                    .owner
                    .to_owned(),
            );
            assert_eq!(
                branch.decision().unwrap().anchor,
                natural.decision().unwrap().anchor
            );
            assert_eq!(
                branch.player_view().unwrap(),
                natural.player_view().unwrap(),
                "after {} steps",
                n + 36
            );
            if n < 8 {
                branch.submit(step).unwrap();
            }
        }
        assert_eq!(owners.len(), 4);
        if n < 8 {
            natural.submit(step).unwrap();
            assert!(matches!(natural.advance(), Boundary::Decision(_)));
        }
    }
    assert_eq!(
        natural
            .player_view()
            .unwrap()
            .target_options("BattleEvent_20053", ActionKind::Ultimate, "Skill03")
            .len(),
        4
    );
    let confirm = axis_sources::peak_verdict();
    let (_, paused) = replay_axis(&config, &mut loader, &confirm[..5], 71);
    let paused = paused.unwrap();
    let view = paused.player_view().unwrap();
    assert_eq!(view.legal, &[Command::Confirm]);
    assert_eq!(
        view.confirmation,
        paused.decision().unwrap().confirmation.as_ref()
    );
    assert!(matches!(view.confirmation, Some(Command::Cast { .. })));
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
fn fixed_interruption_holdouts_separate_target_selection_and_draws() {
    let (mut loader, config) = review_input();
    let full = axis_sources::peak_timeout();
    let fixed = &full[..14];
    let mut axis = fixed[..11].to_vec();
    let seeds = [
        3105370287,
        798726104317,
        1584099512248501779,
        13736495015284071567,
    ];
    for command in [Command::Wait, fixed[11].command.clone()] {
        let wait = command == Command::Wait;
        axis.push(Step {
            anchor: fixed[11].anchor.clone(),
            command,
        });
        let rows = verify_axis(&config, &mut loader, &axis, &[71, 99, 11, 3301], &seeds).unwrap();
        assert_eq!(rows.len(), seeds.len());
        for (row, seed) in rows.iter().zip(seeds) {
            assert_eq!(row.seed, seed);
            assert_eq!(row.consumed, axis.len(), "{row:?}");
            let Outcome::Exhausted { next } = &row.outcome else {
                panic!("{row:?}")
            };
            if wait {
                assert_eq!(
                    (next.turn, next.action, next.window),
                    (4, 12, Window::AfterAction)
                );
            } else {
                assert_eq!(*next, fixed[12].anchor);
            }
        }
        let (again, session) = replay_axis(&config, &mut loader, &axis, seeds[0]);
        assert_eq!(again, rows[0]);
        let session = session.unwrap();
        if !wait {
            let menu = session.decision().unwrap();
            assert_eq!(menu.legal.len(), 2);
            for cup in ["Monster_503202301_1", "Monster_503203301_1"] {
                assert!(menu.legal.iter().any(|c| matches!(c, Command::Cast { actor, targets, .. } if actor == "BattleEvent_20053" && targets == &[cup])));
            }
        }
        let trace = session.trace();
        assert!(trace
            .random
            .iter()
            .all(|e| e.source == RandomSource::Natural));
        let selection = trace
            .target_selections
            .iter()
            .find(|t| t.skill == "Skill03")
            .unwrap();
        assert!(selection.candidates.iter().all(|c| c.probability.is_none()));
        assert_eq!(selection.candidates[selection.selected].entity, "UID_1506");
        let draw = &trace.random[selection.cursor as usize];
        assert_eq!(draw.id.kind, RandomKind::RandomConfig);
        assert_eq!(draw.id.ability, "Monster_W5_Gluttony_00_Skill03_Phase02");
        assert_eq!(draw.candidates.len(), 2);
        assert!(draw.candidates.iter().all(|c| c.probability == 0.5));
        println!(
            "{} holdouts wait={wait}; sample seed={} target={} draw={} cursor={}",
            rows.len(),
            seeds[0],
            selection.candidates[selection.selected].entity,
            draw.selected,
            draw.cursor
        );
        axis.pop();
    }

    // Separate from the above checks: all 14 steps and all holdout seeds were frozen in advance.
    let mut used = vec![
        71, 99, 11, 3301, 162758935, 1954819537, 2938583102, 3801177435,
    ];
    used.extend(seeds);
    let holdouts: [u64; 16] = std::array::from_fn(|i| 0x07d8_96e1_54bc_a231 + ((i as u64) << 60));
    let rows = verify_axis(&config, &mut loader, fixed, &used, &holdouts).unwrap();
    assert_eq!(rows.len(), holdouts.len());
    let mut missed = 0;
    for (row, seed) in rows.iter().zip(holdouts) {
        println!("{}", serde_json::to_string(&row).unwrap());
        assert_eq!(row.seed, seed);
        match &row.outcome {
            Outcome::WrongAnchor { expected, actual } => {
                assert_eq!(row.consumed, 13);
                assert_eq!(*expected, fixed[13].anchor);
                let mut after_rescue = expected.clone();
                after_rescue.action += 1;
                assert_eq!(*actual, after_rescue);
                missed += 1;
            }
            Outcome::Exhausted { next } => {
                assert_eq!(row.consumed, 14);
                assert_eq!(
                    (next.actor.as_str(), next.window),
                    ("BattleEvent_70002", Window::BeforeAction)
                );
            }
            _ => panic!("{row:?}"),
        }
    }
    assert!(missed > 0 && missed < rows.len());

    // This later, longer review has its own holdout set, including no seeds from the cup review.
    used.extend(holdouts);
    assert_eq!(full.len(), 157);
    let holdouts: [u64; 16] = std::array::from_fn(|i| 0x0dc7_b0f4_18ed_9263 + ((i as u64) << 60));
    let rows = verify_axis(&config, &mut loader, &full, &used, &holdouts).unwrap();
    assert_eq!(rows.len(), holdouts.len());
    let mut timeouts = 0;
    for (row, seed) in rows.iter().zip(holdouts) {
        println!("{}", serde_json::to_string(row).unwrap());
        assert_eq!(row.seed, seed);
        match &row.outcome {
            Outcome::WrongAnchor { expected, actual } => {
                assert_eq!(*expected, full[row.consumed].anchor);
                assert_eq!(actual.occurrence, expected.occurrence);
                assert!(matches!(
                    (row.consumed, expected.action, actual.action),
                    (13, 18, 19) | (45, 42, 41)
                ));
            }
            Outcome::Defeat(ModeScore::Peak(score)) => {
                assert_eq!(row.consumed, full.len());
                assert_eq!(score.cycles, 3);
                assert!(score.avatar_deaths.is_empty());
                assert!(score.reason.contains("LevelChallengeTurnAcc"));
                timeouts += 1;
            }
            _ => panic!("{row:?}"),
        }
    }
    assert!(timeouts > 0 && timeouts < rows.len());
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
fn fixed_phases_327_keeps_each_first_divergence() {
    let (mut loader, config) = review_input();
    let axis = axis_sources::peak_verdict();
    let axis = &axis[..327];
    let seeds: [u64; 4] = std::array::from_fn(|i| 0x1b79_2c45_064f_8d23 + ((i as u64) << 62));
    let start = std::time::Instant::now();
    let rows = verify_axis(&config, &mut loader, axis, &[71, 99], &seeds).unwrap();
    println!(
        "verify_axis 327: {} runs in {:?}",
        rows.len(),
        start.elapsed()
    );
    assert_eq!(rows.len(), seeds.len());
    let stops = [(52, 62), (28, 33), (52, 62), (35, 42)];
    for ((row, seed), (consumed, action)) in rows.iter().zip(seeds).zip(stops) {
        println!("{}", serde_json::to_string(row).unwrap());
        assert_eq!((row.seed, row.consumed), (seed, consumed));
        let Outcome::WrongAnchor { expected, actual } = &row.outcome else {
            panic!("{row:?}")
        };
        assert_eq!(*expected, axis[consumed].anchor);
        assert_ne!(expected.action, action);
        let mut different_action = expected.clone();
        different_action.action = action;
        assert_eq!(*actual, different_action);
    }
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
fn fixed_confirmations_accept_different_native_mappings() {
    let (mut loader, config) = review_input();
    let axis = axis_sources::peak_verdict();
    let axis = &axis[..8];
    assert!(axis[5..]
        .iter()
        .all(|step| step.command == Command::Confirm));
    let holdouts: [u64; 8] = std::array::from_fn(|i| 0x096d_3735_e2ab_57c1 + ((i as u64) << 61));
    let rows = verify_axis(&config, &mut loader, axis, &[71, 99], &holdouts).unwrap();
    assert_eq!(rows.len(), holdouts.len());
    let mut mappings = std::collections::BTreeSet::new();
    for (row, seed) in rows.iter().zip(holdouts) {
        let (again, session) = replay_axis(&config, &mut loader, axis, seed);
        assert_eq!(*row, again);
        assert_eq!(row.consumed, axis.len(), "{row:?}");
        assert!(
            matches!(&row.outcome, Outcome::Exhausted { next } if next.window == Window::Insert && next.actor == "UID_1506")
        );
        let session = session.unwrap();
        let trace = session.trace();
        assert_eq!(trace.prefix, axis);
        assert_eq!(trace.receipts.len(), axis.len());
        assert!(trace
            .random
            .iter()
            .all(|e| e.source == RandomSource::Natural));
        let count = |kind| {
            trace
                .random
                .iter()
                .filter(|e| e.id.actor == "UID_1506" && e.id.kind == kind)
                .count()
        };
        assert_eq!(count(RandomKind::Bounce), 100);
        assert_eq!(count(RandomKind::RandomConfig), 3);
        let skills: Vec<_> = trace.receipts[5..]
            .iter()
            .map(|receipt| {
                assert_eq!(receipt.command, Command::Confirm);
                let Some(Command::Cast {
                    actor,
                    skill_key,
                    targets,
                    ..
                }) = &receipt.confirmation
                else {
                    panic!("{receipt:?}")
                };
                assert_eq!(actor, "UID_1506");
                assert!(receipt.completed && receipt.ability.is_some() && !targets.is_empty());
                skill_key.clone()
            })
            .collect();
        println!("seed={seed} Confirm x3 mapped to {skills:?}");
        mappings.insert(skills);
    }
    assert!(mappings.len() > 1);
}
