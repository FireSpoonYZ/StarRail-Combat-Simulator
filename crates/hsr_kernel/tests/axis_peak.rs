#[allow(dead_code)]
#[path = "fixtures/axis_sources.rs"]
mod axis_sources;

use hsr_data::{AbilityIndex, GameDataLoader};
use hsr_kernel::{
    axis::{
        session::{replay_axis, Boundary, Outcome, Step},
        BattleInput,
    },
    entity::{Entity, EntityId},
    priority_table::ActionKind,
    simulator::{
        strict::{Advance, Anchor, Command, Decision, Window},
        ActorSkillSet, TurnSimulator,
    },
    stage::modes::ModeScore,
    vm::random::{RandomKind, RandomSource},
};
use serde_json::json;

fn next(sim: &mut TurnSimulator, window: Window) -> Decision {
    let Advance::Decision(d) = sim.advance_strict(1).unwrap() else {
        panic!("expected {window:?}")
    };
    assert_eq!(d.anchor.window, window);
    d
}

#[test]
fn enemy_second_decision_reads_the_world_after_the_interrupt() {
    let mut sim = TurnSimulator::new();
    sim.world.set_free_run_rng_seed(Some(71));
    let mut hero = Entity::new(EntityId(1), "hero", 100.0, 1000.0, false);
    hero.max_energy = 100.0;
    hero.energy = hero.max_energy;
    let mut skills = ActorSkillSet::ally("", "", "interrupt");
    skills
        .skill_target_infos
        .insert("Skill03".into(), json!({"TargetType":"EnemySelect"}));
    sim.add_entity(hero, skills);
    sim.add_entity(
        Entity::new(EntityId(2), "enemy", 200.0, 1000.0, true),
        ActorSkillSet::default(),
    );
    let bundle = sim.world.bundle_mut();
    for key in ["first", "tail", "changed"] {
        bundle.load_ability_json(key, r#"{"OnStart":[]}"#).unwrap();
    }
    bundle
        .load_ability_json(
            "draw",
            r#"{"OnStart":[{
        "$type":"RPG.GameCore.RandomConfig", "OddsList":[1,1], "TaskList":[[],[]]
    }]}"#,
        )
        .unwrap();
    bundle.load_ability_json("interrupt", r#"{"OnStart":[{
        "$type":"RPG.GameCore.SetDynamicValue", "DynamicKey":"AIFlag", "ContextScope":"TargetEntity",
        "TargetType":{"Alias":"SkillTargetEntityList"}, "Value":3
    }]}"#).unwrap();
    sim.set_enemy_ai_json(
        "enemy",
        &json!({
            "has_one_more":true,
            "decisions":[
                {"ai_flag_condition":1,"next_ai_flag":2,"use_skills":["first","tail"],
                 "root_task":{"$type":"RPG.GameCore.SequenceConfig","TaskList":[
                     {"$type":"RPG.GameCore.DefineDynamicValue","DynamicKey":{"Value":"AIFlag"},"ResetValue":{"FixedValue":{"Value":2}}},
                     {"$type":"RPG.GameCore.UseSkill","SkillName":"first"},
                     {"$type":"RPG.GameCore.UseSkill","SkillName":"tail"}
                 ]}},
                {"ai_flag_condition":2,"use_skills":["draw"]},
                {"ai_flag_condition":3,"use_skills":["changed"]}
            ],
            "skills_by_key":{
                "first":{"entry_ability":"first","target_type":"Caster"},
                "tail":{"entry_ability":"tail","target_type":"Caster"},
                "draw":{"entry_ability":"draw","target_type":"Caster"},
                "changed":{"entry_ability":"changed","target_type":"Caster"}
            }
        })
        .to_string(),
    )
    .unwrap();
    for window in [
        Window::Opening,
        Window::BeforeAction,
        Window::BetweenEnemyActions,
    ] {
        let d = next(&mut sim, window);
        sim.submit_strict(&d.anchor, &Command::Wait).unwrap();
    }
    let between = next(&mut sim, Window::BetweenEnemyActions);
    assert_eq!(between.anchor.action, 2);
    assert_eq!(sim.turn_log[1].ability_name, "tail");
    assert_eq!(sim.enemy_ai_states["enemy"].turn_count, 1);
    assert_eq!(sim.world.random_cursor(), 0);
    let mut wait = sim.clone();
    wait.submit_strict(&between.anchor, &Command::Wait).unwrap();
    let after = next(&mut wait, Window::AfterAction);
    assert_eq!(after.anchor.action, 3);
    assert_eq!(wait.turn_log[2].ability_name, "draw");
    assert_eq!(wait.world.random_cursor(), 1);
    assert_eq!(wait.enemy_ai_states["enemy"].turn_count, 2);
    let ult = between
        .legal
        .iter()
        .find(|c| {
            matches!(
                c,
                Command::Cast {
                    kind: ActionKind::Ultimate,
                    ..
                }
            )
        })
        .unwrap();
    sim.submit_strict(&between.anchor, ult).unwrap();
    assert_eq!(sim.advance_strict(1), Ok(Advance::Truncated));
    assert_eq!(
        sim.turn_log
            .iter()
            .map(|t| t.ability_name.as_str())
            .collect::<Vec<_>>(),
        ["first", "tail", "interrupt", "changed"]
    );
    assert_eq!(sim.world.random_cursor(), 0);
    assert_eq!(sim.world.current_av, wait.world.current_av);
    assert_eq!(wait.world.random_cursor(), 1);
}

fn peak_fixture() -> (BattleInput, GameDataLoader) {
    let root = std::env::var_os("HSR_AXIS_DATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480")
        });
    let index = AbilityIndex::load_with_cache(&root, None).unwrap();
    let loader = GameDataLoader::with_ability_index(root, index.into());
    let input: BattleInput =
        serde_json::from_str(include_str!("../examples/axis480-peak-12-extreme-max.json")).unwrap();
    (input, loader)
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large Rust test stack"]
fn axis_peak_first_attack() {
    let (input, mut loader) = peak_fixture();
    let axis = axis_sources::peak_timeout();
    let prefix = &axis[..11];
    let between = Anchor {
        wave: 1,
        turn: 4,
        actor: "Monster_503501202".into(),
        spawn: 5,
        action: 11,
        window: Window::BetweenEnemyActions,
        occurrence: 11,
        source: axis[11].anchor.source.clone(),
    };
    let wait = Step {
        anchor: between.clone(),
        command: Command::Wait,
    };
    let interrupt = &axis[11];
    for seed in [71, 99, 2938583102] {
        let (summary, session) = replay_axis(&input, &mut loader, prefix, seed);
        assert_eq!(summary.consumed, prefix.len(), "{summary:?}");
        let Outcome::Exhausted { next } = summary.outcome else {
            panic!("{summary:?}")
        };
        assert_eq!(next, between);
        let session = session.unwrap();
        let menu = session.decision().unwrap();
        assert_eq!(menu.anchor, next);
        assert!(menu.legal.contains(&wait.command));
        assert!(menu.legal.contains(&interrupt.command));
        let snap = session.snapshot();
        let formation = snap
            .units
            .iter()
            .map(|u| u.entity)
            .filter(|e| e.is_enemy)
            .collect::<Vec<_>>();
        assert_eq!(
            formation.iter().map(|e| e.monster_id).collect::<Vec<_>>(),
            [503202201, 503501202, 503203201]
        );
        let king = formation[1];
        assert_eq!((king.monster_phase, king.max_phase), (1, 3));
        for hand in [formation[0], formation[2]] {
            assert_eq!(hand.group_leader_name.as_ref(), Some(&king.name));
            assert_eq!(hand.master_name.as_ref(), Some(&king.name));
        }
        assert!(snap
            .modifiers
            .iter()
            .any(|m| m.owner == king.name && m.name == "MMonster_W5_Gluttony_00_Part1_FirstGame"));
        let trace = session.trace();
        assert_eq!(trace.prefix, prefix);
        assert!(trace
            .random
            .iter()
            .all(|e| e.source == RandomSource::Natural));
        let attack = trace.turns.last().unwrap();
        assert_eq!(
            attack.ability_name,
            "Monster_W5_Gluttony_00_Skill01_Phase01"
        );
        let hits = &trace.damage[attack.dmg_log_start..attack.dmg_log_end];
        assert_eq!(hits.len(), 4);
        for id in ["UID_1506", "UID_1501", "UID_1511", "UID_1503"] {
            assert!(hits.iter().any(|d| d.actor == king.name
                && d.target == id
                && d.ability == "Monster_W5_Gluttony_00_Skill01_Phase02"
                && d.final_dmg > 0.0));
        }
        // MazeBuff 3033072: 20 layers on each TeamDark spawn, reduced after attacks.
        for part in formation {
            assert!(snap.modifiers.iter().any(|m| m.owner == part.name
                && m.name == "Modifier_ChallengePeakBattle_EnhancedAbility_0021_02"
                && m.max_layer == 20
                && (1..20).contains(&m.layer)));
        }
        println!(
            "seed={seed} consumed={} next={next:?} av={} cursor={} hits={}",
            summary.consumed,
            snap.av,
            snap.random_cursor,
            hits.len()
        );
        for step in [&wait, interrupt] {
            let mut branch = session.fork();
            let receipt = branch.submit(step).unwrap();
            assert_eq!(receipt.command, step.command);
            let Boundary::Decision(d) = branch.advance() else {
                panic!("expected a decision after {step:?}")
            };
            let after = branch.trace();
            let turns = &after.turns[trace.turns.len()..];
            let draws = &after.random[trace.random.len()..];
            let interrupted = step == interrupt;
            let grab = &turns[usize::from(interrupted)];
            assert_eq!(grab.actor_name, king.name);
            assert_eq!(grab.av, snap.av);
            assert_eq!(grab.ability_name, "Monster_W5_Gluttony_00_Skill03_Phase01");
            let [selection] = after.target_selections.as_slice() else {
                panic!("expected one selection")
            };
            assert_eq!(selection.id.ability, grab.ability_name);
            assert_eq!(selection.candidates[selection.selected].entity, "UID_1506");
            assert!(selection.candidates.iter().all(|c| c.probability.is_none()));
            let hide = &draws[if interrupted { 5 } else { 0 }];
            assert_eq!(hide.cursor, selection.cursor);
            assert_eq!(hide.id.kind, RandomKind::RandomConfig);
            assert_eq!(hide.id.ability, "Monster_W5_Gluttony_00_Skill03_Phase02");
            assert_eq!(hide.id.path, [0, 0, 11]);
            assert_eq!(hide.candidates.len(), 2);
            assert!(hide.candidates.iter().all(|c| c.probability == 0.5));
            assert!(draws.iter().all(|e| e.source == RandomSource::Natural));
            let cups = ["Monster_503202301_1", "Monster_503203301_1"];
            let captured = branch.snapshot();
            assert!(captured
                .modifiers
                .iter()
                .any(|m| m.owner == cups[hide.selected]
                    && m.name == "MMonster_W5_Gluttony_00_Part1_Game_Cup"));
            let captive = |s: &hsr_kernel::axis::session::Snapshot<'_>| {
                s.units
                    .iter()
                    .any(|u| u.entity.name == "UID_1506" && u.entity.is_unselectable)
            };
            assert!(captive(&captured));
            println!(
                "seed={seed} interrupted={interrupted} next={:?} cursor={} hide={}",
                d.anchor, captured.random_cursor, hide.selected
            );
            if !interrupted {
                assert_eq!((turns.len(), draws.len()), (1, 1));
                assert_eq!(
                    (d.anchor.action, d.anchor.window),
                    (12, Window::AfterAction)
                );
                assert_eq!(captured.random_cursor, 37);
                continue;
            }
            assert_eq!(turns[0].ability_name, "Avatar_Nihilux_10_Skill03_Phase01");
            assert_eq!(turns[0].av, snap.av);
            let ultimate = &after.damage[turns[0].dmg_log_start..turns[0].dmg_log_end];
            assert_eq!(
                ultimate
                    .iter()
                    .filter(|h| h.ability != "WeaknessBreak")
                    .count(),
                8
            );
            let breaks: Vec<_> = ultimate
                .iter()
                .filter(|h| h.ability == "WeaknessBreak")
                .collect();
            assert_eq!(breaks.len(), 2, "{ultimate:?}");
            for hand in ["Monster_503202201_1", "Monster_503203201_1"] {
                assert!(breaks
                    .iter()
                    .any(|h| h.actor == "UID_1511" && h.target == hand && h.final_dmg > 0.0));
            }
            assert_eq!(
                turns[0].damage_dealt,
                ultimate.iter().map(|h| h.final_dmg).sum::<f64>()
            );
            assert!(draws[..5]
                .iter()
                .all(|e| e.id.actor == "UID_1511" && e.id.kind == RandomKind::Bounce));
            assert_eq!(captured.random_cursor, 62);
            assert_eq!(
                d.anchor,
                Anchor {
                    wave: 1,
                    turn: 5,
                    actor: "BattleEvent_20053".into(),
                    spawn: 11,
                    action: 17,
                    window: Window::Insert,
                    occurrence: 12,
                    source: axis[12].anchor.source.clone(),
                }
            );
            let pick = |target: &str| Command::Cast {
                actor: "BattleEvent_20053".into(),
                kind: ActionKind::Ultimate,
                skill_key: "Skill03".into(),
                targets: vec![target.into()],
            };
            assert_eq!(d.legal, cups.map(pick));
            assert!(branch
                .submit(&Step {
                    anchor: d.anchor.clone(),
                    command: pick(&king.name)
                })
                .is_err());
            assert_eq!(branch.decision(), Some(&d));
            // Fixed left cup across seeds, even when it is a decoy.
            assert_eq!(axis[12].command, pick(cups[0]));
            let r = branch.submit(&axis[12]).unwrap();
            assert_eq!(
                r.ability.as_deref(),
                Some("BattleEvent_Monster_W5_Gluttony_00_Part1_Phase01")
            );
            assert_eq!(r.bp_after, r.bp_before);
            let Boundary::Decision(d) = branch.advance() else {
                panic!("expected the next insert")
            };
            assert_eq!(d.anchor.actor, "UID_1501");
            assert_eq!(d.anchor.window, Window::Insert);
            let rescued = seed == 2938583102;
            assert_eq!(d.anchor.action, if rescued { 19 } else { 18 });
            assert_eq!(branch.snapshot().random_cursor, 62);
            assert_eq!(captive(&branch.snapshot()), !rescued);
            if rescued {
                assert_eq!(
                    branch.trace().turns.last().unwrap().ability_name,
                    "Monster_W5_Gluttony_00_Skill03_Insert"
                );
            }
        }
        assert_eq!(session.decision(), Some(menu));
        assert_eq!(session.trace().random, trace.random);
    }
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large Rust test stack"]
fn axis_peak_timeout_and_first_wrong_anchor() {
    let (input, mut loader) = peak_fixture();
    let axis = axis_sources::peak_timeout();
    assert_eq!(axis.len(), 157);
    for seed in [71, 99] {
        let (summary, session) = replay_axis(&input, &mut loader, &axis, seed);
        println!("{}", serde_json::to_string(&summary).unwrap());
        let session = session.unwrap();
        let trace = session.trace();
        assert_eq!(trace.prefix, &axis[..summary.consumed]);
        assert!(trace
            .random
            .iter()
            .all(|e| e.source == RandomSource::Natural));
        // The second capture uses the four-cup variant. The same choice at step 45
        // only triggers a rescue insert on one seed; never retime the next input.
        let hide = trace
            .random
            .iter()
            .find(|e| e.id.ability == "Monster_W5_Gluttony_00_Skill03_Phase03")
            .unwrap();
        assert_eq!(hide.id.path, [0, 0, 14]);
        assert_eq!(hide.candidates.len(), 4);
        assert!(hide.candidates.iter().all(|c| c.probability == 0.25));
        if seed == 99 {
            let Outcome::WrongAnchor { expected, actual } = summary.outcome else {
                panic!("{summary:?}")
            };
            assert_eq!(summary.consumed, 45);
            assert_eq!(expected, axis[45].anchor);
            assert_eq!(expected.action, 42);
            assert_eq!(
                actual,
                Anchor {
                    action: 41,
                    ..expected
                }
            );
            continue;
        }
        let Outcome::Defeat(ModeScore::Peak(score)) = summary.outcome else {
            panic!("{summary:?}")
        };
        assert_eq!(summary.consumed, axis.len());
        assert_eq!(
            score.reason,
            "SetLevelChallengeTurnLimit(Lose)/LevelChallengeTurnAcc"
        );
        assert_eq!(score.cycles, 3);
        assert!(score.avatar_deaths.is_empty());
        assert_eq!(score.hard_target, Some(false));
        assert_eq!(score.targets[0].id, 3007);
        // The last tick settles the timeout before a third OnListenTurnEnd.
        assert_eq!(score.targets[0].actual, None);
        let snap = session.snapshot();
        assert_eq!(snap.countdown_ticks, Some(3));
        assert_eq!(snap.challenge_turns_elapsed, 3);
        assert_eq!((snap.turn, snap.action), (47, 110));
        assert_eq!(snap.actor, Some("BattleEvent_30504"));
        assert_eq!(
            trace.turns.last().unwrap().ability_name,
            "Monster_W5_Gluttony_00_Skill04_Phase01"
        );
        assert_eq!(trace.target_selections.len(), 5);
    }
}

#[test]
#[ignore = "mechanism boundary injection, not a fixed-axis run"]
fn axis_peak_injected_phase_boundaries() {
    const KING: &str = "Monster_503501202";
    const LEFT: &str = "Monster_503202201_1";
    const RIGHT: &str = "Monster_503203201_1";
    const ARMOR: &str = "Modifier_ChallengePeakBattle_EnhancedAbility_0021_02";
    let (input, mut loader) = peak_fixture();
    let mut sim = input.build(&mut loader, 71).unwrap();
    sim.world.require_natural_rng().unwrap();
    for step in axis_sources::peak_verdict().into_iter().take(8) {
        let Advance::Decision(d) = sim.advance_strict(input.max_turns).unwrap() else {
            panic!("expected menu")
        };
        assert_eq!(step.anchor, d.anchor);
        sim.submit_strict(&d.anchor, &step.command).unwrap();
    }
    let hp = |s: &TurnSimulator| s.world.get_entity(KING).unwrap().current_hp;
    let armor = |s: &TurnSimulator, name: &str| {
        let m = &s.world.modifier_engine;
        let [uid] = m.owner_modifier_uids_slice(name, Some(ARMOR)) else {
            panic!("missing or duplicate armor on {name}")
        };
        m.get_modifier(*uid).unwrap().layer
    };
    // From here on only: feed the shared-HP boundary, never a replay or a verdict.
    let hit = |s: &mut TurnSimulator, hand, loss, ty| {
        s.world
            .propagate_hp_shared_group_with_floor(hand, loss, "UID_1506", ty, false)
            .unwrap()
    };
    let initial = hp(&sim);
    for hand in [LEFT, RIGHT] {
        assert_eq!(hit(&mut sim, hand, 1234.5, "ElationDamage"), 1234.5);
    }
    assert_eq!(initial - hp(&sim), 2469.0);
    let loss = hp(&sim);
    hit(&mut sim, LEFT, loss, "ElationDamage");
    assert_eq!(sim.drain_scheduler().unwrap(), 1);
    assert_eq!(sim.world.get_entity(KING).unwrap().monster_phase, 2);
    assert_eq!(
        sim.world.get_entity(KING).unwrap().min_locked_hp_floor(),
        1.0
    );
    for id in [KING, LEFT, RIGHT] {
        assert_eq!(armor(&sim, id), 20);
    }
    assert!(sim.world.get_entity("BattleEvent_20043").is_some());

    let loss = hp(&sim);
    hit(&mut sim, RIGHT, loss, "ElationDamage");
    assert_eq!(hp(&sim), 1.0);
    assert_eq!(sim.drain_scheduler().unwrap(), 1);
    assert!(sim
        .turn_log
        .last()
        .unwrap()
        .ability_name
        .ends_with("_Invasion02"));
    // Gluttony adds LoseHP on top of the original hit. Plugin 3033096
    // (Normal + Avatar) and ElationDamage both take the 3x conversion branch.
    for (ty, ratio) in [("Normal", 3.0), ("ElationDamage", 3.0), ("Skill", 1.0)] {
        let before = hp(&sim);
        // MCommon_Gluttony_Unique checks ParamEntity and attack type before death.
        for target in [KING, LEFT] {
            let mut branch = sim.clone();
            let mut ctx = hsr_kernel::vm::target_alias::ExecutionContext::new("UID_1506", "mortal");
            ctx.ability_target_ids = vec![target.into()];
            let lethal = json!({
                "$type":"RPG.GameCore.DamageByAttackProperty",
                "TargetType":{"Alias":"AbilityTargetEntity"},
                "AttackProperty":{"AttackType":ty, "DamageValue":before,
                    "IsTrueDamage":true, "FinalFormulaType":"ByBaseDamage"}
            });
            branch.world.execute_task(&lethal, &mut ctx).unwrap();
            let engine = &branch.world.modifier_engine;
            let [uid] = engine.owner_modifier_uids_slice(KING, Some("MCommon_Gluttony_Unique"))
            else {
                panic!("expected one Gluttony modifier")
            };
            let values = &engine.get_modifier(*uid).unwrap().dynamic_values;
            let converted = values[&hsr_kernel::expr::dotnet_hash("MDF_DirtyConvertPre")];
            assert!(
                (converted - before * ratio / (1.0 + ratio)).abs() < 1e-6,
                "{target} {ty}: {converted}"
            );
            assert!(
                branch
                    .world
                    .get_entity(KING)
                    .unwrap()
                    .vm_phase_change_pending
            );
            assert_eq!(
                branch.world.damage_log.len(),
                sim.world.damage_log.len() + 1
            );
        }
        hit(&mut sim, LEFT, 1234.5, ty);
        assert!(
            (before - hp(&sim) - 1234.5 * (1.0 + ratio)).abs() < 1e-6,
            "{ty}"
        );
    }
    let loss = hp(&sim);
    hit(&mut sim, RIGHT, loss, "ElationDamage");
    assert!(sim.world.get_entity(KING).unwrap().vm_phase_change_pending);
    assert!(!sim.world.include_phase_limbo);
    assert_eq!(sim.drain_scheduler().unwrap(), 1);
    assert!(sim
        .turn_log
        .last()
        .unwrap()
        .ability_name
        .ends_with("_WaveTransition"));
    assert_eq!(sim.world.get_entity(KING).unwrap().monster_phase, 3);
    assert_eq!(armor(&sim, KING), 20);
    assert!(!sim.world.include_phase_limbo);
    assert!(sim.world.hp_shared_groups.is_empty());
    for hand in [LEFT, RIGHT] {
        assert_eq!(sim.world.get_entity(hand).unwrap().current_hp, 0.0);
    }
    assert!(sim.world.get_entity("BattleEvent_60051").is_some());
    assert!(sim.world.first_task_error().is_none());
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large Rust test stack"]
fn axis_peak_natural_guns_invasion_and_transition() {
    const KING: &str = "Monster_503501202";
    const GUN: &str = "BattleEvent_20042";
    let (input, mut loader) = peak_fixture();
    let axis = &axis_sources::peak_verdict()[..327];
    let (summary, session) = replay_axis(&input, &mut loader, &axis[..261], 71);
    assert!(
        matches!(summary.outcome, Outcome::Exhausted { ref next } if next == &axis[261].anchor),
        "{summary:?}"
    );
    let mut session = session.unwrap();
    let hp = |s: &hsr_kernel::axis::session::Session<'_>, name: &str| {
        s.snapshot()
            .units
            .iter()
            .find(|u| u.entity.name == name)
            .unwrap()
            .entity
            .current_hp
    };
    let near = |x: f64, y: f64| assert!((x - y).abs() < 1e-6, "{x} != {y}");
    let before = session.snapshot();
    let king = before.units.iter().find(|u| u.entity.name == KING).unwrap();
    assert_eq!(king.entity.monster_phase, 2);
    assert_eq!(king.entity.min_locked_hp_floor(), 1.0);
    let max = king.max_hp;
    let start = king.entity.current_hp;
    let captive = hp(&session, "UID_1511");
    let give_up = Command::Cast {
        actor: GUN.into(),
        kind: ActionKind::Skill,
        skill_key: "Skill02".into(),
        targets: vec![],
    };
    let first = session.decision().unwrap().clone();
    assert_eq!(first.legal, [axis[261].command.clone()]);
    assert!(session
        .submit(&Step {
            anchor: first.anchor.clone(),
            command: give_up.clone()
        })
        .is_err());
    assert_eq!(session.decision(), Some(&first));
    assert_eq!(session.snapshot().random_cursor, 2837);
    // The first two shots are certain here, not two draws with an imposed result.
    for (i, step) in axis.iter().enumerate().skip(261) {
        session.submit(step).unwrap();
        let Boundary::Decision(d) = session.advance() else {
            panic!("expected a decision after step {}", i + 1)
        };
        match i + 1 {
            262 => {
                assert_eq!(d.legal, [step.command.clone(), give_up.clone()]);
                let mut branch = session.fork();
                let receipt = branch
                    .submit(&Step {
                        anchor: d.anchor,
                        command: give_up.clone(),
                    })
                    .unwrap();
                assert_eq!(
                    receipt.ability.as_deref(),
                    Some("BattleEvent_Monster_W5_Gluttony_00_Part2_SelectGiveUp")
                );
                assert!(
                    matches!(branch.advance(), Boundary::Decision(next) if next.anchor.actor == "UID_1501")
                );
                assert_eq!(branch.snapshot().random_cursor, 2837);
                near(hp(&branch, KING), start - max * 0.025);
                assert_eq!(hp(&branch, "UID_1511"), captive);
            }
            263 => assert_eq!(session.snapshot().random_cursor, 2837),
            264 => assert_eq!(session.snapshot().random_cursor, 2838),
            265 => {
                assert_eq!(session.snapshot().random_cursor, 2839);
                near(hp(&session, KING), start - max * (0.025 + 0.05 + 0.1));
                assert!(hp(&session, "UID_1511") < captive);
            }
            311 => {
                let snap = session.snapshot();
                let boss = snap
                    .units
                    .iter()
                    .find(|u| u.entity.name == KING)
                    .unwrap()
                    .entity;
                assert_eq!((snap.action, boss.monster_phase), (322, 2));
                assert_eq!(boss.min_locked_hp_floor(), 0.0);
                assert!(boss.current_hp > max * 0.7);
            }
            325 | 326 => {
                let snap = session.snapshot();
                let boss = snap
                    .units
                    .iter()
                    .find(|u| u.entity.name == KING)
                    .unwrap()
                    .entity;
                assert_eq!((d.anchor.window, boss.monster_phase), (Window::Confirm, 2));
                assert_eq!(boss.current_hp, 0.0);
                assert!(boss.vm_limbo_pending && !boss.vm_phase_change_pending);
            }
            _ => {}
        }
    }
    let snap = session.snapshot();
    let boss = snap.units.iter().find(|u| u.entity.name == KING).unwrap();
    assert_eq!(
        (snap.turn, snap.action, snap.random_cursor),
        (41, 332, 3578)
    );
    assert_eq!(boss.entity.monster_phase, 3);
    near(boss.entity.current_hp, 0.9 * boss.max_hp);
    assert!(snap.modifiers.iter().any(|m| m.owner == KING
        && m.name == "Modifier_ChallengePeakBattle_EnhancedAbility_0021_02"
        && m.layer == 20));
    for hand in ["Monster_503202201_1", "Monster_503203201_1"] {
        assert_eq!(hp(&session, hand), 0.0);
    }
    for assist in ["BattleEvent_60051", "BattleEvent_60052"] {
        assert!(snap
            .units
            .iter()
            .any(|u| u.entity.name == assist && u.entity.is_battle_event));
    }
    let trace = session.trace();
    let turn = |action| trace.turns.iter().find(|t| t.action_seq == action).unwrap();
    for (action, name) in [
        (224, "ChangePhase01"),
        (322, "Invasion02"),
        (324, "Skill08_Phase01"),
        (330, "WaveTransition"),
    ] {
        assert_eq!(
            turn(action).ability_name,
            format!("Monster_W5_Gluttony_00_{name}")
        );
    }
    assert_eq!(
        turn(331).ability_name,
        "Monster_W5_Gluttony_01_Skill01_Phase01"
    );
    let enemy = turn(263);
    let [hit, recoil] = &trace.damage[enemy.dmg_log_start..enemy.dmg_log_end] else {
        panic!("expected hit and self damage")
    };
    assert_eq!(hit.target, "UID_1501");
    assert_eq!((&*recoil.actor, &*recoil.target), (KING, KING));
    near(recoil.final_dmg, max * 0.02);
    for (action, ratio) in [(266, 0.025), (267, 0.05), (268, 0.1)] {
        let shot = turn(action);
        let [hit] = &trace.damage[shot.dmg_log_start..shot.dmg_log_end] else {
            panic!("expected one shot")
        };
        assert_eq!((&*hit.actor, &*hit.target), (GUN, KING));
        near(hit.final_dmg, max * ratio);
        assert_eq!(shot.damage_dealt, hit.final_dmg);
        assert!(!hit.is_crit);
    }
    // The burst uses LoseHPByRatio, not a second damage hit.
    assert_eq!(turn(269).dmg_log_start, turn(269).dmg_log_end);
    for (cursor, probability, selected) in [(2835, 0.33, 1), (2837, 0.26, 0), (2838, 0.59, 1)] {
        let draw = &trace.random[cursor];
        assert_eq!(draw.id.kind, RandomKind::RandomConfig);
        near(draw.candidates[1].probability, probability);
        assert_eq!(draw.selected, selected);
    }
    assert!(trace
        .random
        .iter()
        .all(|e| e.source == RandomSource::Natural));
    for seed in [71, 99] {
        let (summary, replay) = replay_axis(&input, &mut loader, axis, seed);
        println!("{}", serde_json::to_string(&summary).unwrap());
        let replay = replay.unwrap();
        assert_eq!(replay.prefix(), &axis[..summary.consumed]);
        if seed == 71 {
            assert_eq!(summary.consumed, axis.len());
            assert!(
                matches!(summary.outcome, Outcome::Exhausted { next } if next == session.decision().unwrap().anchor)
            );
            assert_eq!(replay.trace().random, trace.random);
            assert_eq!(replay.trace().damage, trace.damage);
        } else {
            let Outcome::WrongAnchor { expected, actual } = summary.outcome else {
                panic!("{summary:?}")
            };
            assert_eq!(summary.consumed, 28);
            assert_eq!(expected, axis[28].anchor);
            assert_eq!(expected.action, 32);
            assert_eq!(
                actual,
                Anchor {
                    action: 33,
                    ..expected
                }
            );
        }
    }
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large Rust test stack"]
fn axis_peak_natural_verdict() {
    const KING: &str = "Monster_503501202";
    let (input, mut loader) = peak_fixture();
    let axis = axis_sources::peak_verdict();
    assert_eq!(axis.len(), 431);
    for seed in [71, 99] {
        let (summary, session) = replay_axis(&input, &mut loader, &axis, seed);
        println!("{}", serde_json::to_string(&summary).unwrap());
        let session = session.unwrap();
        let trace = session.trace();
        assert_eq!(trace.prefix, &axis[..summary.consumed]);
        assert_eq!(trace.receipts.len(), summary.consumed);
        assert!(trace.controls.is_empty());
        assert!(trace
            .random
            .iter()
            .all(|e| e.source == RandomSource::Natural));
        if seed == 99 {
            let Outcome::WrongAnchor { expected, actual } = summary.outcome else {
                panic!("{summary:?}")
            };
            assert_eq!(summary.consumed, 28);
            assert_eq!(expected, axis[28].anchor);
            assert_eq!(
                actual,
                Anchor {
                    action: 33,
                    ..expected
                }
            );
            continue;
        }
        let Outcome::Victory(ModeScore::Peak(score)) = summary.outcome else {
            panic!("{summary:?}")
        };
        assert_eq!(summary.consumed, axis.len());
        assert_eq!(
            score.reason,
            "WaitInfiniteWaveRefresh/WaitForTurnEnd/OnListenCharacterDie"
        );
        assert_eq!(
            (score.stage_id, score.selected_buff_id),
            (30512022, Some(3033096))
        );
        assert_eq!(score.cycles, 2);
        assert!(score.avatar_deaths.is_empty());
        let [target] = &score.targets[..] else {
            panic!("expected one extreme objective")
        };
        assert_eq!(
            (target.id, target.threshold, target.actual, target.met),
            (3007, Some(2), Some(2), Some(true))
        );
        assert_eq!(
            (score.stars, score.hard_target, score.credited_knight_stars),
            (None, Some(true), Some(9))
        );
        assert_eq!(summary.active_knight_stars, None);
        assert!(summary.history_gap.is_some());
        let snap = session.snapshot();
        assert_eq!(
            (snap.turn, snap.action, snap.random_cursor),
            (53, 432, 3709)
        );
        assert_eq!(
            (
                snap.countdown_ticks,
                snap.challenge_turns_elapsed,
                snap.challenge_turn_limit
            ),
            (Some(2), 2, Some(3))
        );
        assert_eq!(snap.pending_waves, 0);
        assert!(snap.decision.is_none());
        let boss = snap.units.iter().find(|u| u.entity.name == KING).unwrap();
        assert_eq!(boss.entity.monster_phase, 3);
        assert_eq!(boss.death_state, hsr_kernel::entity::DeathState::Dead);
        assert!(boss.entity.listen_die_dispatched && !boss.entity.deferred_listen_die);
        let turn = |action| trace.turns.iter().find(|t| t.action_seq == action).unwrap();
        let [auto] = trace.auto_ultras else {
            panic!("expected one automatic assist")
        };
        assert_eq!((auto.wave, auto.turn_id, auto.after_action), (1, 46, 378));
        assert_eq!(auto.actor, "BattleEvent_60051");
        assert_eq!(auto.skill_key, "Skill03");
        assert_eq!(auto.ability, "Monster_W5_Gluttony_01_BE_Phase01");
        assert_eq!(auto.targets, [KING]);
        assert_eq!((auto.energy_before, auto.energy_after), (100.0, Some(0.0)));
        assert_eq!(turn(378).dmg_log_end, auto.dmg_log_start);
        assert_eq!(turn(379).dmg_log_start, auto.dmg_log_end);
        let assist = &trace.damage[auto.dmg_log_start..auto.dmg_log_end];
        assert_eq!(assist.len(), 8);
        assert!(assist.iter().all(|hit| hit.actor == auto.actor
            && hit.target == KING
            && (hit.final_dmg - boss.max_hp * 0.005).abs() < 1e-6));
        let attack = turn(400);
        assert_eq!(
            attack.ability_name,
            "Monster_W5_Gluttony_01_Skill012_Phase01"
        );
        let hits = &trace.damage[attack.dmg_log_start..attack.dmg_log_end];
        assert_eq!(hits.len(), 20);
        assert!(hits
            .iter()
            .all(|h| (h.base - boss.entity.base_atk * 4.5 * 0.2).abs() < 1e-6));
        assert_eq!(
            turn(407).ability_name,
            "Monster_W5_Gluttony_01_Skill022_Insert_Phase01"
        );
        assert_eq!(
            turn(430).ability_name,
            "Monster_W5_Gluttony_01_Skill03_Insert_Phase01"
        );
        let receipt = trace.receipts.last().unwrap();
        assert_eq!(
            (receipt.action, &receipt.command, receipt.completed),
            (431, &Command::Confirm, true)
        );
        assert!(
            matches!(&receipt.confirmation, Some(Command::Cast {actor, skill_key, targets, ..}) if actor == "UID_1506" && skill_key == "Skill12" && targets == &[KING])
        );
        assert_eq!(
            turn(432).ability_name,
            "Avatar_SilverWolf999_00_UltraEnd_Insert"
        );
        println!("terminal turn={} action={} av={} cursor={} boss={:?} auto={auto:?} receipt={receipt:?}", snap.turn,snap.action,snap.av,snap.random_cursor,boss.death_state);
    }
}

const PEARL: &str = "UID_1503";
const RESCUE: &str = "Avatar_Pearl_00_Rank01_Insert";
const LISTENER: &str = "MAvatar_Pearl_00_Rank01_ReviveListen";
const KING: &str = "Monster_503501202";
const HAND: &str = "Monster_503202201_1";

fn rescues_left(sim: &TurnSimulator) -> Option<f64> {
    sim.world.entity_dynamics.get_str(
        PEARL,
        hsr_kernel::expr::dotnet_hash("Pearl_Rank01_ReviveCount"),
    )
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large Rust test stack"]
fn pearl_rank01_waits_for_the_insert_before_confirming_a_peak_death() {
    use hsr_kernel::entity::DeathState;
    let (mut input, mut loader) = peak_fixture();
    let team = input.avatars.clone();
    input.pre_battle = None;
    for (slots, victim, turn, action, cursor, av) in [
        (&[3_usize][..], PEARL, 9, 19, 9, 208.33333333333331),
        (&[2, 3][..], "UID_1511", 6, 10, 5, 125.0),
    ] {
        input.avatars = slots.iter().map(|&i| team[i].clone()).collect();
        let mut sim = input.build(&mut loader, 71).unwrap();
        sim.world.diag.trace_enabled = true;
        let mut steps = Vec::new();
        let targets = if victim == PEARL {
            [HAND; 4]
        } else {
            [HAND, HAND, "Monster_503202301_1", KING]
        };
        for (i, target) in targets.iter().enumerate() {
            let Advance::Decision(d) = sim.advance_strict(input.max_turns).unwrap() else {
                panic!("missing step {i}")
            };
            assert_eq!(rescues_left(&sim), Some(2.0));
            let kind = if i == 2 && victim != PEARL {
                ActionKind::Ultimate
            } else {
                ActionKind::Basic
            };
            let command = d.legal.into_iter().find(|c| {
                matches!(c, Command::Cast { kind: k, targets, .. } if *k == kind && targets == &[*target])
            }).unwrap();
            sim.submit_strict(&d.anchor, &command).unwrap();
            steps.push(Step {
                anchor: d.anchor,
                command,
            });
        }
        assert_eq!(
            sim.advance_strict_until(input.max_turns, |s| s
                .world
                .count_pending_actions(PEARL, RESCUE)
                == 1)
                .unwrap(),
            None
        );
        assert_eq!(
            (
                sim.world.current_turn_id,
                sim.action_seq,
                sim.world.random_cursor()
            ),
            (turn, action, cursor)
        );
        assert!((sim.world.current_av - av).abs() < 1e-8);
        let e = sim.world.get_entity(victim).unwrap();
        assert_eq!(
            (e.death_state(), e.current_hp),
            (DeathState::RevivableLimbo, 0.0)
        );
        assert!(e.deferred_listen_die && !e.listen_die_dispatched && !e.in_deathrattle_limbo);
        assert_eq!(e.deferred_listen_die_killer, KING);
        let distance = e.distance_remaining;
        let energy = e.energy;
        let last = sim.turn_log.last().unwrap();
        assert_eq!(last.actor_name, KING);
        assert!(last
            .ability_name
            .starts_with("Monster_W5_Gluttony_00_Skill04_"));
        assert_eq!(last.targets, [victim]);
        assert_eq!(rescues_left(&sim), Some(2.0));
        assert!(sim.world.challenge_avatar_deaths.is_empty());
        assert!(sim
            .world
            .modifier_engine
            .has_modifier(victim, LISTENER, Some(PEARL)));
        let expected = 0.5
            * sim.world.read_property(victim, "MaxHP")
            * (1.0 + sim.world.read_property(victim, "HealRatioBase"));
        let mut cancelled = sim.clone();
        assert_eq!(
            cancelled.world.abort_pending_actions(None, RESCUE).unwrap(),
            1
        );
        assert_eq!(
            cancelled.world.abort_pending_actions(None, RESCUE).unwrap(),
            0
        );
        assert_eq!(cancelled.world.challenge_avatar_deaths, [victim]);
        assert_eq!(
            cancelled.world.get_entity(victim).unwrap().death_state(),
            DeathState::Dead
        );
        assert_eq!(rescues_left(&cancelled), Some(2.0));
        assert_eq!(sim.world.count_pending_actions(PEARL, RESCUE), 1);
        assert_eq!(
            sim.advance_strict_until(input.max_turns, |s| s.action_seq == action + 1)
                .unwrap(),
            None
        );
        let rescued = sim.world.get_entity(victim).unwrap();
        assert_eq!(rescued.death_state(), DeathState::Alive);
        assert!(
            !rescued.deferred_listen_die
                && !rescued.listen_die_dispatched
                && rescued.deferred_listen_die_killer.is_empty()
        );
        assert_eq!(
            (
                sim.world.current_av,
                sim.world.random_cursor(),
                rescued.distance_remaining,
                rescued.energy
            ),
            (av, cursor, distance, energy)
        );
        assert_eq!(rescues_left(&sim), Some(1.0));
        assert!(sim.world.challenge_avatar_deaths.is_empty());
        let last = sim.turn_log.last().unwrap();
        assert_eq!(
            (last.actor_name.as_str(), last.ability_name.as_str()),
            (PEARL, RESCUE)
        );
        let heal = sim
            .world
            .diag
            .delay_diag
            .iter()
            .filter(|row| row.4 == "heal" && row.5 == RESCUE)
            .collect::<Vec<_>>();
        assert_eq!(heal.len(), 1);
        assert_eq!(heal[0].1, format!("{victim}->{victim}"));
        println!("victim={victim} t{turn} a{action} c{cursor} av={av} heal={heal:?}");
        assert!((rescued.current_hp - expected).abs() < 1e-8);
        assert_eq!(heal[0].3, rescued.current_hp);
        let Advance::Decision(next) = sim.advance_strict(input.max_turns).unwrap() else {
            panic!("survivor must play on")
        };
        let (summary, replay) = replay_axis(&input, &mut loader, &steps, 71);
        assert!(
            matches!(summary.outcome, Outcome::Exhausted { next: ref anchor } if *anchor == next.anchor)
        );
        let replay = replay.unwrap();
        assert!(replay.snapshot().avatar_deaths.is_empty());
        assert_eq!(replay.trace().random, sim.world.random_events());
        assert_eq!(
            serde_json::to_value(replay.trace().turns).unwrap(),
            serde_json::to_value(&sim.turn_log).unwrap()
        );
    }
    input.avatars = vec![team[1].clone()];
    let mut solo = input.build(&mut loader, 71).unwrap();
    let d = next(&mut solo, Window::Primary);
    let command = d
        .legal
        .into_iter()
        .find(
            |c| matches!(c, Command::Cast {kind: ActionKind::Basic, targets, ..} if targets == &[HAND]),
        )
        .unwrap();
    let (summary, replay) = replay_axis(
        &input,
        &mut loader,
        &[Step {
            anchor: d.anchor,
            command,
        }],
        71,
    );
    let Outcome::Defeat(ModeScore::Peak(loss)) = summary.outcome else {
        panic!("{summary:?}")
    };
    assert_eq!(
        loss.reason,
        "ByLevelLoseCheck/TeamLight.OnListenCharacterDie"
    );
    assert_eq!(loss.avatar_deaths, ["UID_1501"]);
    assert_eq!(replay.unwrap().snapshot().action, 2);
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large Rust test stack"]
fn pearl_rank01_shared_limit_force_kill_and_blocked_heal() {
    use hsr_kernel::{entity::DeathState, vm::target_alias::ExecutionContext};
    let (mut input, mut loader) = peak_fixture();
    input.pre_battle = None;
    input.avatars.remove(2);
    let mut sim = input.build(&mut loader, 71).unwrap();
    assert!(matches!(
        sim.advance_strict(input.max_turns),
        Ok(Advance::Decision(_))
    ));
    assert_eq!(rescues_left(&sim), Some(2.0));
    let mut ctx = ExecutionContext::new(KING, "lethal_fixture");
    ctx.ability_target_ids = vec!["UID_1501".into()];
    // Controlled VM stimulus only: use the real equipped listeners, not a bypass to the insert.
    let kill = json!({"$type":"RPG.GameCore.ForceKill","TargetType":{"Alias":"AbilityTargetEntity"},"AllowRevive":false});
    let mut forced = sim.clone();
    forced.world.execute_task(&kill, &mut ctx).unwrap();
    assert_eq!(forced.world.challenge_avatar_deaths, ["UID_1501"]);
    assert_eq!(forced.world.count_pending_actions(PEARL, RESCUE), 0);
    let mut heal = json!({"$type":"RPG.GameCore.HealHP", "TargetType":{"Alias":"AbilityTargetEntity"},"HealValue":100.0,"AliveOnly":false});
    forced.world.execute_task(&heal, &mut ctx).unwrap();
    assert_eq!(
        forced.world.get_entity("UID_1501").unwrap().death_state(),
        DeathState::Dead
    );
    assert_eq!(rescues_left(&forced), Some(2.0));
    let mut unknown = sim.clone();
    let mut allowed = kill.clone();
    allowed["AllowRevive"] = json!(true);
    assert!(unknown
        .world
        .execute_task(&allowed, &mut ctx)
        .unwrap_err()
        .contains("ForceKill.AllowRevive"));
    assert!(unknown.world.challenge_avatar_deaths.is_empty());
    let lethal = json!({
        "$type":"RPG.GameCore.DamageByAttackProperty", "TargetType":{"Alias":"AbilityTargetEntity"},
        "AttackProperty":{"AttackType":"TrueDamage","FinalFormulaType":"ByBaseDamage","DamageValue":100000}
    });
    let mut blocked = sim.clone();
    blocked
        .world
        .bundle_mut()
        .load_global_modifier_value("no_heal", &json!({"BehaviorFlagList":["DisableHealHP"]}));
    blocked
        .world
        .grant_modifier_simple("UID_1501", KING, "no_heal")
        .unwrap()
        .unwrap();
    blocked.world.execute_task(&lethal, &mut ctx).unwrap();
    blocked.world.settle_attack_boundary().unwrap();
    assert_eq!(blocked.world.count_pending_actions(PEARL, RESCUE), 1);
    blocked.drain_scheduler().unwrap();
    assert_eq!(blocked.world.challenge_avatar_deaths, ["UID_1501"]);
    assert_eq!(rescues_left(&blocked), Some(1.0));
    ctx.ability_target_ids = vec!["UID_1501".into(), PEARL.into(), "UID_1506".into()];
    sim.world.execute_task(&lethal, &mut ctx).unwrap();
    sim.world.settle_attack_boundary().unwrap();
    assert_eq!(sim.world.count_pending_actions(PEARL, RESCUE), 2);
    assert_eq!(sim.world.challenge_avatar_deaths, ["UID_1506"]);
    assert_eq!(rescues_left(&sim), Some(2.0));
    heal["AliveOnly"] = json!(true);
    sim.world.execute_task(&heal, &mut ctx).unwrap();
    for tid in ["UID_1501", PEARL] {
        assert_eq!(
            sim.world.get_entity(tid).unwrap().death_state(),
            DeathState::RevivableLimbo
        );
    }
    sim.world.sync_views();
    let mask = |name| json!({"$type":"RPG.GameCore.ByTargetAliveState", "TargetType":{"Alias":"Caster"}, "AliveStateMask":name});
    let self_ctx = ExecutionContext::new(PEARL, "");
    for (name, expected) in [
        ("Mask_AliveOnly", false),
        ("Mask_AliveOrRevivable", true),
        ("Bit_Deathrattle", false),
        ("Bit_Died", false),
    ] {
        assert_eq!(
            hsr_kernel::vm::predicates::eval_predicate(&sim.world, Some(&mask(name)), &self_ctx),
            Ok(expected)
        );
    }
    sim.world.diag.trace_enabled = true;
    sim.drain_scheduler().unwrap();
    assert_eq!(rescues_left(&sim), Some(0.0));
    assert_eq!(sim.world.challenge_avatar_deaths, ["UID_1506"]);
    assert_eq!(
        sim.world
            .diag
            .delay_diag
            .iter()
            .filter(|r| r.4 == "heal" && r.5 == RESCUE)
            .map(|r| r.1.as_str())
            .collect::<Vec<_>>(),
        ["UID_1501->UID_1501", "UID_1503->UID_1503"]
    );
    for tid in ["UID_1501", PEARL] {
        assert_eq!(
            sim.world.get_entity(tid).unwrap().death_state(),
            DeathState::Alive
        );
        assert!(!sim.world.modifier_engine.has_modifier(tid, LISTENER, None));
    }
    sim.world.execute_task(&lethal, &mut ctx).unwrap();
    sim.world.settle_attack_boundary().unwrap();
    assert_eq!(sim.world.count_pending_actions(PEARL, RESCUE), 0);
    assert_eq!(
        sim.world.challenge_avatar_deaths,
        ["UID_1506", "UID_1501", PEARL]
    );
    assert!(sim.world.pending_dying_entities.is_empty());
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large Rust test stack"]
fn peak_30512022_manual_assist_60051_menu_defer_settle_and_replay() {
    use hsr_kernel::axis::{
        coverage::{audit_branch_coverage, AuditVerdict, BranchAuditOptions},
        session::{verify_axis, Session},
        PeakOptions, Tier,
    };
    use hsr_kernel::simulator::strict::Reject;

    const ASSIST: &str = "BattleEvent_60051";
    const COMPANION: &str = "BattleEvent_60052";
    const ASSIST_ABILITY: &str = "Monster_W5_Gluttony_01_BE_Phase01";
    let (legacy_cfg, mut loader) = peak_fixture();
    let axis = axis_sources::peak_current_verdict();
    assert_eq!(axis.len(), 437);

    // 1. Default mode keeps the 437-step automatic replay intact (2 auto_ultras).
    let (legacy_summary, legacy_session) = replay_axis(&legacy_cfg, &mut loader, &axis, 71);
    assert_eq!(legacy_summary.consumed, 437);
    assert!(matches!(legacy_summary.outcome, Outcome::Victory(_)));
    let legacy_session = legacy_session.unwrap();
    let legacy_trace = legacy_session.trace();
    assert_eq!(legacy_trace.auto_ultras.len(), 2);
    assert!(legacy_trace.auto_ultras.iter().all(|a| a.actor == ASSIST && a.skill_key == "Skill03"));
    assert_eq!(legacy_trace.damage.len(), 5890);

    // 2. Explicit manual mode on the same 30512022 seed 71 battle.
    let mut manual_cfg = legacy_cfg.clone();
    manual_cfg.manual_assist_ultra = true;
    let assist_cmd = Command::Cast {
        actor: ASSIST.into(),
        kind: ActionKind::Ultimate,
        skill_key: "Skill03".into(),
        targets: vec![KING.into()],
    };
    let assist_energy = |s: &Session<'_>| {
        s.snapshot()
            .units
            .iter()
            .find(|u| u.entity.name == ASSIST)
            .map(|u| u.entity.energy)
    };
    let boss_hp = |s: &Session<'_>| {
        let snap = s.snapshot();
        let u = snap.units.iter().find(|u| u.entity.name == KING).unwrap();
        (u.entity.current_hp, u.max_hp)
    };

    let mut session = Session::new(&manual_cfg, &mut loader, 71).unwrap();
    let mut saw_cup = 0usize;
    let mut saw_gun = 0usize;
    let mut saw_below_full = 0usize;
    let mut saw_energy_blocker = 0usize;
    let mut saw_insert_blocker = 0usize;
    let mut max_below_full = 0.0_f64;

    let first_full = loop {
        let Boundary::Decision(d) = session.advance() else {
            panic!("expected decision before 60051 reached full energy");
        };
        if d.anchor.actor == "BattleEvent_20053" {
            saw_cup += 1;
            assert!(!d.legal.contains(&assist_cmd));
        }
        if d.anchor.actor == "BattleEvent_20042" {
            saw_gun += 1;
            assert!(!d.legal.contains(&assist_cmd));
        }
        assert!(
            !d.legal.iter().any(|c| matches!(c, Command::Cast { actor, .. } if actor == COMPANION))
                && !d.unavailable.iter().any(|u| u.actor == COMPANION),
            "non-player companion 60052 must never appear in menu"
        );
        if let Some(ep) = assist_energy(&session) {
            if ep >= 100.0 - 1e-4 {
                break d;
            }
            saw_below_full += 1;
            max_below_full = max_below_full.max(ep);
            assert!(!d.legal.contains(&assist_cmd), "60051 must not appear at energy {ep}");
            if let Some(u) = d.unavailable.iter().find(|u| u.actor == ASSIST) {
                if u.reason.contains("energy") {
                    saw_energy_blocker += 1;
                } else if u.reason.contains("current insert does not allow an ultimate") {
                    saw_insert_blocker += 1;
                } else {
                    panic!("unexpected 60051 unavailable reason at {:?}: {u:?}", d.anchor);
                }
            }
            let mut probe = session.fork();
            assert!(matches!(
                probe.submit(&Step {
                    anchor: d.anchor.clone(),
                    command: assist_cmd.clone(),
                }),
                Err(Reject::Illegal(_))
            ));
        } else {
            assert!(!d.legal.contains(&assist_cmd));
        }
        let step = &axis[session.prefix().len()];
        assert_eq!(d.anchor, step.anchor, "prefix diverged before 60051 reached 100 SP");
        session.submit(step).unwrap();
    };

    assert!(saw_cup >= 3 && saw_gun >= 5, "cup={saw_cup} gun={saw_gun}");
    assert!(
        saw_below_full > 0 && saw_energy_blocker > 0 && saw_insert_blocker > 0
            && max_below_full > 0.0 && max_below_full < 100.0,
        "below={saw_below_full} energy_blk={saw_energy_blocker} insert_blk={saw_insert_blocker} max_ep={max_below_full}"
    );
    assert_eq!(assist_energy(&session), Some(100.0));
    assert!(session.trace().auto_ultras.is_empty(), "must not auto-consume before menu opens");
    assert!(first_full.legal.contains(&assist_cmd), "legal={:?}", first_full.legal);
    let view = session.player_view().unwrap();
    assert_eq!(
        view.target_options(ASSIST, ActionKind::Ultimate, "Skill03"),
        vec![&[KING.to_string()][..]]
    );
    // Reject illegal target lists without mutating state.
    let cursor_before = session.snapshot().random_cursor;
    for bad_targets in [vec![], vec!["UID_1506".into()], vec![HAND.into()]] {
        assert!(matches!(
            session.submit(&Step {
                anchor: first_full.anchor.clone(),
                command: Command::Cast {
                    actor: ASSIST.into(),
                    kind: ActionKind::Ultimate,
                    skill_key: "Skill03".into(),
                    targets: bad_targets,
                },
            }),
            Err(Reject::Illegal(_))
        ));
    }
    assert_eq!(assist_energy(&session), Some(100.0));
    assert_eq!(session.snapshot().random_cursor, cursor_before);

    // 3. Branch A: press immediately at the first full-energy window.
    let mut press_now = session.fork();
    let (hp_before, boss_max_hp) = boss_hp(&press_now);
    let elation_before = press_now.snapshot().elation_points;
    let receipt = press_now
        .submit(&Step {
            anchor: first_full.anchor.clone(),
            command: assist_cmd.clone(),
        })
        .unwrap();
    assert_eq!(receipt.ability.as_deref(), Some(ASSIST_ABILITY));
    assert_eq!(receipt.executed_targets.as_deref(), Some(&[KING.to_string()][..]));
    assert_eq!(
        (receipt.energy_before, receipt.energy_after, receipt.energy_spent, receipt.completed),
        (Some(100.0), Some(0.0), 100.0, true)
    );
    assert_eq!(assist_energy(&press_now), Some(0.0));
    let (hp_after, _) = boss_hp(&press_now);
    assert!(((hp_before - hp_after) - boss_max_hp * 0.04).abs() < 1e-4);
    assert!(press_now.snapshot().elation_points > elation_before);
    let trace_now = press_now.trace();
    let hits = &trace_now.damage[receipt.dmg_log_start..receipt.dmg_log_end];
    assert_eq!(hits.len(), 8);
    assert!(hits
        .iter()
        .all(|h| h.actor == ASSIST && h.target == KING && (h.final_dmg - boss_max_hp * 0.005).abs() < 1e-6));
    assert!(trace_now.turns.iter().any(|t| t.action_seq == receipt.action
        && t.actor_name == ASSIST
        && t.action_kind == "Ultimate"
        && t.ability_name == ASSIST_ABILITY
        && t.targets == [KING]));
    assert!(trace_now.auto_ultras.is_empty());
    // Next decision cannot double-cast 60051, and advancing across ResetTurn never auto-fires it.
    let mut advanced_turns = 0usize;
    let start_turn = first_full.anchor.turn;
    while advanced_turns < 2 {
        let Boundary::Decision(d) = press_now.advance() else {
            panic!("expected decision after immediate 60051 cast");
        };
        assert!(!d.legal.contains(&assist_cmd));
        assert!(press_now.trace().auto_ultras.is_empty());
        if d.anchor.turn > start_turn {
            advanced_turns += 1;
        }
        let cmd = if d.legal.contains(&Command::Wait) {
            Command::Wait
        } else {
            d.legal[0].clone()
        };
        press_now.submit(&Step { anchor: d.anchor, command: cmd }).unwrap();
    }
    let rec_now = press_now.prefix().to_vec();
    let (rep_now, rep_now_s) = replay_axis(&manual_cfg, &mut loader, &rec_now, 71);
    assert_eq!(rep_now.consumed, rec_now.len());
    assert!(matches!(rep_now.outcome, Outcome::Exhausted { .. }));
    let rep_now_s = rep_now_s.unwrap();
    assert_eq!(rep_now_s.trace().damage, press_now.trace().damage);
    assert_eq!(rep_now_s.trace().random, press_now.trace().random);
    assert!(rep_now_s.trace().controls.is_empty());
    assert!(rep_now_s.trace().auto_ultras.is_empty());
    assert!(rep_now_s.trace().random.iter().all(|e| e.source == RandomSource::Natural));
    // Replaying the manual axis under legacy auto mode must fail instead of silently drifting.
    let (wrong_mode, _) = replay_axis(&legacy_cfg, &mut loader, &rec_now, 71);
    assert!(
        matches!(wrong_mode.outcome, Outcome::WrongAnchor { .. } | Outcome::Illegal { .. }),
        "unexpected wrong-mode outcome: {wrong_mode:?}"
    );

    // 4. Branch B: defer at first full-energy window across ResetTurn -> later turn, then press!
    let mut defer = session.fork();
    let defer_cmd = if first_full.legal.contains(&Command::Wait) {
        Command::Wait
    } else {
        first_full
            .legal
            .iter()
            .find(|c| *c != &assist_cmd)
            .unwrap()
            .clone()
    };
    defer
        .submit(&Step {
            anchor: first_full.anchor.clone(),
            command: defer_cmd,
        })
        .unwrap();
    let mut saw_after_turn = false;
    let later_window = loop {
        let Boundary::Decision(d) = defer.advance() else {
            panic!("expected later decision while holding 60051");
        };
        assert_eq!(assist_energy(&defer), Some(100.0), "60051 was auto-consumed while deferred at {:?}", d.anchor);
        assert!(defer.trace().auto_ultras.is_empty());
        if d.anchor.window == Window::AfterTurn {
            saw_after_turn = true;
            assert!(d.legal.contains(&assist_cmd), "60051 must still be legal at AfterTurn");
            assert!(d.legal.contains(&Command::Wait));
        }
        if d.anchor.turn > start_turn && d.legal.contains(&assist_cmd) {
            break d;
        }
        let next_cmd = if d.legal.contains(&Command::Wait) {
            Command::Wait
        } else {
            d.legal.iter().find(|c| *c != &assist_cmd).unwrap().clone()
        };
        defer.submit(&Step { anchor: d.anchor, command: next_cmd }).unwrap();
    };
    assert!(saw_after_turn, "must hold across ResetTurn -> AfterTurn without auto-consumption");
    assert!(later_window.anchor.turn > start_turn);

    // Branch C: keep deferring from enemy BeforeAction into a later ally Primary turn,
    // cast 60051 inside Primary, and confirm the ally's Primary menu re-opens without 60051.
    let mut hold_to_primary = defer.fork();
    let mut cursor_window = later_window.clone();
    let primary_window = loop {
        if cursor_window.anchor.window == Window::Primary && cursor_window.legal.contains(&assist_cmd) {
            break cursor_window;
        }
        let next_cmd = if cursor_window.legal.contains(&Command::Wait) {
            Command::Wait
        } else {
            cursor_window.legal.iter().find(|c| *c != &assist_cmd).unwrap().clone()
        };
        hold_to_primary
            .submit(&Step {
                anchor: cursor_window.anchor,
                command: next_cmd,
            })
            .unwrap();
        let Boundary::Decision(d) = hold_to_primary.advance() else {
            panic!("expected later ally Primary window while holding 60051");
        };
        assert_eq!(assist_energy(&hold_to_primary), Some(100.0));
        assert!(hold_to_primary.trace().auto_ultras.is_empty());
        cursor_window = d;
    };
    let primary_receipt = hold_to_primary
        .submit(&Step {
            anchor: primary_window.anchor.clone(),
            command: assist_cmd.clone(),
        })
        .unwrap();
    assert_eq!(
        (primary_receipt.energy_before, primary_receipt.energy_after, primary_receipt.energy_spent),
        (Some(100.0), Some(0.0), 100.0)
    );
    let Boundary::Decision(reopened) = hold_to_primary.advance() else {
        panic!("expected ally Primary menu to reopen after 60051 cast");
    };
    assert_eq!(reopened.anchor.window, Window::Primary);
    assert_eq!(reopened.anchor.actor, primary_window.anchor.actor);
    assert_eq!(reopened.anchor.turn, primary_window.anchor.turn);
    assert!(!reopened.legal.contains(&assist_cmd));
    assert!(hold_to_primary.trace().auto_ultras.is_empty());

    // Checkpoint save/load at the deferred full-energy boundary preserves manual mode and rejects mismatch.
    let ckpt_dir = std::env::temp_dir().join(format!("hsr-assist60051-{}", std::process::id()));
    std::fs::create_dir_all(&ckpt_dir).unwrap();
    let ckpt = ckpt_dir.join("deferred.ckpt");
    let identity = "554588df961c0d13cd68b274265f07024e89e4abbbde1b16e1ad31482780a029";
    defer.save_checkpoint(&ckpt, identity).unwrap();
    let wrong_prep = legacy_cfg.prepare(&mut loader).unwrap();
    assert!(Session::load_checkpoint(&wrong_prep, &ckpt, identity).is_err());
    let right_prep = manual_cfg.prepare(&mut loader).unwrap();
    let mut loaded = Session::load_checkpoint(&right_prep, &ckpt, identity).unwrap();
    std::fs::remove_dir_all(&ckpt_dir).unwrap();
    assert_eq!(loaded.decision(), Some(&later_window));

    let (hp_before_defer, _) = boss_hp(&defer);
    let elation_before_defer = defer.snapshot().elation_points;
    let defer_receipt = defer
        .submit(&Step {
            anchor: later_window.anchor.clone(),
            command: assist_cmd.clone(),
        })
        .unwrap();
    let loaded_receipt = loaded
        .submit(&Step {
            anchor: later_window.anchor.clone(),
            command: assist_cmd.clone(),
        })
        .unwrap();
    assert_eq!(defer_receipt, loaded_receipt);
    assert_eq!(defer_receipt.ability.as_deref(), Some(ASSIST_ABILITY));
    assert_eq!(
        (defer_receipt.energy_before, defer_receipt.energy_after, defer_receipt.energy_spent),
        (Some(100.0), Some(0.0), 100.0)
    );
    let (hp_after_defer, _) = boss_hp(&defer);
    assert!(((hp_before_defer - hp_after_defer) - boss_max_hp * 0.04).abs() < 1e-4);
    assert!(defer.snapshot().elation_points > elation_before_defer);
    assert!(defer.trace().auto_ultras.is_empty());

    // Replay + verify_axis + all-pauses branch coverage audit on the deferred manual recording.
    let rec_defer = defer.prefix().to_vec();
    let verified = verify_axis(&manual_cfg, &mut loader, &rec_defer, &[], &[71]).unwrap();
    assert_eq!(verified.len(), 1);
    assert_eq!(verified[0].consumed, rec_defer.len());
    assert!(matches!(verified[0].outcome, Outcome::Exhausted { .. }));
    let audit = audit_branch_coverage(
        &manual_cfg,
        &mut loader,
        &rec_defer,
        71,
        BranchAuditOptions {
            include_static: false,
            check_fork_immutability: false,
            ..Default::default()
        },
    );
    assert_eq!(audit.verdict, AuditVerdict::Clean, "{}", audit.summary_line());
    assert_eq!(audit.dynamic.baseline.auto_ultras, 0);
    assert_eq!(audit.dynamic.paused.auto_ultras, 0);
    assert_eq!(audit.dynamic.baseline.consumed_steps, rec_defer.len());

    // 5. Other modes with manual_assist_ultra = true must not mis-expose BattleEvents.
    let mut moc_cfg = axis_sources::moc_30128041(legacy_cfg.clone());
    moc_cfg.manual_assist_ultra = true;
    let mut knight_cfg = legacy_cfg;
    knight_cfg.stage_id = 30512012;
    knight_cfg.manual_assist_ultra = true;
    knight_cfg.endgame = hsr_kernel::axis::Endgame::AnomalyArbitration(PeakOptions {
        tier: Tier::Knight,
        cycle_limit: 7,
        rage_window_cycles: 4,
        reset_cycle_gauge_on_wave_switch: false,
        tag_buff_ids: vec![3033090],
        selected_buff_id: None,
    });
    for other_cfg in [moc_cfg, knight_cfg] {
        let mut s = Session::new(&other_cfg, &mut loader, 71).unwrap();
        for _ in 0..12 {
            let Boundary::Decision(d) = s.advance() else {
                break;
            };
            assert!(
                !d.legal.iter().any(|c| matches!(c, Command::Cast { actor, .. } if actor.starts_with("BattleEvent_"))),
                "unexpected BattleEvent in stage {} legal menu: {:?}",
                other_cfg.stage_id,
                d.legal
            );
            let cmd = if d.legal.contains(&Command::Wait) {
                Command::Wait
            } else {
                d.legal[0].clone()
            };
            s.submit(&Step { anchor: d.anchor, command: cmd }).unwrap();
        }
    }
    println!(
        "manual 60051 verified: first_full={:?}, later={:?}, rec_now={}, rec_defer={}",
        first_full.anchor,
        later_window.anchor,
        rec_now.len(),
        rec_defer.len()
    );
}
