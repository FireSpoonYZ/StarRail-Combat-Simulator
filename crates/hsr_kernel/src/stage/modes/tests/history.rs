//! Inject settlement boundaries to check record validation; these are not live clear claims.
use super::{
    loader_480, ChallengeJudge, ModeJudge, NativeOutcome, NodeProgress, NodeScore, PeakJudge,
    PeakScore,
};
use crate::axis::{Avatar, BattleInput};
use crate::entity::{Entity, EntityId};
use crate::simulator::TurnSimulator;
use hsr_data::GameDataLoader;

fn team() -> Vec<Avatar> {
    serde_json::from_str::<BattleInput>(include_str!(
        "../../../../examples/axis480-peak-12-extreme-max.json"
    ))
    .unwrap()
    .avatars
}

fn knight(loader: &mut GameDataLoader, stage: i64, id: i64, turns: u32) -> PeakScore {
    let mut judge = PeakJudge::load(loader, stage, None).unwrap();
    judge.lineup.avatar_ids = vec![id];
    judge.lineup.relic_count = Some(0);
    judge.lineup.cones = vec![format!("cone-{id}")];
    judge
        .score(
            NativeOutcome::Win,
            "Stage_WriteLocalWin",
            turns,
            Some(turns),
            &[],
        )
        .unwrap()
}

#[test]
#[ignore = "requires fixed 4.8.0 tables from prepare-axis480.sh"]
fn knight_best_uses_complete_snapshots_and_validates_retries_not_king_roster() {
    let mut loader = loader_480();
    let a = vec![
        knight(&mut loader, 30512011, 1001, 2),
        knight(&mut loader, 30512012, 1501, 3),
        knight(&mut loader, 30512013, 1511, 5),
    ];
    let b = vec![
        knight(&mut loader, 30512011, 1224, 5),
        knight(&mut loader, 30512012, 1501, 2),
        knight(&mut loader, 30512013, 1511, 2),
    ];
    let reset = b[1..].to_vec();
    assert_eq!(
        ModeJudge::best_knight_stars(&mut loader, &[reset.clone()]),
        Ok(None)
    );
    assert_eq!(
        ModeJudge::best_knight_stars(&mut loader, &[a.clone(), b.clone(), reset]),
        Ok(Some(7))
    ); // 6, 7; never 3+3+3
    let mut saved = a.clone();
    saved[1].group_id = 11;
    assert!(ModeJudge::best_knight_stars(&mut loader, &[b.clone(), saved]).is_err());
    for (field, value) in [
        ("avatar_ids", serde_json::json!([1224])),
        ("light_cone_instance_ids", serde_json::json!(["cone-1001"])),
        ("cycles", serde_json::json!(7)),
        ("reason", serde_json::json!("Stage_WriteLocalLose")),
    ] {
        let mut bad = serde_json::to_value(&a).unwrap();
        bad[1][field] = value;
        let bad = serde_json::from_value(bad).unwrap();
        assert!(
            ModeJudge::best_knight_stars(&mut loader, &[bad]).is_err(),
            "{field}"
        );
    }
    let mut current = team();
    let mut king = ModeJudge::Peak(PeakJudge::load(&mut loader, 30512022, Some(3033096)).unwrap());
    current[0].light_cone_instance_id = Some("cone-1001".into());
    king.validate_lineup(&mut loader, &current, &a).unwrap();
    assert_eq!(king.active_knight_stars(), Some(6));
    assert!(king
        .history_gap()
        .unwrap()
        .contains("equipment occupancy unverified"));
    let mut old = a.clone();
    old[0].avatar_ids.clear();
    king.validate_lineup(&mut loader, &current, &old).unwrap();
    assert_eq!(king.active_knight_stars(), None);
    assert!(king.history_gap().unwrap().contains("missing avatar_ids"));
    assert_eq!(
        ModeJudge::best_knight_stars(&mut loader, &[a.clone(), old.clone()]),
        Ok(None)
    );
    let missing = PeakJudge::load(&mut loader, 30512011, None).unwrap();
    old[0] = missing
        .score(
            NativeOutcome::Win,
            "Stage_WriteLocalWin",
            2,
            Some(2),
            &["UID_1501".into()],
        )
        .unwrap();
    assert!(ModeJudge::best_knight_stars(&mut loader, &[old]).is_err());

    let mut retry = ModeJudge::Peak(PeakJudge::load(&mut loader, 30512011, None).unwrap());
    current.truncate(1);
    current[0].id = 1224;
    retry.validate_lineup(&mut loader, &current, &a).unwrap(); // same base as 1001
    current[0].light_cone_instance_id = Some("cone-1501".into());
    assert!(retry.validate_lineup(&mut loader, &current, &a).is_err());
    current[0].light_cone_instance_id = None;
    current[0].id = 1413;
    assert!(retry.validate_lineup(&mut loader, &current, &a).is_err());
    retry
        .validate_lineup(&mut loader, &current, &a[1..])
        .unwrap(); // reset the original record
    current[0].id = 1501;
    assert!(retry
        .validate_lineup(&mut loader, &current, &a[1..])
        .is_err());
}

fn node(
    loader: &mut GameDataLoader,
    stage: i64,
    history: &[NodeScore],
    actor: &Avatar,
) -> ModeJudge {
    let (group, buff) = match stage {
        420594 => (3024, Some(3111083)),
        420604 => (3024, Some(3111092)),
        420614 => (3024, Some(3111089)),
        _ => (1038, None),
    };
    let judge = ChallengeJudge::load(loader, stage, group, true, buff, history).unwrap();
    let mut judge = ModeJudge::Challenge(judge);
    judge
        .validate_lineup(loader, std::slice::from_ref(actor), &[])
        .unwrap();
    judge
}

fn settle(judge: &ModeJudge, elapsed: u32) -> super::ChallengeScore {
    let ModeJudge::Challenge(judge) = judge else {
        unreachable!()
    };
    let mut sim = TurnSimulator::new();
    let world = &mut sim.world;
    world.native_challenge = true;
    world.stage_id = judge.rules.stage_id.try_into().unwrap();
    world.challenge_turn_limit = judge.remaining_turn_limit().unwrap();
    if let Some(name) = judge.countdown_actor() {
        let mut actor = Entity::new(EntityId(1), name, 100.0, 1000.0, false);
        actor.avatar_id = 30151;
        actor.is_countdown = true;
        world.add_entity(actor);
        world.challenge_turns_elapsed = elapsed;
        world.challenge_turn_waves = vec![1; elapsed as usize];
    } else {
        world.global_action_delay = f64::from(elapsed) / 10.0;
    }
    world
        .triggered_custom_strings
        .push("Stage_WriteLocalWin".into());
    judge
        .check(&sim, u64::from(sim.world.challenge_turns_elapsed), false)
        .unwrap()
        .unwrap()
}

#[test]
#[ignore = "requires fixed 4.8.0 tables from prepare-axis480.sh"]
fn tierce_validates_three_bound_nodes_and_exact_bonus_thresholds() {
    let mut loader = loader_480();
    let team = team();
    let first = settle(&node(&mut loader, 30128121, &[], &team[0]), 4);
    assert_eq!(first.floor, None);
    let mut history = vec![first.node];
    assert!(ChallengeJudge::load(&mut loader, 30128123, 1038, true, None, &history).is_err());
    let second = settle(&node(&mut loader, 30128122, &history, &team[1]), 4);
    assert_eq!(second.floor, None);
    history.push(second.node);
    let last = node(&mut loader, 30128123, &history, &team[2]);
    for (spent, left, met) in [(4, 33, true), (5, 32, false)] {
        let floor = settle(&last, spent).floor.unwrap();
        assert_eq!((floor.rounds_left, floor.stars), (Some(left), Some(3)));
        let target = floor.tierce_target.unwrap();
        assert_eq!(
            (target.id, target.threshold, target.met),
            (600, Some(33), Some(met))
        );
    }
    let mut bad = history.clone();
    bad[1].tierce = false;
    assert!(ChallengeJudge::load(&mut loader, 30128123, 1038, true, None, &bad).is_err());
    let NodeProgress::MemoryOfChaos { avatar_deaths, .. } = &mut history[0].progress else {
        unreachable!()
    };
    avatar_deaths.push("UID_1506".into());
    let revived = settle(&node(&mut loader, 30128123, &history, &team[2]), 4)
        .floor
        .unwrap();
    assert_eq!(
        (revived.stars, revived.tierce_target.unwrap().met),
        (None, None)
    );
    let NodeProgress::MemoryOfChaos { incapacitated, .. } = &mut history[0].progress else {
        unreachable!()
    };
    incapacitated.push("UID_1506".into()); // prior win cannot have its entire roster incapacitated
    assert!(ChallengeJudge::load(&mut loader, 30128123, 1038, true, None, &history).is_err());

    let first = settle(&node(&mut loader, 420594, &[], &team[0]), 600);
    let second = settle(&node(&mut loader, 420604, &[], &team[1]), 600);
    let mut history = vec![first.node, second.node];
    let partial = node(&mut loader, 420614, &history[..1], &team[2]);
    assert!(partial
        .history_gap()
        .unwrap()
        .contains("missing challenge nodes"));
    assert_eq!(settle(&partial, 600).floor, None);
    let third = node(&mut loader, 420614, &history, &team[2]);
    for (spent, total, met) in [(600, 10200, true), (601, 10199, false)] {
        let floor = settle(&third, spent).floor.unwrap();
        assert_eq!((floor.total_points, floor.stars), (Some(total), Some(3)));
        let target = floor.tierce_target.unwrap();
        assert_eq!(
            (target.id, target.threshold, target.met),
            (5000, Some(10200), Some(met))
        );
    }
    history[1].selected_buff_id = Some(3111083);
    assert!(
        ChallengeJudge::load(&mut loader, 420614, 3024, true, Some(3111089), &history).is_err()
    );
}

#[test]
#[ignore = "requires fixed 4.8.0 tables from prepare-axis480.sh"]
fn history_validates_path_identity_and_opaque_equipment_instances_without_template_matching() {
    let mut loader = loader_480();
    let mut team = team();
    for (slot, avatar) in team.iter_mut().enumerate() {
        avatar.light_cone_instance_id = Some(format!("{slot}:0"));
        for (i, relic) in avatar.relics.iter_mut().enumerate() {
            relic.instance_id = Some(format!("{slot}:{i}")); // same text as cone is a different namespace
        }
    }
    let mut history = vec![settle(&node(&mut loader, 30128121, &[], &team[0]), 2).node];
    history.push(settle(&node(&mut loader, 30128122, &history, &team[1]), 2).node);
    let mut current = node(&mut loader, 30128123, &history, &team[2]);
    assert_eq!(current.history_gap(), None);
    let mut actor = team[2].clone();
    for id in ["", " leading", "trailing ", "0:0"] {
        actor.light_cone_instance_id = Some(id.into());
        assert!(current
            .validate_lineup(&mut loader, &[actor.clone()], &[])
            .is_err());
    }
    actor.light_cone_instance_id = Some("90071992547409931234567890".into());
    actor.relics[3].instance_id = Some("0:2".into());
    assert!(current
        .validate_lineup(&mut loader, &[actor.clone()], &[])
        .is_err());
    actor.relics[3].instance_id = None;
    current.validate_lineup(&mut loader, &[actor], &[]).unwrap();
    assert_eq!(
        current.history_gap(),
        Some("equipment occupancy unverified")
    );
    assert_eq!(settle(&current, 2).floor.unwrap().stars, Some(3));
    let mut old = history.clone();
    old[0].avatar_ids.clear();
    for (id, allowed) in [(1506, true), (1511, false), (999999, false)] {
        let NodeProgress::MemoryOfChaos { avatar_deaths, .. } = &mut old[0].progress else {
            unreachable!()
        };
        *avatar_deaths = vec![format!("UID_{id}"); 2]; // a revive does not occupy two slots
        let mut judge = ModeJudge::Challenge(
            ChallengeJudge::load(&mut loader, 30128123, 1038, true, None, &old).unwrap(),
        );
        assert_eq!(
            judge.validate_lineup(&mut loader, &team[2..3], &[]).is_ok(),
            allowed,
            "legacy {id}"
        );
        if allowed {
            assert!(judge.history_gap().unwrap().contains("missing avatar_ids"));
            assert_eq!(settle(&judge, 2).floor, None);
        }
    }
    let NodeProgress::MemoryOfChaos {
        avatar_deaths,
        incapacitated,
        ..
    } = &mut old[0].progress
    else {
        unreachable!()
    };
    *avatar_deaths = [1506, 1503, 1002, 1213]
        .map(|id| format!("UID_{id}"))
        .to_vec();
    incapacitated.clone_from(avatar_deaths);
    let mut invalid_win = ModeJudge::Challenge(
        ChallengeJudge::load(&mut loader, 30128123, 1038, true, None, &old).unwrap(),
    );
    assert!(invalid_win
        .validate_lineup(&mut loader, &team[2..3], &[])
        .is_err());
    for (a, b, allowed) in [
        (1001, 1224, false),
        (8001, 8010, false),
        (1002, 1213, true),
        (1006, 1506, true),
        (1224, 1413, true),
        (999999, 1506, false),
    ] {
        history[0].avatar_ids = vec![a];
        let mut judge = ModeJudge::Challenge(
            ChallengeJudge::load(&mut loader, 30128123, 1038, true, None, &history).unwrap(),
        );
        team[2].id = b;
        assert_eq!(
            judge.validate_lineup(&mut loader, &team[2..3], &[]).is_ok(),
            allowed,
            "{a}/{b}"
        );
    }
}
