//! Same commands, same seed: stopping before every draw must not change the battle.
#[allow(dead_code)]
#[path = "fixtures/axis_sources.rs"]
mod axis_sources;

use hsr_data::{AbilityIndex, GameDataLoader};
use hsr_kernel::{
    axis::{
        session::{replay_axis, Boundary, EntryControls, Outcome, Session, Step},
        BattleInput, ChallengeOptions, Endgame, PeakOptions, Tier,
    },
    priority_table::ActionKind,
    simulator::strict::{Command, Decision, Reject, Window},
    vm::random::{RandomKind, RandomPoint, RandomSource},
};
use std::{collections::HashMap, path::PathBuf};

fn fork_enemy_targets(parent: &mut Session<'_>, point: &RandomPoint) {
    const KING: &str = "Monster_503501202";
    let allies = ["UID_1506", "UID_1501", "UID_1511", "UID_1503"];
    let expected: &[&str] = match point.cursor {
        386 | 1518 => &["UID_1506"], // AI preselection before the cup draw
        3547 => &[KING],             // FriendSelect
        385 | 1517 | 2348 | 2349 | 3501 | 3608 => &allies, // Group lock-on
        2102 | 2104 | 3176 | 3179 => &allies, // Two shooting games
        _ => panic!("unexpected enemy target {point:?}"),
    };
    let action = parent.snapshot().action;
    assert_eq!(point.id.actor, KING);
    let before = parent.trace();
    assert_eq!(before.random.len() as u64, point.cursor);
    let pool: Vec<_> = point.candidates.iter().map(|c| c.value.as_str()).collect();
    assert_eq!(pool, expected);
    for (i, candidate) in point.candidates.iter().enumerate() {
        assert_eq!(candidate.probability, 1.0 / expected.len() as f64);
        let mut branch = parent.fork();
        let choice = &candidate.value;
        assert_eq!(branch.resolve_random(&point.id, Some(choice)), Ok(None));
        let next = branch.advance();
        let trace = branch.trace();
        assert_eq!(trace.receipts, before.receipts);
        assert_eq!(trace.random.len(), before.random.len() + 1);
        let draw = trace.random.last().unwrap();
        assert_eq!(draw.id, point.id);
        assert_eq!((draw.selected, draw.source), (i, RandomSource::Forced));
        let hits = &trace.damage[before.damage.len()..];
        match point.id.ability.as_str() {
            "Monster_W5_Gluttony_00_Skill03_Phase01" => {
                assert_eq!(expected, ["UID_1506"]);
                let Boundary::Chance(cup) = next else {
                    panic!("expected a cup draw")
                };
                assert_eq!(
                    (cup.cursor, cup.id.kind),
                    (point.cursor + 1, RandomKind::RandomConfig)
                );
                assert!(hits.is_empty());
            }
            "Monster_W5_Gluttony_01_Skill02_Phase01" => {
                assert_eq!(expected, [KING]);
                assert!(hits.is_empty());
            }
            "Monster_W5_Gluttony_00_Skill06_Phase01" => {
                let location = (parent.prefix().len(), action, point.cursor);
                assert!(matches!(location, (195, 200, 2102) | (277, 278, 3176)));
                assert_eq!(before.turns.last().unwrap().action_seq, action - 1);
                // Skill06 hits the chosen ally before its next bullet roll, not before targeting.
                let Boundary::Chance(bullet) = next else {
                    panic!("expected a bullet roll")
                };
                assert_eq!(
                    (bullet.cursor, bullet.id.kind),
                    (point.cursor + 1, RandomKind::RandomConfig)
                );
                assert_eq!(trace.turns.len(), before.turns.len());
                assert_eq!(trace.damage.len(), before.damage.len() + 1);
                assert_eq!(trace.damage.last().unwrap().target, *choice);
            }
            "Monster_W5_Gluttony_00_Skill07_Phase01" => {
                let location = (parent.prefix().len(), action, point.cursor);
                assert!(matches!(location, (195, 202, 2104) | (277, 279, 3179)));
                assert_eq!(before.turns.last().unwrap().action_seq, action - 1);
                let Boundary::Decision(d) = next else {
                    panic!("expected a shoot decision")
                };
                assert_eq!(d.anchor.actor, "BattleEvent_20042");
                assert_eq!(d.anchor.action, action + 1);
                assert_eq!(trace.turns.len(), before.turns.len() + 2);
                assert_eq!(trace.damage.len(), before.damage.len());
                let marked: Vec<_> = branch
                    .snapshot()
                    .modifiers
                    .into_iter()
                    .filter(|m| m.name == "MMonster_W5_Gluttony_00_Part2_Game_Target_Status")
                    .map(|m| m.owner)
                    .collect();
                if action == 202 {
                    assert_eq!(marked, [choice.as_str()]);
                } else {
                    // Skill07 consumes Part2_FirstGame on the first cast, then targets AllEnemy.
                    assert_eq!(marked, pool);
                }
            }
            _ => {
                // A group skill still hits all allies, regardless of its lock-on draw.
                assert_eq!(expected, allies);
                for ally in allies {
                    assert!(
                        hits.iter()
                            .any(|h| h.actor == KING && h.target == ally && !h.is_dot),
                        "missing {ally} at cursor {}",
                        point.cursor
                    );
                }
            }
        }
    }
    let illegal = if expected == [KING] { "UID_1506" } else { KING };
    assert!(matches!(
        parent.resolve_random(&point.id, Some(illegal)),
        Err(Reject::Illegal(_))
    ));
    assert_eq!(parent.advance(), Boundary::Chance(point.clone()));
}

fn draw_counts(points: &[RandomPoint]) -> HashMap<RandomKind, usize> {
    let mut counts = HashMap::new();
    for p in points {
        *counts.entry(p.id.kind).or_insert(0) += 1;
    }
    println!("{} pre-draw stops: {counts:?}", points.len());
    counts
}

fn check_peak_draws(
    points: &[RandomPoint],
    crits: usize,
    configs: usize,
    chances: usize,
    targets: usize,
) {
    assert_eq!(
        draw_counts(points),
        HashMap::from([
            (RandomKind::Bounce, 3037),
            (RandomKind::Crit, crits),
            (RandomKind::RandomConfig, configs),
            (RandomKind::ByRandomChance, chances),
            (RandomKind::EnemyTarget, targets),
        ])
    );
}

fn fixture() -> (GameDataLoader, BattleInput) {
    let root = std::env::var_os("HSR_AXIS_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480"));
    let index = AbilityIndex::load_with_cache(&root, None).unwrap();
    let loader = GameDataLoader::with_ability_index(root, index.into());
    let config: BattleInput =
        serde_json::from_str(include_str!("../examples/axis480-peak-12-extreme-max.json")).unwrap();
    (loader, config)
}

fn pause_every_draw<'a>(
    config: &'a BattleInput,
    loader: &mut GameDataLoader,
    seed: u64,
) -> Session<'a> {
    let mut session = Session::new(config, loader, seed).unwrap();
    pause_draws(&mut session);
    session
}

fn pause_draws(session: &mut Session<'_>) {
    session.pause_bounces(true).unwrap();
    session.pause_crits(true).unwrap();
    session.pause_random_configs(true).unwrap();
    session.pause_random_chances(true).unwrap();
    session.pause_enemy_targets(true).unwrap();
    session.pause_modifier_chances(true).unwrap();
    session.pause_retargets(true).unwrap();
}

fn assert_same_battle<'s>(
    session: &'s Session<'_>,
    direct: &Session<'_>,
    points: &[RandomPoint],
) -> hsr_kernel::axis::session::Trace<'s> {
    let expected = direct.trace();
    assert_eq!(points.len(), expected.random.len());
    for (point, draw) in points.iter().zip(&expected.random) {
        assert_eq!(point.id, draw.id);
        assert_eq!(point.cursor, draw.cursor);
        assert_eq!(point.candidates, draw.candidates);
        assert_eq!(draw.source, RandomSource::Natural);
    }
    let mut trace = session.trace();
    assert_eq!(trace.controls.len(), expected.controls.len() + 7);
    trace.controls = &trace.controls[..expected.controls.len()]; // Keep any shared entry controls.
    assert!(serde_json::to_vec(&trace).unwrap() == serde_json::to_vec(&expected).unwrap());
    assert!(
        serde_json::to_value(session.snapshot()).unwrap()
            == serde_json::to_value(direct.snapshot()).unwrap()
    );
    trace
}

fn submit_wait_or_basic(session: &mut Session<'_>, d: Decision) {
    let command = d
        .legal
        .iter()
        .find(|c| matches!(c, Command::Wait))
        .or_else(|| {
            d.legal.iter().find(|c| {
                matches!(
                    c,
                    Command::Cast {
                        kind: ActionKind::Basic,
                        ..
                    }
                )
            })
        })
        .unwrap()
        .clone();
    session
        .submit(&Step {
            anchor: d.anchor,
            command,
        })
        .unwrap();
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
fn peak_437_steps_pause_every_draw_and_resume_to_the_native_verdict() {
    let (mut loader, config) = fixture();
    let steps = axis_sources::peak_current_verdict();
    assert_eq!(steps.len(), 437);
    let mut session = pause_every_draw(&config, &mut loader, 71);
    let mut points = Vec::new();
    let score = loop {
        match session.advance() {
            Boundary::Decision(d) => {
                let n = session.prefix().len();
                let step = &steps[n];
                assert_eq!(d.anchor, step.anchor);
                if n == 317 {
                    assert_eq!(
                        (d.anchor.turn, d.anchor.action, points.len()),
                        (40, 328, 3498)
                    );
                    check_peak_draws(&points, 51, 241, 159, 10);
                }
                session.submit(step).unwrap();
            }
            Boundary::Chance(point) => {
                assert_eq!(point.cursor as usize, points.len(), "{:?}", point.id);
                if point.id.kind == RandomKind::EnemyTarget {
                    fork_enemy_targets(&mut session, &point);
                }
                session.resolve_random(&point.id, None).unwrap();
                points.push(point);
            }
            Boundary::Terminal(score) => break score,
            Boundary::Unknown(g) => {
                panic!("after {} steps {:?}: {}", g.prefix.len(), g.event, g.detail)
            }
            other => panic!("unexpected {other:?}"),
        }
    };
    assert_eq!(session.prefix(), steps);
    check_peak_draws(&points, 54, 325, 216, 13);
    let hsr_kernel::stage::modes::ModeScore::Peak(peak) = &score else {
        panic!("expected Peak")
    };
    assert_eq!((peak.cycles, peak.hard_target), (1, Some(true)));
    assert!(peak.avatar_deaths.is_empty());
    let (review, direct) = replay_axis(&config, &mut loader, &steps, 71);
    assert_eq!(review.consumed, steps.len());
    assert_eq!(review.outcome, Outcome::Victory(score));
    let direct = direct.unwrap();
    let trace = assert_same_battle(&session, &direct, &points);
    assert_eq!(
        (
            trace.damage.len(),
            trace.turns.len(),
            trace.auto_ultras.len()
        ),
        (5890, 443, 2)
    );
    println!(
        "{} steps, {} draws, {} hits, {} actions, {:?}",
        steps.len(),
        points.len(),
        trace.damage.len(),
        trace.turns.len(),
        review.outcome
    );
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
fn peak_431_old_left_cup_cannot_reuse_the_rescue_anchor() {
    let (mut loader, config) = fixture();
    let old = axis_sources::peak_verdict();
    assert_eq!(old.len(), 431);
    let (review, session) = replay_axis(&config, &mut loader, &old, 71);
    assert_eq!(review.consumed, 35);
    let expected = &old[35].anchor;
    assert_eq!(expected.action, 43);
    assert_eq!(
        review.outcome,
        Outcome::WrongAnchor {
            expected: expected.clone(),
            actual: hsr_kernel::simulator::strict::Anchor {
                action: 42,
                ..expected.clone()
            },
        }
    );
    let session = session.unwrap();
    let trace = session.trace();
    assert_eq!((trace.random.len(), trace.damage.len()), (408, 522));
    assert_eq!(trace.random[387].id.kind, RandomKind::RandomConfig);
    assert_eq!(
        (trace.random[387].selected, trace.random[387].source),
        (1, RandomSource::Natural)
    );
}

fn with_knight_30512012<F>(check: F)
where
    F: FnOnce(&Session<'_>, &hsr_kernel::axis::session::Trace<'_>, &[RandomPoint], &Outcome),
{
    let (mut loader, mut config) = fixture();
    config.stage_id = 30512012;
    config.endgame = Endgame::AnomalyArbitration(PeakOptions {
        tier: Tier::Knight,
        cycle_limit: 7,
        rage_window_cycles: 4,
        reset_cycle_gauge_on_wave_switch: false,
        tag_buff_ids: vec![3033090],
        selected_buff_id: None,
    });
    let mut session = pause_every_draw(&config, &mut loader, 3301);
    let mut points = Vec::new();
    let score = loop {
        match session.advance() {
            Boundary::Decision(d) => submit_wait_or_basic(&mut session, d),
            Boundary::Chance(p) => {
                assert_eq!(p.cursor as usize, points.len(), "{:?}", p.id);
                session.resolve_random(&p.id, None).unwrap();
                points.push(p);
            }
            Boundary::Terminal(score) => break score,
            Boundary::Unknown(g) => {
                panic!("after {} steps {:?}: {}", g.prefix.len(), g.event, g.detail)
            }
            other => panic!("unexpected {other:?}"),
        }
    };
    assert_eq!(session.prefix().len(), 382);
    let hsr_kernel::stage::modes::ModeScore::Peak(peak) = &score else {
        panic!("expected Peak")
    };
    assert_eq!(peak.cycles, 7);
    assert_eq!(
        peak.reason,
        "SetLevelChallengeTurnLimit(Lose)/LevelChallengeTurnAcc"
    );
    assert_eq!(
        score.outcome(),
        hsr_kernel::stage::modes::NativeOutcome::Loss
    );
    let (review, direct) = replay_axis(&config, &mut loader, session.prefix(), 3301);
    assert_eq!(review.consumed, 382);
    assert_eq!(review.outcome, Outcome::Defeat(score));
    let direct = direct.unwrap();
    let trace = assert_same_battle(&session, &direct, &points);
    check(&session, &trace, &points, &review.outcome);
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
fn knight_30512012_pauses_on_retarget_and_modifier_chance_until_timeout() {
    with_knight_30512012(|session, trace, points, outcome| {
        // Skill05 now draws a lock target, shuffles, then rolls five projectiles and five burns.
        assert_eq!(points.len(), 637);
        assert_eq!(trace.turns.len(), 234);
        assert_eq!(
            points[56].id.ability,
            "Monster_XP_Elite02_02_Skill03_Phase02"
        );
        assert_eq!(points[56].id.kind, RandomKind::ModifierChance);
        assert_eq!(points[56].id.path, [0, 2]);
        assert_eq!(points[56].id.target.as_deref(), Some("UID_1511"));
        assert_eq!(
            points[96].id.ability,
            "Monster_XP_Elite02_02_Skill01_Phase02"
        );
        assert_eq!(points[96].id.kind, RandomKind::Retarget);
        assert_eq!(points[96].id.path, [0, 0, 0]);
        assert_eq!(points[96].candidates.len(), 4);
        assert_eq!(
            points[113].id.ability,
            "Monster_XP_Elite01_00_Skill05_Phase01"
        );
        assert_eq!(points[113].id.kind, RandomKind::EnemyTarget);
        assert!(points[113].id.path.is_empty());
        assert_eq!(points[113].candidates.len(), 4);
        assert_eq!(
            trace.random[113].selected_candidate().unwrap().value,
            "UID_1503"
        );
        let first_mod_targets: Vec<_> = points[122..127]
            .iter()
            .map(|p| {
                assert_eq!(p.id.ability, "Monster_XP_Elite01_00_Skill05_Phase02");
                assert_eq!(p.id.kind, RandomKind::ModifierChance);
                assert_eq!(p.id.path, [0, 1, 0, 0, 1]);
                assert_eq!(p.candidates.len(), 2);
                p.id.target.as_deref().unwrap()
            })
            .collect();
        assert_eq!(
            first_mod_targets,
            ["UID_1501", "UID_1506", "UID_1503", "UID_1506", "UID_1511"]
        );
        assert_eq!(
            points[632].id.ability,
            "Monster_W4_Claymore_00_Skill04_Phase01"
        );
        assert_eq!(points[632].id.kind, RandomKind::EnemyTarget);
        assert!(points[632].id.path.is_empty());
        assert_eq!(points[632].candidates.len(), 4);
        assert_eq!(
            trace.random[632].selected_candidate().unwrap().value,
            "UID_1503"
        );
        assert_eq!(
            points[633].id.ability,
            "Monster_W4_Claymore_00_Skill04_Phase02"
        );
        assert_eq!(points[633].id.kind, RandomKind::Retarget);
        assert_eq!(points[633].id.path, [0, 1]);
        assert_eq!(points[633].candidates.len(), 2);
        assert_eq!(
            trace.random[633].selected_candidate().unwrap().value,
            "Monster_4012010_1"
        );
        assert_eq!(
            draw_counts(points),
            HashMap::from([
                (RandomKind::Bounce, 280),
                (RandomKind::Crit, 125),
                (RandomKind::ByRandomChance, 26),
                (RandomKind::EnemyTarget, 32),
                (RandomKind::ModifierChance, 86),
                (RandomKind::Retarget, 88),
            ])
        );
        println!(
            "{} steps, {} stops, {:?}",
            session.prefix().len(),
            points.len(),
            outcome
        );
    });
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
fn unicorn_30128101_retarget_draws_both_before_marking_either() {
    let (mut loader, mut config) = fixture();
    config.stage_id = 30128101;
    config.pre_battle = None;
    config.endgame = Endgame::MemoryOfChaos(ChallengeOptions {
        group_id: 1038,
        tierce: false,
        selected_buff_id: None,
    });
    let mut session = pause_every_draw(&config, &mut loader, 3301);
    let mut points = Vec::new();
    let first = loop {
        match session.advance() {
            Boundary::Decision(d) if session.prefix().len() < 13 => {
                submit_wait_or_basic(&mut session, d)
            }
            Boundary::Chance(p) if p.id.kind == RandomKind::Retarget => break p,
            Boundary::Chance(p) => {
                assert_eq!(p.cursor as usize, points.len(), "{:?}", p.id);
                if p.cursor == 28 {
                    assert_eq!(session.prefix().len(), 13);
                }
                session.resolve_random(&p.id, None).unwrap();
                points.push(p);
            }
            other => panic!("expected a two-target draw: {other:?}"),
        }
    };
    assert_eq!(session.prefix().len(), 13);
    assert!(session.prefix().iter().all(|s| s.anchor.source.is_some()));
    assert_eq!(
        session.prefix()[12].anchor.window,
        Window::BetweenEnemyActions
    );
    assert_eq!(points.len(), 29);
    let aoe_target = &points[28];
    assert_eq!(aoe_target.id.kind, RandomKind::EnemyTarget);
    assert_eq!(
        aoe_target.id.ability,
        "Monster_W4_Unicorn_00_Skill03_Phase01"
    );
    assert_eq!(aoe_target.id.actor, "Monster_402302001");
    assert_eq!((aoe_target.cursor, aoe_target.id.occurrence), (28, 0));
    assert!(aoe_target.id.path.is_empty());
    assert_eq!(first.id.ability, "Monster_W4_Unicorn_00_Skill03_Phase02");
    assert_eq!((first.cursor, first.id.occurrence), (29, 0));
    assert_eq!(first.id.path, [0, 2, 0]);
    let pool: Vec<_> = first.candidates.iter().map(|c| c.value.as_str()).collect();
    assert_eq!(pool, ["UID_1506", "UID_1501", "UID_1511", "UID_1503"]);
    assert!(first.candidates.iter().all(|c| c.probability == 0.25));
    assert_eq!(aoe_target.candidates, first.candidates);
    let marked = |s: &Session<'_>| {
        let mut marks: Vec<_> = s
            .snapshot()
            .modifiers
            .into_iter()
            .filter(|m| m.name == "MMonster_W4_Unicorn_00_Skill03_Mark")
            .map(|m| (m.uid, m.owner.to_owned()))
            .collect();
        marks.sort_unstable();
        marks
            .into_iter()
            .map(|(_, owner)| owner)
            .collect::<Vec<_>>()
    };
    assert!(marked(&session).is_empty());
    let before = session.trace();
    assert_eq!(before.random.len(), 29);
    assert_eq!(before.random[28].id, aoe_target.id);
    assert_eq!(
        (before.random[28].selected, before.random[28].source),
        (2, RandomSource::Natural)
    );
    let mut second_id = first.id.clone();
    second_id.occurrence += 1;
    for (i, &a) in pool.iter().enumerate() {
        let mut branch = session.fork();
        assert_eq!(branch.resolve_random(&first.id, Some(a)), Ok(None));
        let Boundary::Chance(second) = branch.advance() else {
            panic!("missing second draw")
        };
        assert_eq!(second.id, second_id);
        assert_eq!(second.cursor, 30);
        let remaining: Vec<_> = second.candidates.iter().map(|c| c.value.as_str()).collect();
        assert_eq!(
            remaining,
            pool.iter().copied().filter(|&x| x != a).collect::<Vec<_>>()
        );
        assert!(second.candidates.iter().all(|c| c.probability == 1.0 / 3.0));
        assert!(marked(&branch).is_empty());
        assert_eq!(branch.trace().turns.len(), before.turns.len());
        let prior = serde_json::to_vec(&branch.trace()).unwrap();
        assert_eq!(
            branch.resolve_random(&first.id, None),
            Err(Reject::WrongAnchor)
        );
        assert!(matches!(
            branch.resolve_random(&second.id, Some(a)),
            Err(Reject::Illegal(_))
        ));
        assert_eq!(branch.advance(), Boundary::Chance(second.clone()));
        assert!(serde_json::to_vec(&branch.trace()).unwrap() == prior);
        for (j, &b) in remaining.iter().enumerate() {
            let mut pair = branch.fork();
            assert_eq!(pair.resolve_random(&second.id, Some(b)), Ok(None));
            assert!(matches!(pair.advance(), Boundary::Decision(_)));
            assert_eq!(marked(&pair), [a, b]);
            let trace = pair.trace();
            assert_eq!(trace.receipts, before.receipts);
            assert_eq!(trace.turns.len(), before.turns.len() + 1);
            assert_eq!(trace.random.len(), 31);
            assert_eq!(
                [trace.random[29].selected, trace.random[30].selected],
                [i, j]
            );
            assert!(trace.random[29..]
                .iter()
                .all(|d| d.source == RandomSource::Forced));
        }
    }
    assert_eq!(session.advance(), Boundary::Chance(first.clone()));
    for _ in 0..2 {
        let Boundary::Chance(p) = session.advance() else {
            panic!("missing natural draw")
        };
        assert_eq!(session.resolve_random(&p.id, None), Ok(None));
        points.push(p);
    }
    assert_eq!(points.len(), 31);
    let Boundary::Decision(d) = session.advance() else {
        panic!("expected next menu")
    };
    assert_eq!(marked(&session), ["UID_1503", "UID_1506"]);
    let (review, direct) = replay_axis(&config, &mut loader, session.prefix(), 3301);
    assert_eq!(review.consumed, 13);
    assert_eq!(review.outcome, Outcome::Exhausted { next: d.anchor });
    assert_same_battle(&session, &direct.unwrap(), &points);
    println!("13 v2 steps: c28 Skill03_Phase01 target + 4 x 3 target forks at c29/c30, all 31 natural stops match replay");
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
fn moc_30128041_resumes_wave_elation_and_after_attack_before_any_input() {
    let (mut loader, config) = fixture();
    let original = axis_sources::moc_30128041(config);
    // One extra crit roll for Sparxie removes the earlier draws, not the wave-two hits.
    let mut single = original.clone();
    let subs = &mut single.avatars[1].relics[5].subs;
    for (i, count) in [(1, 3), (2, 1)] {
        subs[i].count = count;
        subs[i].steps = count;
    }
    for (config, first, total) in [(original, 24, 37), (single, 0, 7)] {
        let mut session =
            Session::new_before_entry(&config, &mut loader, 117, Default::default()).unwrap();
        pause_draws(&mut session);
        let mut points = Vec::new();
        let score = loop {
            match session.advance() {
                Boundary::Chance(p) => {
                    assert_eq!(p.cursor as usize, points.len());
                    if (first..first + 4).contains(&p.cursor) {
                        let snap = session.snapshot();
                        assert_eq!((snap.wave, snap.turn, snap.action), (2, 0, 5));
                        assert!(snap.in_elation_time && session.prefix().is_empty());
                        assert_eq!((p.id.kind, p.id.attack), (RandomKind::Crit, 65));
                        assert_eq!(p.id.actor, "UID_1511");
                        assert_eq!(p.id.target_spawn, 11 + (p.cursor % 2) as usize);
                        assert_eq!(p.candidates[0].probability, 0.7856000009999999);
                        if p.cursor < first + 2 {
                            assert_eq!(p.id.ability, "Avatar_Nihilux_10_Skill04_Phase02");
                            assert_eq!(p.id.path, [2, 2]);
                        } else {
                            assert_eq!(p.id.ability, "Avatar_Pearl_00_Skill04_Phase02");
                            assert_eq!(p.id.path, [2, 4, 0]);
                        }
                        if p.cursor == first {
                            let mut partial = session.fork();
                            partial.pause_crits(false).unwrap();
                            assert_eq!(partial.resolve_random(&p.id, None), Ok(None));
                            let Boundary::Chance(next) = partial.advance() else {
                                panic!("expected enemy selection after the automatic skill")
                            };
                            assert_eq!(
                                (next.cursor, next.id.kind),
                                (first + 4, RandomKind::EnemyTarget)
                            );
                            assert!(!partial.snapshot().in_elation_time);
                        }
                        let hits = session.trace().damage.len();
                        for value in ["true", "false"] {
                            let mut branch = session.fork();
                            assert_eq!(branch.resolve_random(&p.id, Some(value)), Ok(None));
                            let trace = branch.trace();
                            assert_eq!(trace.damage[hits].is_crit, value == "true");
                            assert_eq!(trace.random.last().unwrap().source, RandomSource::Forced);
                            assert_eq!(trace.random.len(), points.len() + 1);
                            assert!(trace.receipts.is_empty());
                        }
                        let mut stale = p.id.clone();
                        stale.wave = 1;
                        assert_eq!(
                            session.resolve_random(&stale, None),
                            Err(Reject::WrongAnchor)
                        );
                        assert!(matches!(
                            session.resolve_random(&p.id, Some("invalid")),
                            Err(Reject::Illegal(_))
                        ));
                        assert_eq!(session.advance(), Boundary::Chance(p.clone()));
                        assert_eq!(session.trace().damage.len(), hits);
                        assert_eq!(session.resolve_random(&p.id, None), Ok(None));
                    } else {
                        session.resolve_random(&p.id, None).unwrap();
                    }
                    points.push(p);
                }
                Boundary::Decision(d) => {
                    let n = session.prefix().len();
                    let key = ["Skill02", "Skill21", "Skill21", "Skill11"][n];
                    assert_eq!(
                        (d.anchor.wave, d.anchor.turn, d.anchor.action),
                        (2, 2, 9 + n as u64)
                    );
                    session
                        .submit(&Step {
                            anchor: d.anchor,
                            command: Command::Cast {
                                actor: "UID_1501".into(),
                                kind: if n == 3 {
                                    ActionKind::Basic
                                } else {
                                    ActionKind::Skill
                                },
                                skill_key: key.into(),
                                targets: vec!["Monster_5013010".into()],
                            },
                        })
                        .unwrap();
                }
                Boundary::Terminal(score) => break score,
                other => panic!("unexpected boundary: {other:?}"),
            }
        };
        assert_eq!(points.len(), total);
        let (review, direct) = replay_axis(&config, &mut loader, session.prefix(), 117);
        assert_eq!(review.consumed, 4);
        assert_eq!(review.outcome, Outcome::Victory(score));
        assert_same_battle(&session, &direct.unwrap(), &points);
    }
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
fn moc_30128021_expected_hits_keep_the_final_wave_crit_and_immediate_verdict() {
    let (mut loader, config) = fixture();
    let mut config = axis_sources::moc_30128041(config);
    config.stage_id = 30128021;
    let prepared = config.prepare(&mut loader).unwrap();
    let mut direct = Session::from_prepared_expected(&prepared, 117).unwrap();
    let end = direct.advance();
    assert!(
        matches!(&end, Boundary::Terminal(score) if score.outcome() == hsr_kernel::stage::modes::NativeOutcome::Win)
    );
    let mut session = Session::from_prepared_before_entry(
        &prepared,
        117,
        EntryControls {
            expected_crit: true,
            ..Default::default()
        },
    )
    .unwrap();
    pause_draws(&mut session);
    let mut points = Vec::new();
    for cursor in 0..18 {
        let Boundary::Chance(p) = session.advance() else {
            panic!("missing stop at {cursor}")
        };
        assert_eq!((p.cursor, p.id.kind), (cursor, RandomKind::Crit));
        if cursor == 17 {
            assert_eq!(p.id.ability, "Avatar_Pearl_00_Skill04_Phase02");
            assert_eq!((p.id.wave, p.id.attack, p.id.target_spawn), (2, 60, 12));
            assert_eq!(p.id.path, [2, 4, 0]);
        }
        assert_eq!(session.resolve_random(&p.id, None), Ok(None));
        points.push(p);
    }
    assert_eq!(session.advance(), end);
    assert_eq!(session.snapshot().av, 0.0);
    assert!(session.prefix().is_empty());
    assert_same_battle(&session, &direct, &points);
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
fn knight_sequence_projectiles_match_uninterrupted_combat() {
    const PHASE1: &str = "Monster_XP_Elite01_00_Skill05_Phase01";
    const PHASE2: &str = "Monster_XP_Elite01_00_Skill05_Phase02";

    with_knight_30512012(|_session, trace, points, _outcome| {
        assert_eq!(points.len(), 637);
        let skill_turns: Vec<_> = trace
            .turns
            .iter()
            .filter(|t| t.ability_name == PHASE1)
            .collect();
        let actions: Vec<_> = skill_turns.iter().map(|t| t.action_seq).collect();
        assert_eq!(actions, [37, 70, 94, 110, 125, 143, 157, 173, 216]);

        let skill_draws: Vec<_> = trace
            .random
            .iter()
            .filter(|d| d.id.ability == PHASE1 || d.id.ability == PHASE2)
            .collect();
        assert_eq!(skill_draws.len(), 9 * 14);
        assert_eq!(points.iter().filter(|p| p.id.ability == PHASE1).count(), 9);
        assert_eq!(
            points.iter().filter(|p| p.id.ability == PHASE2).count(),
            9 * 13
        );

        let mut total_hits = 0;
        for (turn, cast_draws) in skill_turns.iter().zip(skill_draws.chunks_exact(14)) {
            let start = cast_draws[0].cursor;
            for (offset, draw) in cast_draws.iter().enumerate() {
                assert_eq!(draw.cursor, start + offset as u64);
                assert_eq!((draw.id.wave, draw.id.turn), (turn.wave, turn.turn_id));
            }
            assert_eq!(cast_draws[0].id.ability, PHASE1);
            assert_eq!(cast_draws[0].id.kind, RandomKind::EnemyTarget);
            assert!(cast_draws[0].id.path.is_empty());
            assert_eq!(cast_draws[0].candidates.len(), 4);

            // SetDynamicEntityParam("ProjectileFirstTarget") shuffles all 4 allies (4, 3, 2);
            // the unpicked fourth slot becomes projectile 0's target.
            let mut picked = Vec::with_capacity(3);
            for (occ, (draw, count)) in cast_draws[1..4].iter().zip([4, 3, 2]).enumerate() {
                assert_eq!(draw.id.ability, PHASE2);
                assert_eq!(draw.id.kind, RandomKind::Retarget);
                assert_eq!(draw.id.path, [0, 0]);
                assert_eq!(draw.id.occurrence, occ as u64);
                assert_eq!(draw.candidates.len(), count);
                picked.push(draw.selected_candidate().unwrap().value.as_str());
            }
            let leftover: Vec<_> = cast_draws[1]
                .candidates
                .iter()
                .map(|c| c.value.as_str())
                .filter(|v| !picked.contains(v))
                .collect();
            assert_eq!(leftover.len(), 1);

            // RetargetPerSequence draws 5 sequence targets before any projectile hits;
            // sequences 1..5 use ParamEntity while sequence 0 hits ProjectileFirstTarget.
            let mut expected_targets = Vec::with_capacity(5);
            expected_targets.push(leftover[0]);
            for (occ, draw) in cast_draws[4..9].iter().enumerate() {
                assert_eq!(draw.id.ability, PHASE2);
                assert_eq!(draw.id.kind, RandomKind::Retarget);
                assert_eq!(draw.id.path, [0, 1]);
                assert_eq!(draw.id.occurrence, occ as u64);
                assert_eq!(draw.candidates.len(), 4);
                if occ > 0 {
                    expected_targets.push(draw.selected_candidate().unwrap().value.as_str());
                }
            }

            let mod_targets: Vec<_> = cast_draws[9..14]
                .iter()
                .map(|draw| {
                    assert_eq!(draw.id.ability, PHASE2);
                    assert_eq!(draw.id.kind, RandomKind::ModifierChance);
                    assert_eq!(draw.id.path, [0, 1, 0, 0, 1]);
                    assert_eq!(draw.candidates.len(), 2);
                    draw.id.target.as_deref().unwrap()
                })
                .collect();
            assert_eq!(mod_targets, expected_targets);

            let hits = &trace.damage[turn.dmg_log_start..turn.dmg_log_end];
            assert_eq!(hits.len(), 5);
            let hit_targets: Vec<_> = hits
                .iter()
                .map(|h| {
                    assert_eq!(h.ability, PHASE2);
                    assert!(!h.is_dot);
                    assert!(h.target.starts_with("UID_") && h.final_dmg > 0.0);
                    h.target
                })
                .collect();
            assert_eq!(hit_targets, expected_targets);
            total_hits += hits.len();
        }
        assert_eq!(total_hits, 9 * 5);
        println!(
            "casts={} hits={} stops={} counts={:?}",
            skill_turns.len(),
            total_hits,
            points.len(),
            draw_counts(points)
        );
    });
}
