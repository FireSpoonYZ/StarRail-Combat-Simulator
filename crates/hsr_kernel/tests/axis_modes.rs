//! End-to-end counter and scoring checks, not a held-out success-rate experiment.
#[allow(dead_code)]
#[path = "fixtures/axis_sources.rs"]
mod axis_sources;

use hsr_data::{AbilityIndex, GameDataLoader};
use hsr_kernel::{
    axis::{
        session::{diagnose_legacy_axis, replay_axis, Boundary, Outcome, Session, Step},
        BattleInput, ChallengeOptions, Endgame, PeakOptions, PreBattle, Tier,
    },
    priority_table::ActionKind,
    simulator::strict::{Command, Decision, Window},
    stage::modes::{ChallengeScore, ModeProgress, ModeScore, NativeOutcome, NodeProgress},
};

const SEED: u64 = 3301;

fn wait_or_basic(menu: Decision) -> Step {
    let command = menu
        .legal
        .iter()
        .find(|c| matches!(c, Command::Wait))
        .or_else(|| {
            menu.legal.iter().find(|c| {
                matches!(
                    c,
                    Command::Cast {
                        kind: ActionKind::Basic,
                        ..
                    }
                )
            })
        })
        .expect("expected Wait or a legal basic attack")
        .clone();
    Step {
        anchor: menu.anchor,
        command,
    }
}

fn check_friend_select_draw(loader: &mut GameDataLoader, input: &BattleInput, count: usize) {
    use hsr_kernel::{
        simulator::strict::Reject,
        vm::random::{RandomKind, RandomSource},
    };
    let mut session = Session::new(input, loader, SEED).unwrap();
    for _ in 0..count {
        let Boundary::Decision(menu) = session.advance() else {
            panic!("expected menu")
        };
        session.submit(&wait_or_basic(menu)).unwrap();
    }
    session.pause_enemy_targets(true).unwrap();
    let point = match session.advance() {
        Boundary::Chance(point) => point,
        got => panic!("expected a FriendSelect draw, got {got:?}"),
    };
    assert_eq!(point.id.kind, RandomKind::EnemyTarget);
    assert_eq!(point.id.actor, "Monster_100202022_2");
    assert_eq!(point.id.ability, "Monster_W1_Soldier01_03_Skill02_Phase01");
    assert_eq!(
        point
            .candidates
            .iter()
            .map(|c| c.value.as_str())
            .collect::<Vec<_>>(),
        ["Monster_1013010", "Monster_1012021_1", "Monster_1012021_2"]
    );
    assert!(point.candidates.iter().all(|c| c.probability == 1.0 / 3.0));
    let mut wrong = point.id.clone();
    wrong.spawn += 1;
    assert_eq!(
        session.resolve_random(&wrong, None),
        Err(Reject::WrongAnchor)
    );
    assert!(matches!(
        session.resolve_random(&point.id, Some(&point.id.actor)),
        Err(Reject::Illegal(_))
    ));
    for (i, pick) in point.candidates.iter().enumerate() {
        let mut branch = session.fork();
        assert_eq!(
            branch.resolve_random(&point.id, Some(&pick.value)),
            Ok(None)
        );
        let trace = branch.trace();
        let draw = &trace.random[point.cursor as usize];
        assert_eq!((draw.selected, draw.source), (i, RandomSource::Forced));
        let marked: Vec<_> = branch
            .snapshot()
            .modifiers
            .into_iter()
            .filter(|m| m.name == "Monster_W1_Soldier01_03_Buff" && m.caster == point.id.actor)
            .map(|m| m.owner)
            .collect();
        assert_eq!(marked, [pick.value.as_str()]);
    }
    assert_eq!(session.advance(), Boundary::Chance(point.clone()));
    assert_eq!(session.snapshot().random_cursor, point.cursor);
    session.pause_enemy_targets(false).unwrap();
    assert_eq!(session.resolve_random(&point.id, None), Ok(None));
    let Boundary::Decision(next) = session.advance() else {
        panic!("expected next menu")
    };
    let (review, replay) = replay_axis(input, loader, session.prefix(), SEED);
    assert_eq!(review.consumed, count);
    assert_eq!(review.outcome, Outcome::Exhausted { next: next.anchor });
    let replay = replay.unwrap();
    assert_eq!(session.trace().random, replay.trace().random);
    assert_eq!(
        serde_json::to_value(session.snapshot()).unwrap(),
        serde_json::to_value(replay.snapshot()).unwrap()
    );
}

// Check the frozen menu at each input, then replay exactly those steps from a fresh world.
fn play(
    loader: &mut GameDataLoader,
    input: &BattleInput,
    seed: u64,
    fixed: Option<&[Step]>,
) -> ModeScore {
    let mut session = Session::new(input, loader, seed).unwrap();
    let mut saw_hp_expression = false;
    let mut completed_turns = vec![];
    let score = loop {
        let menu = match session.advance() {
            Boundary::Decision(menu) => menu,
            Boundary::Terminal(score) => break score,
            other => panic!("stage {}: {other:?}", input.stage_id),
        };
        let snapshot = session.snapshot();
        let again = session.snapshot();
        assert_eq!(snapshot.mode_progress, again.mode_progress);
        assert_eq!(snapshot.random_cursor, again.random_cursor);
        let progress = snapshot.mode_progress.unwrap();
        match progress {
            ModeProgress::MemoryOfChaos {
                rounds_left,
                wave_turns,
                ..
            } => {
                let elapsed = wave_turns.iter().sum::<u32>();
                assert_eq!(snapshot.countdown_ticks, Some(u64::from(elapsed)));
                assert_eq!(snapshot.challenge_turn_limit, Some(rounds_left + elapsed));
                if input.stage_id == 30128012 {
                    assert_eq!(snapshot.challenge_turn_limit, Some(29));
                }
            }
            ModeProgress::ApocalypticShadow {
                global_action_delay,
                remaining_raw,
                remaining,
                delay_points,
                hp_raw_if_ended,
            } => {
                assert_eq!(snapshot.countdown_ticks, None);
                assert_eq!(global_action_delay, snapshot.global_action_delay);
                assert_eq!(remaining_raw, 2000.0 - global_action_delay * 10.0);
                assert_eq!(remaining, remaining_raw.floor() as u32);
                assert_eq!(delay_points, remaining);
                saw_hp_expression |= hp_raw_if_ended.is_some_and(|v| v > 0.0 && v < 2000.0);
            }
            ModeProgress::Peak {
                rounds_left,
                target_turns,
                ..
            } => {
                let cycles = snapshot.challenge_turns_elapsed;
                assert_eq!(rounds_left + cycles, 7);
                if menu.anchor.actor == "BattleEvent_30502" {
                    match menu.anchor.window {
                        Window::BeforeAction | Window::AfterAction => {
                            assert_eq!(target_turns, None)
                        }
                        Window::AfterTurn => {
                            assert_eq!(target_turns, Some(cycles));
                            completed_turns.push((snapshot.wave, cycles));
                        }
                        _ => (),
                    }
                }
            }
        }
        let step = match fixed {
            Some(axis) => {
                let step = &axis[session.prefix().len()];
                assert_eq!(step.anchor, menu.anchor);
                assert!(menu.legal.contains(&step.command));
                step.clone()
            }
            None => wait_or_basic(menu),
        };
        session.submit(&step).unwrap();
    };
    if let Some(axis) = fixed {
        assert_eq!(session.prefix(), axis);
    }
    let snapshot = session.snapshot();
    eprintln!(
        "stage {} seed {seed}: {} steps, wave {}, action {}, AV {}, cursor {}, {:?}",
        input.stage_id,
        session.prefix().len(),
        snapshot.wave,
        snapshot.action,
        snapshot.av,
        snapshot.random_cursor,
        score
    );
    match input.endgame {
        Endgame::ApocalypticShadow(_) => {
            assert!(saw_hp_expression);
            if score.outcome() == NativeOutcome::Loss {
                // Xuanlu's ByAny admits AIFlag=3 for Skill05 and 5 for Skill06.
                let trace = session.trace();
                let boss: Vec<_> = trace
                    .turns
                    .iter()
                    .filter(|t| t.actor_name == "Monster_202401601" && matches!(t.turn_id, 12 | 18))
                    .map(|t| (t.turn_id, t.ability_name.as_str()))
                    .collect();
                assert_eq!(
                    boss,
                    [
                        (12, "Monster_W2_Xuanlu_00_Skill05_Phase01"),
                        (12, "Monster_W2_Xuanlu_00_IF_Skill07_Phase01"),
                        (18, "Monster_W2_Xuanlu_00_Skill06_Phase01"),
                        (18, "Monster_W2_Xuanlu_00_IF_Skill09_Phase01"),
                    ]
                );
            }
        }
        Endgame::AnomalyArbitration(_) => {
            assert_eq!(
                completed_turns,
                [(1, 1), (1, 2), (1, 3), (1, 4), (2, 5), (2, 6)]
            );
            assert_eq!(snapshot.countdown_ticks, Some(7));
            assert!(snapshot.turn < input.max_turns as i64);
        }
        _ => (),
    }
    let (review, replay) = replay_axis(input, loader, session.prefix(), seed);
    assert_eq!(review.consumed, session.prefix().len());
    assert_eq!(review.history_gap.as_deref(), snapshot.history_gap);
    assert_eq!(review.active_knight_stars, snapshot.active_knight_stars);
    let outcome = match score.outcome() {
        NativeOutcome::Win => Outcome::Victory(score.clone()),
        NativeOutcome::Loss => Outcome::Defeat(score.clone()),
    };
    assert_eq!(review.outcome, outcome);
    let replay = replay.unwrap();
    assert_eq!(replay.snapshot().random_cursor, snapshot.random_cursor);
    assert_eq!(replay.snapshot().mode_progress, snapshot.mode_progress);
    score
}

fn challenge(
    loader: &mut GameDataLoader,
    input: &BattleInput,
    seed: u64,
    fixed: Option<&[Step]>,
) -> ChallengeScore {
    let ModeScore::Challenge(score) = play(loader, input, seed, fixed) else {
        panic!("expected a challenge node")
    };
    score
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large Rust test stack"]
fn axis_modes_live_turn_targets_wave_ticks_handoff_and_shadow_settlement() {
    let root = std::env::var_os("HSR_AXIS_DATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480")
        });
    let index = AbilityIndex::load_with_cache(&root, None).unwrap();
    let mut loader = GameDataLoader::with_ability_index(root, index.into());
    let mut trained: BattleInput =
        serde_json::from_str(include_str!("../examples/axis480-peak-12-extreme-max.json")).unwrap();
    let mut knight = trained.clone();
    knight.stage_id = 30512012;
    knight.endgame = Endgame::AnomalyArbitration(PeakOptions {
        tier: Tier::Knight,
        cycle_limit: 7,
        rage_window_cycles: 4,
        reset_cycle_gauge_on_wave_switch: false,
        tag_buff_ids: vec![3033090],
        selected_buff_id: None,
    });
    let ModeScore::Peak(loss) = play(&mut loader, &knight, SEED, None) else {
        panic!("expected Knight")
    };
    assert_eq!(
        (loss.outcome, loss.cycles, loss.stars),
        (NativeOutcome::Loss, 7, Some(0))
    );
    assert_eq!(
        loss.reason,
        "SetLevelChallengeTurnLimit(Lose)/LevelChallengeTurnAcc"
    );
    assert_eq!(loss.targets[0].actual, None);
    assert_eq!(loss.avatar_ids, [1506, 1501, 1511, 1503]);
    assert_eq!(loss.relic_count, Some(24));

    let mut moc = trained.clone();
    moc.stage_id = 30128011;
    moc.endgame = Endgame::MemoryOfChaos(ChallengeOptions {
        group_id: 1038,
        tierce: false,
        selected_buff_id: None,
    });
    moc.avatars = trained.avatars[2..].to_vec();
    moc.pre_battle = None;
    check_friend_select_draw(&mut loader, &moc, 22);
    let old: Vec<Step> =
        serde_json::from_str(include_str!("fixtures/axis480-moc-5701-node1.json")).unwrap();
    assert_eq!(old.len(), 71);
    let (review, _) = diagnose_legacy_axis(&moc, &mut loader, &old, SEED);
    assert!(review.legacy_diagnostic);
    eprintln!("first node before modifier rolls: {review:?}");
    assert_eq!(review.consumed, 54);
    let Outcome::WrongAnchor { expected, actual } = review.outcome else {
        panic!("expected first divergence")
    };
    assert_eq!(expected, old[54].anchor);
    assert_eq!(
        (expected.actor.as_str(), expected.window),
        ("Monster_1013010", Window::BeforeAction)
    );
    assert_eq!(
        (actual.actor.as_str(), actual.window),
        ("UID_1511", Window::Primary)
    );

    // Independently recorded after real Taunt draws. Share only the identical 54-step prefix.
    let upper = axis_sources::moc_upper();
    assert_eq!(upper.len(), 60);
    assert_eq!(
        upper[0].command,
        Command::Cast {
            actor: "UID_1511".into(),
            kind: ActionKind::Skill,
            skill_key: "Skill02".into(),
            targets: vec!["UID_1503".into()]
        }
    );
    let first = challenge(&mut loader, &moc, SEED, Some(&upper));
    assert_eq!(first.node.outcome, NativeOutcome::Win);
    assert_eq!(first.node.avatar_ids, [1511, 1503]);
    assert_eq!(first.node.relic_count, Some(12));
    assert_eq!(first.floor, None);
    assert_eq!(
        first.node.progress,
        NodeProgress::MemoryOfChaos {
            wave_turns: vec![0, 1],
            avatar_deaths: vec![],
            incapacitated: vec![],
        }
    );

    moc.avatars = trained.avatars[..2].to_vec();
    check_friend_select_draw(&mut loader, &moc, 7);
    // The historical node in this fixture is not today's upper result. Reuse its inputs only.
    let lower = axis_sources::moc_lower();
    assert_eq!(lower.len(), 7);
    moc.stage_id = 30128012;
    moc.pre_battle = Some(PreBattle {
        technique_order: vec![1, 0],
        attacker_slot: 0,
    });
    moc.challenge_history.push(first.node);
    let mut duplicate = moc.clone();
    duplicate.avatars = trained.avatars[2..].to_vec();
    let gap = Session::new(&duplicate, &mut loader, SEED).err().unwrap();
    assert!(gap.detail.contains("duplicate avatar 1511"));
    assert!(gap.prefix.is_empty());

    let mut legacy = serde_json::to_value(&moc).unwrap();
    let record = legacy["challengeHistory"][0].as_object_mut().unwrap();
    record.remove("avatar_ids");
    record.remove("relic_count");
    let legacy: BattleInput = serde_json::from_value(legacy).unwrap();
    let (_, summary) = legacy.build_with_summary(&mut loader, SEED).unwrap();
    assert_eq!(summary.challenge_turn_limit, Some(29));
    let gap = summary.history_gap.as_deref().unwrap();
    assert!(gap.contains("missing avatar_ids"));
    assert!(gap.contains("equipment occupancy unverified"));
    let local = challenge(&mut loader, &legacy, SEED, Some(&lower));
    assert_eq!(local.node.outcome, NativeOutcome::Win);
    assert_eq!(local.floor, None);

    let next = serde_json::from_slice(&serde_json::to_vec(&moc).unwrap()).unwrap();
    let second = challenge(&mut loader, &next, SEED, Some(&lower));
    assert_eq!(second.node, local.node);
    let floor = second.floor.unwrap();
    assert_eq!(floor.outcome, NativeOutcome::Win);
    assert_eq!(floor.rounds_left, Some(29));
    assert_eq!(
        floor
            .targets
            .iter()
            .map(|t| (t.id, t.met))
            .collect::<Vec<_>>(),
        [(251, Some(true)), (252, Some(true)), (253, Some(true))]
    );
    assert_eq!(
        (floor.targets[2].threshold, floor.targets[2].actual),
        (None, Some(0))
    );
    assert_eq!(floor.stars, Some(3));

    trained.stage_id = 420601;
    trained.endgame = Endgame::ApocalypticShadow(ChallengeOptions {
        group_id: 3024,
        tierce: false,
        selected_buff_id: Some(3111092),
    });
    let shadow = challenge(&mut loader, &trained, SEED, None);
    assert_eq!(shadow.node.outcome, NativeOutcome::Win);
    assert_eq!(shadow.floor, None);
    let NodeProgress::ApocalypticShadow(points) = shadow.node.progress else {
        panic!("expected Shadow")
    };
    assert_eq!(
        (points.hp_points, points.delay_points, points.total),
        (Some(2000), 1886, Some(3886))
    );

    trained.avatars.drain(..3);
    trained.pre_battle = None;
    let timeout: Vec<Step> =
        serde_json::from_str(include_str!("fixtures/axis480-shadow-420601-timeout.json")).unwrap();
    assert_eq!(timeout.len(), 36);
    for (seed, count) in [(SEED, 0), (71, 2)] {
        let (review, _) = diagnose_legacy_axis(&trained, &mut loader, &timeout, seed);
        assert!(review.legacy_diagnostic);
        assert_eq!(review.consumed, count);
        let Outcome::Unknown(gap) = review.outcome else {
            panic!("expected forced attack gap")
        };
        let forced = gap.unresolved_target.as_ref().unwrap();
        assert_eq!(forced.selector, "STAT_Crazy");
        assert_eq!(forced.id.actor, "UID_1503");
        assert_eq!(
            forced.config["sources"][0]["ability"],
            "Monster_W2_Xuanlu_01_Skill01_Phase02_RL"
        );
        assert_eq!(
            forced.config["sources"][0]["modifier"],
            "MCommon_CTRL_Crazy"
        );
        assert!(forced.candidates.iter().all(|c| c.probability.is_none()));
        assert_eq!(gap.pending_random, None);
        let mut bare = gap.prefix.clone();
        for step in &mut bare {
            assert!(step.anchor.source.take().is_some());
        }
        assert_eq!(bare, timeout[..count]);
        eprintln!(
            "stage {} seed {seed}: {count} steps, {:?} {}",
            trained.stage_id, gap.event, gap.detail
        );
    }
    // Seed 99 was independently recorded with the same commands; the old 3301 route stops at zero.
    let recorded = axis_sources::bind(
        timeout,
        include_str!("fixtures/axis480-shadow-420601-timeout-99-sources.json"),
    );
    let timed = challenge(&mut loader, &trained, 99, Some(&recorded));
    assert_eq!(timed.node.outcome, NativeOutcome::Loss);
    assert_eq!(
        timed.node.reason,
        "StrongChallenge_Scoring_Ability_0002/TimeLimit"
    );
    let NodeProgress::ApocalypticShadow(points) = timed.node.progress else {
        panic!("expected Shadow")
    };
    assert_eq!((points.remaining, points.delay_points), (0, 0));
    assert!(points.hp_raw.is_some_and(|v| v > 0.0 && v.fract() != 0.0));
    assert_eq!((points.hp_points, points.total), (None, None));
}
