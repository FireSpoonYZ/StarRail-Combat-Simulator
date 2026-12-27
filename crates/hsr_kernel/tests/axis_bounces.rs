//! Silver Wolf's live bounces, confirmation inputs and cross-wave succession.
#[allow(dead_code)]
#[path = "fixtures/axis_sources.rs"]
mod axis_sources;

use hsr_data::{AbilityIndex, GameDataLoader};
use hsr_kernel::{
    axis::{
        session::{replay_axis, Boundary, Outcome, Session, Step},
        BattleInput, ChallengeOptions, Endgame,
    },
    entity::DeathState,
    expr::dotnet_hash,
    priority_table::ActionKind,
    scheduler::InsertListener,
    simulator::strict::{Command, Reject, SourceAnchor},
    vm::random::{RandomKind, RandomPoint, RandomSource},
};
use std::path::PathBuf;

const ACTOR: &str = "UID_1506";

fn fixture() -> (GameDataLoader, BattleInput, Vec<Step>) {
    let data = std::env::var_os("HSR_AXIS_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480"));
    let index = AbilityIndex::load_with_cache(&data, None).unwrap();
    let loader = GameDataLoader::with_ability_index(data, index.into());
    let config: BattleInput =
        serde_json::from_str(include_str!("../examples/axis480-peak-12-extreme-max.json")).unwrap();
    let mut steps = axis_sources::peak_verdict();
    steps.truncate(8);
    (loader, config, steps)
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
fn silverwolf_480_round_robin_changes_only_the_named_actors_bounce_draws() {
    let (mut loader, config, steps) = fixture();
    let (review, natural) = replay_axis(&config, &mut loader, &steps, 71);
    let Outcome::Exhausted { next } = review.outcome else {
        panic!("{review:?}")
    };
    assert_eq!(review.consumed, steps.len());
    let mut natural = natural.unwrap();
    assert!(natural.round_robin_bounces(Some(ACTOR.into())).is_err());
    let expected = natural.trace();
    assert!(expected
        .random
        .iter()
        .all(|e| e.source == RandomSource::Natural));

    let mut search = Session::new(&config, &mut loader, 71).unwrap();
    search.round_robin_bounces(Some(ACTOR.into())).unwrap();
    let mut shots = 0;
    let mut boxes = Vec::new();
    let mut damage_indices = Vec::new();
    let mut counts = [[0; 3]; 2];
    loop {
        match search.advance() {
            Boundary::Decision(d) => {
                let Some(step) = steps.get(search.prefix().len()) else {
                    assert_eq!(d.anchor, next);
                    break;
                };
                if search.prefix().len() == 4 {
                    // Stop at the next bullet or box, before any item damage can enter the range.
                    search.pause_bounces(true).unwrap();
                    search.pause_random_configs(true).unwrap();
                }
                search.submit(step).unwrap();
            }
            Boundary::Chance(point) => {
                let before = search.trace().damage.len();
                search.resolve_random(&point.id, None).unwrap();
                let observed = search.trace();
                let i = point.cursor as usize;
                let original = &expected.random[i];
                let steered = &observed.random[i];
                assert_eq!(point.id.actor, ACTOR);
                assert_eq!(original.id, point.id);
                assert_eq!(original.candidates, point.candidates);
                if point.id.kind == RandomKind::RandomConfig {
                    boxes.push((shots, i, steered.selected));
                    continue;
                }
                assert_eq!(point.id.kind, RandomKind::Bounce);
                assert_eq!(
                    point
                        .candidates
                        .iter()
                        .map(|c| c.value.as_str())
                        .collect::<Vec<_>>(),
                    [
                        "Monster_503501202",
                        "Monster_503202201_1",
                        "Monster_503203201_1"
                    ]
                );
                assert!(point.candidates.iter().all(|c| c.probability == 1. / 3.));
                assert_eq!(steered.source, RandomSource::RoundRobin);
                assert_eq!(steered.selected, shots % point.candidates.len());
                assert_eq!(observed.damage.len(), before + 1);
                for (j, (hit, draw)) in [
                    (&expected.damage[before], original),
                    (&observed.damage[before], steered),
                ]
                .into_iter()
                .enumerate()
                {
                    assert_eq!(hit.actor, ACTOR);
                    assert_eq!(hit.ability, draw.id.ability);
                    assert_eq!(hit.target, draw.candidates[draw.selected].value);
                    assert!(hit.final_dmg.is_finite() && hit.final_dmg > 0.);
                    counts[j][draw.selected] += 1;
                }
                damage_indices.push(before);
                shots += 1;
            }
            other => panic!("unexpected boundary: {other:?}"),
        }
    }
    search.finish_random_controls().unwrap();
    let actual = search.trace();
    assert_eq!(actual.prefix, expected.prefix);
    assert_eq!(actual.receipts, expected.receipts);
    assert_eq!(expected.random.len(), 132);
    assert_eq!(actual.random.len(), expected.random.len());
    for (a, b) in actual.random.iter().zip(&expected.random) {
        assert_eq!(a.cursor, b.cursor);
        if a.id.actor != ACTOR || a.id.kind != RandomKind::Bounce {
            assert_eq!(a, b);
        }
    }
    assert_eq!(shots, 100);
    assert_eq!(boxes, [(34, 63, 0), (68, 98, 2), (100, 131, 0)]);
    assert_eq!(counts, [[33, 30, 37], [34, 33, 33]]);
    for (session, trace) in [(&natural, &expected), (&search, &actual)] {
        let turn = trace.turns.last().unwrap();
        let range = turn.dmg_log_start..turn.dmg_log_end;
        assert!(damage_indices.iter().all(|i| range.contains(i)));
        let damage: f64 = damage_indices
            .iter()
            .map(|&i| trace.damage[i].final_dmg)
            .sum();
        let snapshot = session.snapshot();
        let enemies: Vec<_> = snapshot
            .units
            .iter()
            .filter(|u| u.entity.is_enemy)
            .collect();
        assert_eq!(enemies.len(), 3);
        assert!(enemies.iter().all(|u| u.death_state == DeathState::Alive));
        println!("shots={shots} bullet_damage={damage} action_hits={} action_damage={} counts={counts:?} boxes={boxes:?}", range.len(), turn.damage_dealt);
    }
}

fn check_wave_retarget(session: &mut Session<'_>, point: &RandomPoint, command: &Command) {
    assert_eq!((point.id.kind, point.id.attack), (RandomKind::Retarget, 66));
    assert_eq!(point.id.path, [0, 0]);
    let snap = session.snapshot();
    assert_eq!((snap.wave, snap.action, snap.random_cursor), (2, 13, 26));
    assert_eq!(session.prefix().len(), 5);
    assert_eq!(session.trace().damage.len(), 46);
    let observe = |s: &Session<'_>| serde_json::to_value((s.snapshot(), s.trace())).unwrap();
    let pending = observe(session);
    let mut stale = point.id.clone();
    stale.wave = 1;
    assert_eq!(
        session.resolve_random(&stale, None),
        Err(Reject::WrongAnchor)
    );
    assert!(matches!(
        session.resolve_random(&point.id, Some("Monster_402302001")),
        Err(Reject::Illegal(_))
    ));
    for (i, candidate) in point.candidates.iter().enumerate() {
        let mut fork = session.fork();
        assert_eq!(
            fork.resolve_random(&point.id, Some(&candidate.value)),
            Ok(None)
        );
        let Boundary::Decision(menu) = fork.advance() else {
            panic!("expected a succession insert")
        };
        assert_eq!((menu.anchor.wave, menu.anchor.action), (2, 14));
        assert_eq!(menu.legal, std::slice::from_ref(command));
        let trace = fork.trace();
        assert_eq!(
            (trace.receipts.len(), trace.damage.len(), trace.random.len()),
            (5, 49, 27)
        );
        assert_eq!(
            (trace.random[26].source, trace.random[26].selected),
            (RandomSource::Forced, i)
        );
    }
    assert_eq!(session.advance(), Boundary::Chance(point.clone()));
    assert!(observe(session) == pending);
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
fn silverwolf_480_on_wave_monster_continues_the_remaining_shots_and_boxes() {
    const LAST: &str = "Monster_402302001";
    const NEXT: [&str; 3] = ["Monster_5014010", "Monster_5012070_1", "Monster_5012080_1"];
    let (mut loader, mut config, _) = fixture();
    config.stage_id = 30128101;
    config.endgame = Endgame::MemoryOfChaos(ChallengeOptions {
        group_id: 1038,
        tierce: false,
        selected_buff_id: None,
    });
    let mut session = Session::new(&config, &mut loader, 71).unwrap();
    session.pause_bounces(true).unwrap();
    session.pause_crits(true).unwrap();
    session.pause_random_configs(true).unwrap();
    session.pause_random_chances(true).unwrap();
    session.pause_modifier_chances(true).unwrap();
    session.pause_enemy_targets(true).unwrap();
    session.pause_retargets(true).unwrap();
    let cast = |actor: &str, kind, key: &str, targets: &[&str]| Command::Cast {
        actor: actor.into(),
        kind,
        skill_key: key.into(),
        targets: targets.iter().map(|&name| name.into()).collect(),
    };
    let commands = [
        cast("UID_1501", ActionKind::Basic, "Skill01", &[LAST]),
        cast("UID_1511", ActionKind::Skill, "Skill02", &[ACTOR]),
        cast(ACTOR, ActionKind::Ultimate, "Skill03", &[ACTOR]),
        cast("UID_1503", ActionKind::Ultimate, "Skill03", &[ACTOR]),
        cast(ACTOR, ActionKind::Basic, "Skill11", &[LAST]),
        cast(ACTOR, ActionKind::Basic, "Skill11", &NEXT),
        Command::Confirm,
        Command::Confirm,
        Command::Confirm,
    ];
    let mut shots = 0;
    let mut boxes = Vec::new();
    let mut stops = 0;
    let next = loop {
        match session.advance() {
            Boundary::Decision(d) => {
                let n = session.prefix().len();
                let Some(command) = commands.get(n) else {
                    break d.anchor;
                };
                if n >= 4 {
                    assert_eq!(d.legal, std::slice::from_ref(command));
                }
                if n == 4 {
                    assert_eq!(session.snapshot().random_cursor, 26);
                }
                if n == 5 {
                    let Some(SourceAnchor::Insert(source)) = &d.anchor.source else {
                        panic!("expected a cross-wave insert")
                    };
                    // Callback 5 is OnWaveMonster, not callback 4 (an HP lock released in-wave).
                    assert_eq!((d.anchor.wave, d.anchor.action), (2, 14));
                    assert_eq!(
                        source.site.modifier.as_deref(),
                        Some("_M_SilverWolf999_00_IsStackingSkill11Succession")
                    );
                    assert_eq!(source.site.callback, Some(InsertListener::Callback(5)));
                    assert_eq!(source.site.path, [0, 0, 0]);
                    let trace = session.trace();
                    assert_eq!(
                        trace.turns.last().unwrap().ability_name,
                        "Avatar_SilverWolf999_00_MazeSkill_Insert"
                    );
                    assert_eq!(trace.random.len(), 27);
                    assert_eq!(trace.random[26].selected, 2);
                    assert_eq!(trace.receipts[4].dmg_log_end, 46);
                }
                if n >= 5 {
                    let counter = |name| session.entity_dynamic(ACTOR, dotnet_hash(name)).unwrap();
                    let left = (8 - n) as f64;
                    assert_eq!(counter("Skill11_Shoot_LeftCount"), 31. * left);
                    assert_eq!(counter("Skill11_Item_LeftCount"), left);
                }
                session
                    .submit(&Step {
                        anchor: d.anchor,
                        command: command.clone(),
                    })
                    .unwrap();
                if n == 4 {
                    let snapshot = session.snapshot();
                    assert_eq!(
                        (snapshot.wave, snapshot.action, snapshot.random_cursor),
                        (1, 13, 26)
                    );
                    let enemies: Vec<_> = snapshot
                        .units
                        .iter()
                        .filter(|u| u.entity.is_enemy)
                        .collect();
                    assert_eq!(enemies.len(), 2);
                    assert!(enemies.iter().all(|u| u.death_state == DeathState::Dead
                        && u.entity.listen_die_dispatched
                        && !u.entity.deferred_listen_die));
                    let trace = session.trace();
                    let turn = trace.turns.last().unwrap();
                    let hits = &trace.damage[turn.dmg_log_start..turn.dmg_log_end];
                    assert_eq!(hits.len(), 7);
                    assert!(hits
                        .iter()
                        .all(|h| h.ability == "Avatar_SilverWolf999_00_Skill11_Phase02"
                            && h.target == LAST
                            && h.final_dmg > 0.));
                }
            }
            Boundary::Chance(p) => {
                assert_eq!(p.cursor, stops);
                stops += 1;
                if p.id.wave == 1 {
                    session.resolve_random(&p.id, None).unwrap();
                    continue;
                }
                assert_eq!(p.id.wave, 2);
                assert_eq!(p.id.actor, ACTOR);
                if p.id.kind == RandomKind::RandomConfig {
                    boxes.push((shots, p.cursor));
                    session.resolve_random(&p.id, None).unwrap();
                    continue;
                }
                let pool = if shots < 62 { &NEXT[..] } else { &NEXT[1..] };
                assert_eq!(
                    p.candidates
                        .iter()
                        .map(|c| c.value.as_str())
                        .collect::<Vec<_>>(),
                    pool
                );
                assert!(p
                    .candidates
                    .iter()
                    .all(|c| c.probability == 1. / pool.len() as f64));
                if p.cursor == 26 {
                    check_wave_retarget(&mut session, &p, &commands[5]);
                    assert_eq!(session.resolve_random(&p.id, None), Ok(None));
                    continue;
                }
                assert_eq!(p.id.kind, RandomKind::Bounce);
                if shots == 62 {
                    assert!(session.snapshot().units.iter().any(
                        |u| u.entity.name == NEXT[0] && u.death_state == DeathState::PhaseLimbo
                    ));
                }
                let before = session.trace().damage.len();
                session.resolve_random(&p.id, None).unwrap();
                // Exclude the items' own hits, which use the same ability as their next volley.
                let trace = session.trace();
                assert_eq!(trace.damage.len(), before + 1);
                let draw = &trace.random[p.cursor as usize];
                assert_eq!(
                    trace.damage[before].target,
                    draw.candidates[draw.selected].value
                );
                assert_eq!(trace.damage[before].ability, p.id.ability);
                shots += 1;
            }
            other => panic!("unexpected boundary: {other:?}"),
        }
    };
    assert_eq!((shots, stops), (93, 123));
    assert_eq!(boxes, [(31, 58), (62, 90), (93, 122)]);
    assert_eq!((next.wave, next.action), (2, 16));
    let (review, direct) = replay_axis(&config, &mut loader, session.prefix(), 71);
    assert_eq!(review.consumed, 9);
    assert_eq!(review.outcome, Outcome::Exhausted { next });
    let direct = direct.unwrap();
    let mut trace = session.trace();
    assert!(trace
        .random
        .iter()
        .all(|e| e.source == RandomSource::Natural));
    assert_eq!(trace.random.len() as u64, stops);
    println!(
        "wave succession: 7+{shots} shots, {boxes:?}, w2 a16, {stops} stops, {} hits",
        trace.damage.len()
    );
    assert_eq!(trace.controls.len(), 7);
    trace.controls = &[];
    assert!(serde_json::to_vec(&trace).unwrap() == serde_json::to_vec(&direct.trace()).unwrap());
    assert!(
        serde_json::to_value(session.snapshot()).unwrap()
            == serde_json::to_value(direct.snapshot()).unwrap()
    );
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
fn silverwolf_480_low_crit_pauses_on_destination_then_hit_then_box() {
    let (mut loader, mut config, steps) = fixture();
    // Replace Critical Chance with Effect Hit Rate in the same legal main/sub groups.
    assert_eq!(config.avatars[0].id, 1506);
    for piece in &mut config.avatars[0].relics {
        if piece.id == 61293 {
            piece.main_affix_id = 7;
        }
        for roll in &mut piece.subs {
            if roll.affix_id == 8 {
                roll.affix_id = 10;
            }
        }
    }
    let (review, direct) = replay_axis(&config, &mut loader, &steps, 71);
    let Outcome::Exhausted { next } = review.outcome else {
        panic!("{review:?}")
    };
    assert_eq!(review.consumed, steps.len());
    let direct = direct.unwrap();
    let expected = direct.trace();
    let mut search = Session::new(&config, &mut loader, 71).unwrap();
    let mut shots = 0;
    let mut boxes = Vec::new();
    loop {
        match search.advance() {
            Boundary::Decision(d) => {
                let Some(step) = steps.get(search.prefix().len()) else {
                    assert_eq!(d.anchor, next);
                    break;
                };
                assert_eq!(d.anchor, step.anchor);
                if search.prefix().len() == 4 {
                    search.pause_bounces(true).unwrap();
                    search.pause_crits(true).unwrap();
                    search.pause_random_configs(true).unwrap();
                }
                search.submit(step).unwrap();
            }
            Boundary::Chance(point) => {
                let event = &expected.random[point.cursor as usize];
                assert_eq!(point.id, event.id);
                assert_eq!(point.candidates, event.candidates);
                match point.id.kind {
                    RandomKind::Bounce => {
                        let before = search.trace().damage.len();
                        assert_eq!(point.id.actor, ACTOR);
                        if shots == 0 {
                            let mut fork = search.fork();
                            let target = &point.candidates[1].value;
                            assert_ne!(event.selected, 1);
                            fork.resolve_random(&point.id, Some(target)).unwrap();
                            let Boundary::Chance(crit) = fork.advance() else {
                                panic!("expected a live hit")
                            };
                            assert_eq!(crit.id.kind, RandomKind::Crit);
                            assert_eq!(crit.id.target.as_ref(), Some(target));
                            for choice in ["false", "true"] {
                                let mut hit = fork.fork();
                                hit.resolve_random(&crit.id, Some(choice)).unwrap();
                                let trace = hit.trace();
                                assert_eq!(trace.damage.len(), before + 1);
                                assert_eq!(trace.damage[before].target, *target);
                                assert_eq!(trace.damage[before].is_crit, choice == "true");
                                assert_eq!(trace.random.len(), point.cursor as usize + 2);
                            }
                            assert_eq!(fork.trace().damage.len(), before);
                            assert_eq!(fork.advance(), Boundary::Chance(crit));
                            assert_eq!(search.advance(), Boundary::Chance(point.clone()));
                        }
                        search.resolve_random(&point.id, None).unwrap();
                        let Boundary::Chance(crit) = search.advance() else {
                            panic!("expected pre-crit pause")
                        };
                        assert_eq!(crit.cursor, point.cursor + 1);
                        assert_eq!(crit.id.kind, RandomKind::Crit);
                        assert_eq!(
                            crit.id.target.as_ref(),
                            Some(&event.candidates[event.selected].value)
                        );
                        assert!(crit.id.path.starts_with(&point.id.path));
                        assert_eq!(search.trace().damage.len(), before);
                        if shots == 0 {
                            assert_eq!((point.cursor, crit.cursor), (35, 36));
                            assert!(
                                (crit.candidates[0].probability - 0.8809999497000001).abs() < 1e-12
                            );
                            println!("first={point:?} crit={crit:?}");
                        }
                        search.resolve_random(&crit.id, None).unwrap();
                        let trace = search.trace();
                        let hit = &trace.damage[before];
                        assert_eq!(hit.target, event.candidates[event.selected].value);
                        assert_eq!(
                            hit.is_crit,
                            expected.random[crit.cursor as usize].selected == 0
                        );
                        assert_eq!(hit, &expected.damage[before]);
                        shots += 1;
                    }
                    RandomKind::RandomConfig => {
                        boxes.push((shots, point.cursor, event.selected));
                        search.resolve_random(&point.id, None).unwrap();
                    }
                    RandomKind::Crit => {
                        search.resolve_random(&point.id, None).unwrap();
                    }
                    kind => panic!("unexpected draw {kind:?}"),
                }
            }
            other => panic!("unexpected boundary: {other:?}"),
        }
    }
    assert_eq!(shots, 100);
    assert_eq!(boxes, [(34, 103, 0), (68, 187, 1), (100, 255, 0)]);
    let trace = search.trace();
    assert_eq!(trace.random.len(), 277);
    assert_eq!(trace.random, expected.random);
    assert_eq!(trace.damage, expected.damage);
    assert_eq!(trace.receipts, expected.receipts);
    assert_eq!(
        serde_json::to_value(trace.turns).unwrap(),
        serde_json::to_value(expected.turns).unwrap()
    );
    assert_eq!(
        serde_json::to_value(search.snapshot()).unwrap(),
        serde_json::to_value(direct.snapshot()).unwrap()
    );
    println!(
        "low crit shots={shots} boxes={boxes:?} draws={} total_hits={}",
        trace.random.len(),
        trace.damage.len()
    );
}
