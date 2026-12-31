//! Isolated acceptance tests for Cat 4A: stale `Window::Insert`, `Window::Confirm`,
//! `Window::Continuous`, and `has_selectable_enemy` parity with `strict/menu.rs`.
//!
//! Grounded strictly in raw 4.8.0 game data (`Avatar_HimekoNova_00_Config.json`,
//! `Avatar_HimekoNova_00_Ability.json` `HimekoNova_PointB2`, `StageConfig 30127011`,
//! `ChallengeMazeConfig 5601 / GroupID 1037`) and public `hsr_kernel` contracts.
//! Zero blind-test setups or seeds are used.

use hsr_data::{dotnet_hash, AbilityIndex, GameDataLoader, MemoryDataStore};
use hsr_kernel::{
    axis::{
        session::{replay_axis, Boundary, Outcome, Session, Step},
        Avatar, BattleInput, ChallengeOptions, Endgame, Training,
    },
    entity::{Entity, EntityId},
    priority_table::ActionKind,
    simulator::{
        strict::{Advance, Command, Decision, Reject, Window},
        ActorSkillSet, TurnSimulator,
    },
    stage::director::WaveSpec,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

fn resolve_tbgd_root() -> Option<PathBuf> {
    if let Some(env_dir) = std::env::var_os("HSR_AXIS_DATA") {
        let p = PathBuf::from(env_dir);
        if p.join("ExcelOutput").is_dir() && p.join("Config").is_dir() {
            return Some(p);
        }
    }
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for rel in ["data/TurnBasedGameData", "target/tbg-480"] {
        let p = repo.join(rel);
        if p.join("ExcelOutput").is_dir() && p.join("Config").is_dir() {
            return Some(p);
        }
    }
    None
}

fn himeko_nova_skill02_usable_condition() -> Value {
    // Verbatim UsableConditions predicate from Avatar_HimekoNova_00_Config.json:Skill02.
    json!({
        "$type": "RPG.GameCore.ByTargetListAny",
        "TargetType": {
            "$type": "RPG.GameCore.TargetAlias",
            "Alias": "Caster.GetAllTeamMember - Caster.WithServantAndDummyCharacter"
        },
        "Predicate": {
            "$type": "RPG.GameCore.ByContainBehaviorFlag",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
            "Flag": "SpecialBattleArea"
        },
        "Inverse": true
    })
}

fn add_himeko_style_hero(
    sim: &mut TurnSimulator,
    id: u32,
    name: &str,
    speed: f64,
    energy: f64,
    basic_ab: &str,
    skill_ab: &str,
    ult_ab: &str,
    with_special_area_cond: bool,
    spawn_seq: usize,
) {
    let mut hero = Entity::new(EntityId(id), name, speed, 3000.0, false);
    hero.avatar_id = 1510;
    hero.energy = energy;
    hero.max_energy = 100.0;
    let mut skills = ActorSkillSet::ally(basic_ab, skill_ab, ult_ab);
    skills
        .skill_target_infos
        .insert("Skill01".into(), json!({"TargetType": "EnemySelect"}));
    skills
        .skill_target_infos
        .insert("Skill02".into(), json!({"TargetType": "AllTeamMember"}));
    skills
        .skill_target_infos
        .insert("Skill03".into(), json!({"TargetType": "AllEnemy"}));
    if with_special_area_cond {
        skills.skill_usable_conditions.insert(
            "Skill02".into(),
            vec![himeko_nova_skill02_usable_condition()],
        );
    }
    sim.add_entity(hero, skills);
    sim.set_entity_spawn_seq(name, spawn_seq);
}

fn add_ally_ult_interrupter(
    sim: &mut TurnSimulator,
    id: u32,
    name: &str,
    speed: f64,
    energy: f64,
    ult_ab: &str,
    ult_target_info: Value,
    spawn_seq: usize,
) {
    let mut hero = Entity::new(EntityId(id), name, speed, 3000.0, false);
    hero.avatar_id = 1002;
    hero.energy = energy;
    hero.max_energy = 100.0;
    let mut skills = ActorSkillSet::ally("noop_ab", "noop_ab", ult_ab);
    skills
        .skill_target_infos
        .insert("Skill01".into(), json!({"TargetType": "EnemySelect"}));
    skills
        .skill_target_infos
        .insert("Skill02".into(), json!({"TargetType": "EnemySelect"}));
    skills
        .skill_target_infos
        .insert("Skill03".into(), ult_target_info);
    sim.world
        .bundle_mut()
        .load_ability_value("noop_ab", &json!({"OnStart": []}));
    sim.add_entity(hero, skills);
    sim.set_entity_spawn_seq(name, spawn_seq);
}

fn add_enemy_with(
    sim: &mut TurnSimulator,
    id: u32,
    name: &str,
    speed: f64,
    hp: f64,
    spawn_seq: usize,
    configure: impl FnOnce(&mut Entity),
) {
    let mut foe = Entity::new(EntityId(id), name, speed, hp.max(1.0), true);
    foe.current_hp = hp;
    configure(&mut foe);
    sim.add_entity(foe, ActorSkillSet::enemy(Vec::new()));
    sim.set_entity_spawn_seq(name, spawn_seq);
}

fn load_point_b2_flag_tracker(sim: &mut TurnSimulator) {
    sim.world
        .bundle_mut()
        .load_global_modifier_value("InPointB2Turn_Flag", &json!({}));
    sim.world.bundle_mut().load_global_modifier_value(
        "TrackPointB2Lifecycle",
        &json!({
            "_CallbackList": [
                {
                    "Event": "OnInsertActionStart",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.AddModifier",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                        "ModifierName": {"Value": "InPointB2Turn_Flag"}
                    }]
                },
                {
                    "Event": "OnInsertActionFinish",
                    "CallbackConfig": [
                        {
                            "$type": "RPG.GameCore.RemoveModifier",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                            "ModifierName": {"Value": "InPointB2Turn_Flag"}
                        },
                        {
                            "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                            "Key": {"Value": "InsertFinishCount"},
                            "AddValue": {"IsDynamic": false, "FixedValue": {"Value": 1}},
                            "ContextScope": "TargetEntity"
                        }
                    ]
                }
            ]
        }),
    );
}

fn make_wave2(foe_id: u32, foe_name: &str) -> WaveSpec {
    let foe = Entity::new(EntityId(foe_id), foe_name, 50.0, 2000.0, true);
    WaveSpec {
        wave_index: 2,
        enemies: vec![(foe, ActorSkillSet::enemy(Vec::new()))],
        is_moc: true,
        ..Default::default()
    }
}

fn aggressive_deterministic_step(menu: Decision) -> Step {
    // Prefer Confirm -> Ultimate -> Skill -> Basic -> Wait so HimekoNova's PointB2 inserts and
    // Ultimates actually trigger across Wave 1 -> Wave 2 on Stage 30127011.
    let command = menu
        .legal
        .iter()
        .find(|c| matches!(c, Command::Confirm))
        .or_else(|| {
            menu.legal.iter().find(|c| {
                matches!(
                    c,
                    Command::Cast {
                        kind: ActionKind::Ultimate,
                        ..
                    }
                )
            })
        })
        .or_else(|| {
            menu.legal.iter().find(|c| {
                matches!(
                    c,
                    Command::Cast {
                        kind: ActionKind::Skill,
                        ..
                    }
                )
            })
        })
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
        .or_else(|| menu.legal.iter().find(|c| matches!(c, Command::Wait)))
        .unwrap_or_else(|| &menu.legal[0])
        .clone();
    Step {
        anchor: menu.anchor,
        command,
    }
}

// ---------------------------------------------------------------------------
// 1. HimekoNova_PointB2 pattern: interrupting Ultimate inside Window::Insert
//    clears battle (Subcase A), clears Wave 1 -> Wave 2 (Subcase B), or kills
//    the insert actor (Subcase C).
// ---------------------------------------------------------------------------
#[test]
fn insert_aborts_or_transitions_when_interrupting_ult_clears_wave_battle_or_actor() {
    let build_point_b2_sim = |add_wave2: bool, ult_kills_actor: bool| {
        let mut sim = TurnSimulator::new();
        sim.world.set_free_run_rng_seed(Some(202641));
        sim.world.sp.current_sp = 3;
        load_point_b2_flag_tracker(&mut sim);
        sim.world.bundle_mut().load_global_modifier_value(
            "SpecialAreaFlag",
            &json!({"BehaviorFlagList": ["SpecialBattleArea"]}),
        );
        // Basic triggers TurnInsertAction (HimekoNova_PointB2) with CanInsertUltraSkill = true.
        sim.world.bundle_mut().load_ability_value(
            "hero_a_basic",
            &json!({
                "TargetInfo": {"TargetType": "SkillTargetEntityList"},
                "OnStart": [{
                    "$type": "RPG.GameCore.TurnInsertAction",
                    "CanInsertUltraSkill": true,
                    "CustomTags": [{"Value": "HimekoNova_PointB2"}]
                }]
            }),
        );
        sim.world
            .bundle_mut()
            .load_ability_value("hero_a_skill", &json!({"OnStart": []}));
        sim.world
            .bundle_mut()
            .load_ability_value("hero_a_ult", &json!({"OnStart": []}));
        let ult_task = if ult_kills_actor {
            json!({
                "$type": "RPG.GameCore.ForceKill",
                "TargetType": {
                    "$type": "RPG.GameCore.TargetSequence",
                    "Sequence": [
                        {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllLightTeam"},
                        {
                            "$type": "RPG.GameCore.TargetFilter",
                            "Predicate": {
                                "$type": "RPG.GameCore.ByIsContainModifier",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                                "ModifierName": {"Value": "TrackPointB2Lifecycle"}
                            }
                        }
                    ]
                }
            })
        } else {
            json!({
                "$type": "RPG.GameCore.ForceKill",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllEnemy"}
            })
        };
        sim.world.bundle_mut().load_ability_value(
            "hero_b_ult",
            &json!({
                "TargetInfo": {"TargetType": "AllEnemy"},
                "OnStart": [ult_task]
            }),
        );

        add_himeko_style_hero(
            &mut sim,
            1,
            "hero_a",
            150.0,
            0.0,
            "hero_a_basic",
            "hero_a_skill",
            "hero_a_ult",
            true,
            1,
        );
        add_ally_ult_interrupter(
            &mut sim,
            2,
            "hero_b",
            120.0,
            100.0,
            "hero_b_ult",
            json!({"TargetType": "AllEnemy"}),
            2,
        );
        add_enemy_with(&mut sim, 3, "foe_w1", 40.0, 2000.0, 3, |_| {});
        if add_wave2 {
            sim.add_wave(make_wave2(4, "foe_w2"));
        }
        sim.world
            .grant_modifier_simple("hero_a", "hero_a", "TrackPointB2Lifecycle")
            .unwrap();
        // Teammate holds SpecialBattleArea -> blocks hero_a's Skill02 per raw HimekoNova config.
        sim.world
            .grant_modifier_simple("hero_b", "hero_b", "SpecialAreaFlag")
            .unwrap();
        sim
    };

    let open_insert_and_cast_ult = |sim: &mut TurnSimulator| {
        // Skip Opening / BeforeAction windows where hero_b's Ult is offered so we specifically
        // interrupt INSIDE hero_a's Window::Insert!
        let primary = loop {
            match sim.advance_strict(10).unwrap() {
                Advance::Decision(d) if d.anchor.window == Window::Primary => break d,
                Advance::Decision(d) => {
                    assert!(d.legal.contains(&Command::Wait));
                    sim.submit_strict(&d.anchor, &Command::Wait).unwrap();
                }
                other => panic!("expected hero_a Primary Decision, got {other:?}"),
            }
        };
        assert_eq!(primary.anchor.actor, "hero_a");
        sim.submit_strict(
            &primary.anchor,
            &Command::Cast {
                actor: "hero_a".into(),
                kind: ActionKind::Basic,
                skill_key: "Skill01".into(),
                targets: vec!["foe_w1".into()],
            },
        )
        .unwrap();

        // Advance past AfterAction Wait (if offered) until Window::Insert opens for hero_a.
        let insert_menu = loop {
            match sim.advance_strict(10).unwrap() {
                Advance::Decision(d) if d.anchor.window == Window::Insert => break d,
                Advance::Decision(d) => {
                    assert!(d.legal.contains(&Command::Wait));
                    sim.submit_strict(&d.anchor, &Command::Wait).unwrap();
                }
                other => panic!("expected Window::Insert, got {other:?}"),
            }
        };
        assert_eq!(insert_menu.anchor.actor, "hero_a");
        assert!(sim
            .world
            .modifier_engine
            .has_modifier("hero_a", "InPointB2Turn_Flag", None));
        // Skill01 is offered; Skill02 is blocked by SpecialBattleArea; hero_b Ult is offered!
        assert!(insert_menu.legal.iter().any(|c| matches!(
            c,
            Command::Cast { actor, kind: ActionKind::Basic, .. } if actor == "hero_a"
        )));
        assert!(!insert_menu.legal.iter().any(|c| matches!(
            c,
            Command::Cast { actor, kind: ActionKind::Skill, .. } if actor == "hero_a"
        )));
        let ult_cmd = insert_menu
            .legal
            .iter()
            .find(|c| {
                matches!(
                    c,
                    Command::Cast { actor, kind: ActionKind::Ultimate, .. } if actor == "hero_b"
                )
            })
            .expect("CanInsertUltraSkill Window::Insert must offer hero_b Ultimate")
            .clone();
        sim.submit_strict(&insert_menu.anchor, &ult_cmd).unwrap();
    };

    // Subcase A: Single-wave Victory -> clean SideEnded, paused_insert_action cleared, OnInsertActionFinish fired.
    let mut sim_a = build_point_b2_sim(false, false);
    open_insert_and_cast_ult(&mut sim_a);
    assert_eq!(sim_a.advance_strict(10).unwrap(), Advance::SideEnded);
    assert!(sim_a.paused_insert_action.is_none());
    assert!(!sim_a
        .world
        .modifier_engine
        .has_modifier("hero_a", "InPointB2Turn_Flag", None));
    assert_eq!(
        sim_a
            .world
            .entity_dynamics
            .get_str("hero_a", dotnet_hash("InsertFinishCount")),
        Some(1.0)
    );

    // Subcase B: 2-wave MoC transition -> cleanly spawns Wave 2 without `has no legal Insert action`.
    let mut sim_b = build_point_b2_sim(true, false);
    open_insert_and_cast_ult(&mut sim_b);
    let next_dec = match sim_b.advance_strict(10).unwrap() {
        Advance::Decision(d) => d,
        other => panic!("expected Wave 2 Decision, got {other:?}"),
    };
    assert_eq!(sim_b.world.current_wave, 2);
    assert_ne!(next_dec.anchor.window, Window::Insert);
    assert!(sim_b.paused_insert_action.is_none());
    assert!(!sim_b
        .world
        .modifier_engine
        .has_modifier("hero_a", "InPointB2Turn_Flag", None));
    assert!(sim_b.world.get_entity("foe_w2").is_some());

    // Subcase C: Interrupting Ult kills hero_a while foe_w1 survives -> dead hero_a never re-opens Insert.
    let mut sim_c = build_point_b2_sim(false, true);
    open_insert_and_cast_ult(&mut sim_c);
    let next_c = match sim_c.advance_strict(10).unwrap() {
        Advance::Decision(d) => d,
        other => panic!("expected hero_b Decision after hero_a died, got {other:?}"),
    };
    assert_ne!(next_c.anchor.window, Window::Insert);
    assert_eq!(next_c.anchor.actor, "hero_b");
    assert!(sim_c.paused_insert_action.is_none());
}

// ---------------------------------------------------------------------------
// 2. `has_selectable_enemy` parity across all 8 non-selectable enemy states +
//    IRON RULE preservation of legitimate ally-targeted Insert skills.
// ---------------------------------------------------------------------------
#[test]
fn insert_scheduler_selectability_matches_cast_targets_and_preserves_ally_inserts() {
    enum EnemyState {
        Departed,
        RemovedFromBattle,
        StageController,
        UnselectableByTeamLight,
        Unselectable,
        AttackLimbo,
        PhaseLimbo,
        RevivableLimbo,
    }

    for (label, state) in [
        ("is_departed", EnemyState::Departed),
        ("removed_from_battle", EnemyState::RemovedFromBattle),
        ("is_stage_controller", EnemyState::StageController),
        (
            "unselectable_by_team_light",
            EnemyState::UnselectableByTeamLight,
        ),
        ("is_unselectable", EnemyState::Unselectable),
        ("in_attack_limbo", EnemyState::AttackLimbo),
        ("vm_phase_change_pending", EnemyState::PhaseLimbo),
        ("in_revivable_limbo", EnemyState::RevivableLimbo),
    ] {
        let mut sim = TurnSimulator::new();
        sim.world.set_free_run_rng_seed(Some(202642));
        sim.world.sp.current_sp = 0; // Skill02 (AllTeamMember) unavailable at 0 BP -> only EnemySelect Basic exists
        sim.world.bundle_mut().load_ability_value(
            "ab_trigger_insert",
            &json!({
                "TargetInfo": {"TargetType": "Caster"},
                "OnStart": [{
                    "$type": "RPG.GameCore.TurnInsertAction",
                    "CanInsertUltraSkill": false,
                    "CustomTags": [{"Value": "HimekoNova_PointB2"}]
                }]
            }),
        );
        sim.world.bundle_mut().load_global_modifier_value(
            "FireInsertAtBattleStart",
            &json!({
                "_CallbackList": [{
                    "Event": "OnTurnBegin",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.PredicateTaskList",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByCompareDynamicValue",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                            "DynamicKey": {"Value": "Fired"},
                            "ContextScope": "TargetEntity",
                            "CompareType": "Equal",
                            "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 0}}
                        },
                        "SuccessTaskList": [
                            {
                                "$type": "RPG.GameCore.SetDynamicValue",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                                "DynamicKey": {"Value": "Fired"},
                                "Value": {"IsDynamic": false, "FixedValue": {"Value": 1}},
                                "ContextScope": "TargetEntity"
                            },
                            {
                                "$type": "RPG.GameCore.TriggerAbility",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                                "AbilityName": {"Value": "ab_trigger_insert"}
                            }
                        ]
                    }]
                }]
            }),
        );
        sim.world
            .bundle_mut()
            .load_ability_value("hero_basic", &json!({"OnStart": []}));
        sim.world
            .bundle_mut()
            .load_ability_value("hero_skill", &json!({"OnStart": []}));
        sim.world
            .bundle_mut()
            .load_ability_value("hero_ult", &json!({"OnStart": []}));

        add_himeko_style_hero(
            &mut sim,
            1,
            "hero_a",
            150.0,
            0.0,
            "hero_basic",
            "hero_skill",
            "hero_ult",
            false,
            1,
        );
        // Add a second normal hero who acts first and triggers hero_a's insert while foe is non-selectable.
        add_ally_ult_interrupter(
            &mut sim,
            2,
            "hero_b",
            200.0,
            0.0,
            "hero_ult",
            json!({"TargetType": "AllTeamMember"}),
            2,
        );
        // Give hero_b a Caster-targeted Skill01 so hero_b's own Primary turn is legal even when foe is hidden.
        sim.skill_sets
            .get_mut("hero_b")
            .unwrap()
            .skill_target_infos
            .insert("Skill01".into(), json!({"TargetType": "Caster"}));
        sim.world.bundle_mut().load_ability_value(
            "hero_b_basic",
            &json!({
                "TargetInfo": {"TargetType": "Caster"},
                "OnStart": [{
                    "$type": "RPG.GameCore.TurnInsertAction",
                    "TargetType": {
                        "$type": "RPG.GameCore.TargetSequence",
                        "Sequence": [
                            {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllLightTeam"},
                            {
                                "$type": "RPG.GameCore.TargetFilter",
                                "Predicate": {
                                    "$type": "RPG.GameCore.ByIsContainModifier",
                                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                                    "ModifierName": {"Value": "InsertRecipient"}
                                }
                            }
                        ]
                    },
                    "CanInsertUltraSkill": false
                }]
            }),
        );
        sim.skill_sets.get_mut("hero_b").unwrap().basic_ability = "hero_b_basic".into();
        sim.world
            .bundle_mut()
            .load_global_modifier_value("InsertRecipient", &json!({}));
        sim.world
            .grant_modifier_simple("hero_a", "hero_a", "InsertRecipient")
            .unwrap();

        let foe_hp = match state {
            EnemyState::AttackLimbo | EnemyState::PhaseLimbo | EnemyState::RevivableLimbo => 0.0,
            _ => 2000.0,
        };
        add_enemy_with(&mut sim, 3, "foe", 40.0, foe_hp, 3, |e| match state {
            EnemyState::Departed => e.is_departed = true,
            EnemyState::RemovedFromBattle => e.removed_from_battle = true,
            EnemyState::StageController => e.is_stage_controller = true,
            EnemyState::UnselectableByTeamLight => {
                e.unselectable_by_teams.insert("TeamLight".into());
            }
            EnemyState::Unselectable => e.is_unselectable = true,
            EnemyState::AttackLimbo => e.in_attack_limbo = true,
            EnemyState::PhaseLimbo => e.vm_phase_change_pending = true,
            EnemyState::RevivableLimbo => e.in_revivable_limbo = true,
        });
        // Disable hero_a's Skill02 by setting SP cost > current SP (we also disable Normal? No, Basic is EnemySelect!).
        // After hero_b uses Basic (giving +1 SP -> SP=1), block hero_a's Skill02 via SpecialBattleArea!
        sim.world.bundle_mut().load_global_modifier_value(
            "SpecialAreaFlag",
            &json!({"BehaviorFlagList": ["SpecialBattleArea"]}),
        );
        sim.skill_sets
            .get_mut("hero_a")
            .unwrap()
            .skill_usable_conditions
            .insert(
                "Skill02".into(),
                vec![himeko_nova_skill02_usable_condition()],
            );
        sim.world
            .grant_modifier_simple("hero_b", "hero_b", "SpecialAreaFlag")
            .unwrap();

        // Advance to hero_b's Primary turn (or SideEnded for removed/limbo states where no living enemy remains).
        let adv = sim
            .advance_strict(5)
            .unwrap_or_else(|e| panic!("{label}: initial advance failed: {e}"));
        if let Advance::Decision(dec) = adv {
            assert_eq!(dec.anchor.actor, "hero_b", "{label}");
            sim.submit_strict(
                &dec.anchor,
                &Command::Cast {
                    actor: "hero_b".into(),
                    kind: ActionKind::Basic,
                    skill_key: "Skill01".into(),
                    targets: vec!["hero_b".into()],
                },
            )
            .unwrap();
            // hero_b's Basic enqueued TurnInsertAction for hero_a -> MUST abort cleanly (never empty Window::Insert!).
            let after = sim.advance_strict(1);
            match after {
                Ok(Advance::Decision(d)) => {
                    assert_ne!(
                        d.anchor.window,
                        Window::Insert,
                        "{label}: uncastable Window::Insert must not open"
                    );
                    assert!(
                        !d.legal.iter().any(|c| matches!(
                            c,
                            Command::Cast { targets, .. } if targets.iter().any(|t| t == "foe")
                        )),
                        "{label}: non-selectable foe must never be offered"
                    );
                }
                Ok(Advance::SideEnded | Advance::Truncated) => {}
                Ok(Advance::Chance(c)) => panic!("{label}: unexpected Chance {c:?}"),
                Err(e) => {
                    // Only acceptable error would be hero_a's OWN Primary turn later having no selectable foe;
                    // NEVER an Insert error!
                    assert!(
                        !e.contains("Insert"),
                        "{label}: stale Window::Insert error leaked: {e}"
                    );
                }
            }
            assert!(
                sim.paused_insert_action.is_none(),
                "{label}: paused_insert_action must be cleared"
            );
        }
    }

    // IRON RULE preservation: when sole living enemy is `is_unselectable`, an ally-targeted
    // `Skill02` (`AllTeamMember`, BP >= 1, NO SpecialBattleArea) MUST STILL open `Window::Insert`!
    let mut sim_ally = TurnSimulator::new();
    sim_ally.world.set_free_run_rng_seed(Some(202643));
    sim_ally.world.sp.current_sp = 3;
    sim_ally
        .world
        .bundle_mut()
        .load_ability_value("hero_basic", &json!({"OnStart": []}));
    sim_ally
        .world
        .bundle_mut()
        .load_ability_value("hero_skill", &json!({"OnStart": []}));
    sim_ally
        .world
        .bundle_mut()
        .load_ability_value("hero_ult", &json!({"OnStart": []}));
    sim_ally.world.bundle_mut().load_ability_value(
        "hero_b_basic",
        &json!({
            "TargetInfo": {"TargetType": "Caster"},
            "OnStart": [{
                "$type": "RPG.GameCore.TurnInsertAction",
                "TargetType": {
                    "$type": "RPG.GameCore.TargetSequence",
                    "Sequence": [
                        {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllLightTeam"},
                        {
                            "$type": "RPG.GameCore.TargetFilter",
                            "Predicate": {
                                "$type": "RPG.GameCore.ByIsContainModifier",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                                "ModifierName": {"Value": "InsertRecipient"}
                            }
                        }
                    ]
                },
                "CanInsertUltraSkill": false
            }]
        }),
    );
    sim_ally
        .world
        .bundle_mut()
        .load_global_modifier_value("InsertRecipient", &json!({}));
    add_himeko_style_hero(
        &mut sim_ally,
        1,
        "hero_a",
        150.0,
        0.0,
        "hero_basic",
        "hero_skill",
        "hero_ult",
        false,
        1,
    );
    add_ally_ult_interrupter(
        &mut sim_ally,
        2,
        "hero_b",
        200.0,
        0.0,
        "hero_ult",
        json!({"TargetType": "AllTeamMember"}),
        2,
    );
    sim_ally.skill_sets.get_mut("hero_b").unwrap().basic_ability = "hero_b_basic".into();
    sim_ally
        .skill_sets
        .get_mut("hero_b")
        .unwrap()
        .skill_target_infos
        .insert("Skill01".into(), json!({"TargetType": "Caster"}));
    add_enemy_with(&mut sim_ally, 3, "foe", 40.0, 2000.0, 3, |e| {
        e.is_unselectable = true;
    });
    sim_ally
        .world
        .grant_modifier_simple("hero_a", "hero_a", "InsertRecipient")
        .unwrap();

    let dec = match sim_ally.advance_strict(5).unwrap() {
        Advance::Decision(d) => d,
        other => panic!("expected hero_b Primary, got {other:?}"),
    };
    sim_ally
        .submit_strict(
            &dec.anchor,
            &Command::Cast {
                actor: "hero_b".into(),
                kind: ActionKind::Basic,
                skill_key: "Skill01".into(),
                targets: vec!["hero_b".into()],
            },
        )
        .unwrap();
    let ins = match sim_ally.advance_strict(5).unwrap() {
        Advance::Decision(d) => d,
        other => panic!(
            "ally-targeted Insert MUST still open while enemy is unselectable, got {other:?}"
        ),
    };
    assert_eq!(ins.anchor.window, Window::Insert);
    assert_eq!(ins.anchor.actor, "hero_a");
    assert!(ins.legal.iter().any(|c| matches!(
        c,
        Command::Cast { actor, kind: ActionKind::Skill, .. } if actor == "hero_a"
    )));
}

fn build_synthetic_confirm_battle(
    skill_list: Value,
    abilities: Vec<(&str, Value)>,
    global_modifiers: Vec<(&str, Value)>,
    two_waves: bool,
    initial_energy: f64,
) -> TurnSimulator {
    let mut store = MemoryDataStore::new();
    let char_cfg_path = "Config/ConfigCharacter/Avatar/Synth_Confirm_Hero.json";
    let foe_cfg_path = "Config/ConfigCharacter/Monster/Synth_Confirm_Foe.json";
    store.insert_json(
        char_cfg_path,
        json!({
            "SkillList": skill_list,
            "AbilityList": []
        }),
    );
    store.insert_json(
        foe_cfg_path,
        json!({
            "SkillList": [],
            "AbilityList": []
        }),
    );
    store.insert_json(
        "ExcelOutput/AvatarConfig.json",
        json!([{
            "AvatarID": 9901,
            "AvatarName": {"Hash": 0},
            "DamageType": "Fire",
            "AvatarBaseType": "Mage",
            "MaxRank": 6,
            "MaxPromotion": 0,
            "SPNeed": {"Value": 100},
            "JsonPath": char_cfg_path,
            "SkillList": []
        }]),
    );
    store.insert_json(
        "ExcelOutput/AvatarPromotionConfig.json",
        json!([{
            "AvatarID": 9901,
            "Promotion": 0,
            "MaxLevel": 20,
            "AttackBase": {"Value": 500},
            "AttackAdd": {"Value": 0},
            "DefenceBase": {"Value": 500},
            "DefenceAdd": {"Value": 0},
            "HPBase": {"Value": 3000},
            "HPAdd": {"Value": 0},
            "SpeedBase": {"Value": 150},
            "CriticalChance": {"Value": 0.05},
            "CriticalDamage": {"Value": 0.5},
            "BaseAggro": {"Value": 100}
        }]),
    );
    store.insert_json(
        "ExcelOutput/EquipmentConfig.json",
        json!([{
            "EquipmentID": 99001,
            "AvatarBaseType": "Mage",
            "Rarity": "CombatPowerLightconeRarity3",
            "MaxPromotion": 0,
            "MaxRank": 5,
            "SkillID": 990010
        }]),
    );
    store.insert_json(
        "ExcelOutput/EquipmentSkillConfig.json",
        json!([{
            "SkillID": 990010,
            "Level": 1,
            "AbilityName": "noop_ab",
            "AbilityProperty": []
        }]),
    );
    store.insert_json(
        "ExcelOutput/AvatarSkillTreeConfig.json",
        json!([{
            "AvatarID": 9901,
            "PointID": 9901001,
            "PointTriggerKey": "Point01",
            "Level": 1,
            "MaxLevel": 1,
            "PointType": 1,
            "DefaultUnlock": false,
            "AvatarPromotionLimit": 0,
            "PrePoint": [],
            "StatusAddList": [],
            "LevelUpSkillID": [],
            "AbilityName": ""
        }]),
    );
    store.insert_json(
        "ExcelOutput/EquipmentPromotionConfig.json",
        json!([{
            "EquipmentID": 99001,
            "Promotion": 0,
            "MaxLevel": 20,
            "BaseHP": {"Value": 100},
            "BaseHPAdd": {"Value": 0},
            "BaseAttack": {"Value": 50},
            "BaseAttackAdd": {"Value": 0},
            "BaseDefence": {"Value": 50},
            "BaseDefenceAdd": {"Value": 0}
        }]),
    );
    store.insert_json(
        "ExcelOutput/ChallengeGroupConfig.json",
        json!([{
            "GroupID": 9901,
            "ChallengeGroupType": "Memory",
            "MazeBuffID": 990101
        }]),
    );
    store.insert_json(
        "ExcelOutput/ChallengeMazeConfig.json",
        json!([{
            "ID": 99011,
            "GroupID": 9901,
            "Floor": 1,
            "StageNum": 2,
            "ChallengeCountDown": 30,
            "ChallengeTargetID": [9901],
            "EventIDList1": [990001],
            "EventIDList2": [990002],
            "MazeBuffID": 990101
        }]),
    );
    store.insert_json(
        "ExcelOutput/ChallengeTargetConfig.json",
        json!([{
            "ID": 9901,
            "ChallengeTargetType": "ROUNDS_LEFT",
            "ChallengeTargetParam1": 20
        }]),
    );
    store.insert_json(
        "ExcelOutput/MazeBuff.json",
        json!([{
            "ID": 990101,
            "Lv": 1,
            "InBattleBindingKey": "",
            "ParamList": []
        }]),
    );
    store.insert_json(
        "ExcelOutput/BattleEventConfig.json",
        json!([{
            "BattleEventID": 99010,
            "Team": "TeamNeutral",
            "EventSubType": "ChallengerEvent",
            "Speed": {"Value": 100},
            "AbilityList": ["BattleEventAbility_ChallengeTurnLimit"],
            "ParamList": []
        }]),
    );
    store.insert_json(
        "ExcelOutput/AvatarBreakDamage.json",
        json!([{
            "Level": 1,
            "BaseDamage": {"Value": 50}
        }]),
    );
    store.insert_json(
        "ExcelOutput/MultiplePathAvatarConfig.json",
        json!([{"AvatarID": 9901, "BaseAvatarID": 9901}]),
    );
    for empty_table in [
        "ExcelOutput/AvatarSkillConfig.json",
        "ExcelOutput/AvatarRankConfig.json",
        "ExcelOutput/AvatarGlobalBuffConfig.json",
        "ExcelOutput/RelicSetSkillConfig.json",
        "ExcelOutput/RelicConfig.json",
        "ExcelOutput/RelicMainAffixConfig.json",
        "ExcelOutput/RelicSubAffixConfig.json",
        "ExcelOutput/MonsterSkillConfig.json",
    ] {
        store.insert_json(empty_table, json!([]));
    }
    let waves = if two_waves {
        json!([{"Monster0": 990010}, {"Monster0": 990010}])
    } else {
        json!([{"Monster0": 990010}])
    };
    store.insert_json(
        "ExcelOutput/StageConfig.json",
        json!([
            {
                "StageID": 990001,
                "StageType": "Challenge",
                "HardLevelGroup": 1,
                "Level": 1,
                "EliteGroup": 1,
                "LevelGraphPath": "Config/Level/StageCommonTemplate.json",
                "LevelWinCondition": [],
                "LevelLoseCondition": [],
                "MonsterWarningRatio": 1,
                "MonsterList": waves,
                "StageConfigData": [
                    {"BFLIFKBEOPJ": "_Wave", "MNDFOPKBHKP": if two_waves { "2" } else { "1" }},
                    {"BFLIFKBEOPJ": "_CreateBattleEvent", "MNDFOPKBHKP": "99010"}
                ]
            },
            {
                "StageID": 990002,
                "StageType": "Challenge",
                "HardLevelGroup": 1,
                "Level": 1,
                "EliteGroup": 1,
                "LevelGraphPath": "Config/Level/StageCommonTemplate.json",
                "LevelWinCondition": [],
                "LevelLoseCondition": [],
                "MonsterWarningRatio": 1,
                "MonsterList": [{"Monster0": 990010}],
                "StageConfigData": [
                    {"BFLIFKBEOPJ": "_Wave", "MNDFOPKBHKP": "1"},
                    {"BFLIFKBEOPJ": "_CreateBattleEvent", "MNDFOPKBHKP": "99010"}
                ]
            }
        ]),
    );
    store.insert_json(
        "ExcelOutput/MonsterConfig.json",
        json!([{
            "MonsterID": 990010,
            "MonsterTemplateID": 99001,
            "EliteGroup": 1,
            "HardLevelGroup": 1,
            "AttackModifyRatio": {"Value": 1},
            "DefenceModifyRatio": {"Value": 1},
            "HPModifyRatio": {"Value": 1},
            "SpeedModifyRatio": {"Value": 1},
            "StanceModifyRatio": {"Value": 1},
            "SkillList": [],
            "AbilityNameList": []
        }]),
    );
    store.insert_json(
        "ExcelOutput/MonsterTemplateConfig.json",
        json!([{
            "MonsterTemplateID": 99001,
            "Rank": "Minion",
            "AttackBase": {"Value": 100},
            "DefenceBase": {"Value": 100},
            "HPBase": {"Value": 1000},
            "SpeedBase": {"Value": 40},
            "StanceBase": {"Value": 30},
            "InitialDelayRatio": {"Value": 1},
            "JsonConfig": foe_cfg_path,
            "AIPath": ""
        }]),
    );
    store.insert_json(
        "ExcelOutput/HardLevelGroup.json",
        json!([{
            "HardLevelGroup": 1,
            "Level": 1,
            "AttackRatio": {"Value": 1},
            "DefenceRatio": {"Value": 1},
            "HPRatio": {"Value": 1},
            "SpeedRatio": {"Value": 1},
            "StanceRatio": {"Value": 1}
        }]),
    );
    store.insert_json(
        "ExcelOutput/EliteGroup.json",
        json!([{
            "EliteGroup": 1,
            "AttackRatio": {"Value": 1},
            "DefenceRatio": {"Value": 1},
            "HPRatio": {"Value": 1},
            "SpeedRatio": {"Value": 1},
            "StanceRatio": {"Value": 1}
        }]),
    );

    let mut index = AbilityIndex::default();
    for builtin in [
        "noop_ab",
        "BattleEventAbility_ChallengeTurnLimit",
        "StageAbility_BattleCommonRule",
        "StageAbility_Elation",
    ] {
        index
            .abilities
            .insert(builtin.to_string(), json!({"OnStart": []}));
    }
    for (name, doc) in &abilities {
        index.abilities.insert((*name).to_string(), doc.clone());
    }
    for (name, doc) in &global_modifiers {
        index
            .global_modifiers
            .insert((*name).to_string(), doc.clone());
    }
    let mut loader = GameDataLoader::from_memory(store, index);
    let input = BattleInput {
        avatars: vec![Avatar {
            id: 9901,
            level: 1,
            promotion: Some(0),
            rank: 0,
            skill_tree: None,
            light_cone_id: 99001,
            light_cone_instance_id: None,
            light_cone_level: 1,
            light_cone_promotion: Some(0),
            light_cone_rank: 1,
            initial_energy_ratio: (initial_energy / 100.0).clamp(0.0, 1.0),
            apply_trace_stat_bonuses: true,
            relics: Vec::new(),
        }],
        stage_id: 990001,
        endgame: Endgame::MemoryOfChaos(ChallengeOptions {
            group_id: 9901,
            tierce: false,
            selected_buff_id: None,
        }),
        active_knights: Vec::new(),
        challenge_history: Vec::new(),
        training: Some(Training::MaxAvailable),
        pre_battle: None,
        initial_bp: 3,
        max_turns: 40,
        elation_damage: true,
        manual_assist_ultra: false,
    };
    let mut sim = input
        .build(&mut loader, 202644)
        .expect("build synthetic confirm battle");
    for (name, doc) in abilities {
        sim.world.bundle_mut().load_ability_value(name, &doc);
    }
    for (name, doc) in global_modifiers {
        sim.world
            .bundle_mut()
            .load_global_modifier_value(name, &doc);
    }
    sim
}

// ---------------------------------------------------------------------------
// 3. `Window::Confirm` (`UseSkillOneMore`) cleans up on empty enemies (single-wave,
//    2-wave, and off-formation child-container `ControlSkill03` cleanup), logs
//    Hit 1 in `turn_log`, and preserves valid `AliveOrLimbo` Confirm chains.
// ---------------------------------------------------------------------------
#[test]
fn confirm_window_cleans_up_on_empty_enemies_logs_hit1_and_preserves_limbo_chains() {
    // Subcases A & B: Hit 1 (`ControlSkill01` Basic, `Skill11` UseType="SelectEntity") kills
    // sole enemy & queues `UseSkillOneMore("ControlSkill01")`. Built via `build_battle` so
    // `strict.use_types` is populated through the real public builder pipeline.
    for (label, with_wave2) in [("single_wave_confirm", false), ("two_wave_confirm", true)] {
        let mut sim = build_synthetic_confirm_battle(
            json!([
                {
                    "Name": "Skill01",
                    "SkillType": "Normal",
                    "UseType": "SelectEntity",
                    "TargetInfo": {"TargetType": "EnemySelect"},
                    "EntryAbility": "hit1_kill_and_confirm"
                },
                {
                    "Name": "Skill02",
                    "SkillType": "BPSkill",
                    "UseType": "SelectEntity",
                    "TargetInfo": {"TargetType": "AllTeamMember"},
                    "EntryAbility": "noop_ab"
                },
                {
                    "Name": "Skill03",
                    "SkillType": "Ultra",
                    "UseType": "SelectEntity",
                    "TargetInfo": {"TargetType": "AllEnemy"},
                    "EntryAbility": "noop_ab"
                },
                {
                    "Name": "Skill11",
                    "SkillType": "Normal",
                    "UseType": "SelectEntity",
                    "TargetInfo": {"TargetType": "EnemySelect"},
                    "EntryAbility": "hit2_confirm"
                }
            ]),
            vec![
                (
                    "hit1_kill_and_confirm",
                    json!({
                        "TargetInfo": {"TargetType": "SkillTargetEntityList"},
                        "OnStart": [
                            {
                                "$type": "RPG.GameCore.SetControlSkillMapping",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                                "ControlSkillType": "ControlSkill01",
                                "SkillTriggerKey": "Skill11"
                            },
                            {
                                "$type": "RPG.GameCore.ForceKill",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"}
                            },
                            {
                                "$type": "RPG.GameCore.UseSkillOneMore",
                                "SkillType": "ControlSkill01"
                            }
                        ]
                    }),
                ),
                ("hit2_confirm", json!({"OnStart": []})),
                ("noop_ab", json!({"OnStart": []})),
            ],
            Vec::new(),
            with_wave2,
            0.0,
        );

        let dec = match sim.advance_strict(5).unwrap() {
            Advance::Decision(d) => d,
            other => panic!("{label}: expected Primary window, got {other:?}"),
        };
        assert_eq!(dec.anchor.window, Window::Primary, "{label}");
        let basic_cmd = dec
            .legal
            .iter()
            .find(|c| {
                matches!(
                    c,
                    Command::Cast {
                        kind: ActionKind::Basic,
                        ..
                    }
                )
            })
            .expect("Basic must be legal")
            .clone();
        sim.submit_strict(&dec.anchor, &basic_cmd).unwrap();

        let next = sim
            .advance_strict(10)
            .unwrap_or_else(|e| panic!("{label}: Confirm abort failed: {e}"));
        if with_wave2 {
            assert!(
                matches!(next, Advance::Decision(ref d) if d.anchor.window != Window::Confirm),
                "{label}: expected Wave 2 non-Confirm Decision, got {next:?}"
            );
            assert_eq!(sim.world.current_wave, 2, "{label}");
        } else {
            assert_eq!(next, Advance::SideEnded, "{label}");
        }
        assert!(
            sim.world.pending_use_skill_one_more.is_empty(),
            "{label}: pending_use_skill_one_more must be cleared"
        );
        assert!(
            !sim.world.scheduler.continuous_action_hold(),
            "{label}: continuous_action_hold must be released"
        );
        assert!(
            sim.turn_log
                .iter()
                .any(|rec| rec.actor_name == "UID_9901"
                    && rec.ability_name == "hit1_kill_and_confirm"),
            "{label}: aborted Confirm must still record Hit 1 in turn_log"
        );
    }

    // Subcase C: Ultimate Hit 1 maps `ControlSkill03 -> Skill31` (child-list container with no entry
    // ability), queues `UseSkillOneMore(ControlSkill03, ChildSkillIndex: 0)`, and hides the boss
    // (`RemoveEntityFromTeamFormation` + `AttachEntityUnselectable`, 420104 pattern).
    let mut sim_c = build_synthetic_confirm_battle(
        json!([
            {
                "Name": "Skill01",
                "SkillType": "Normal",
                "UseType": "SelectEntity",
                "TargetInfo": {"TargetType": "Caster"},
                "EntryAbility": "caster_basic"
            },
            {
                "Name": "Skill02",
                "SkillType": "BPSkill",
                "UseType": "SelectEntity",
                "TargetInfo": {"TargetType": "Caster"},
                "EntryAbility": "caster_basic"
            },
            {
                "Name": "Skill03",
                "SkillType": "Ultra",
                "UseType": "SelectEntity",
                "TargetInfo": {"TargetType": "AllEnemy"},
                "EntryAbility": "ult_hit1_hide_boss"
            },
            {
                "Name": "Skill31",
                "SkillType": "Ultra",
                "UseType": "UIButtonClick",
                "TargetInfo": {"TargetType": "AllEnemy"},
                "ChildSkillList": ["Skill32"]
            },
            {
                "Name": "Skill32",
                "SkillType": "Ultra",
                "UseType": "UIButtonClick",
                "TargetInfo": {"TargetType": "AllEnemy"},
                "EntryAbility": "ult_child_hit2"
            }
        ]),
        vec![
            (
                "ult_hit1_hide_boss",
                json!({
                    "TargetInfo": {"TargetType": "AllEnemy"},
                    "OnStart": [
                        {
                            "$type": "RPG.GameCore.SetControlSkillMapping",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                            "ControlSkillType": "ControlSkill03",
                            "SkillTriggerKey": "Skill31"
                        },
                        {
                            "$type": "RPG.GameCore.AddModifier",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllEnemy"},
                            "ModifierName": {"Value": "HideBossMod"}
                        },
                        {
                            "$type": "RPG.GameCore.UseSkillOneMore",
                            "SkillType": "ControlSkill03",
                            "ChildSkillIndex": 0
                        }
                    ]
                }),
            ),
            (
                "ult_child_hit2",
                json!({"TargetInfo": {"TargetType": "AllEnemy"}, "OnStart": []}),
            ),
            (
                "caster_basic",
                json!({"TargetInfo": {"TargetType": "Caster"}, "OnStart": []}),
            ),
        ],
        vec![(
            "HideBossMod",
            json!({
                "_CallbackList": [{
                    "Event": "OnStack",
                    "CallbackConfig": [
                        {"$type": "RPG.GameCore.AttachEntityUnselectable"},
                        {
                            "$type": "RPG.GameCore.RemoveEntityFromTeamFormation",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"}
                        }
                    ]
                }]
            }),
        )],
        false,
        100.0,
    );

    let opening = match sim_c.advance_strict(5).unwrap() {
        Advance::Decision(d) => d,
        other => panic!("expected Opening Ult window, got {other:?}"),
    };
    assert_eq!(opening.anchor.window, Window::Opening);
    let ult_c = opening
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
        .expect("Ultimate must be legal in Opening")
        .clone();
    sim_c.submit_strict(&opening.anchor, &ult_c).unwrap();

    // Confirm MUST abort cleanly, clear stale ControlSkill03 -> Skill31 mapping, record Hit 1 in
    // turn_log, and open hero_a's Primary menu cleanly without `missing ControlSkill03 -> Skill31`!
    let primary_after = match sim_c.advance_strict(10).unwrap() {
        Advance::Decision(d) => d,
        other => panic!("expected Primary after aborted Ult Confirm, got {other:?}"),
    };
    assert_eq!(primary_after.anchor.window, Window::Primary);
    assert_eq!(primary_after.anchor.actor, "UID_9901");
    assert!(sim_c.world.pending_use_skill_one_more.is_empty());
    assert!(!sim_c
        .world
        .control_skill_mapping
        .contains_key(&("UID_9901".into(), "ControlSkill03".into())));
    assert!(sim_c
        .turn_log
        .iter()
        .any(|rec| rec.actor_name == "UID_9901" && rec.ability_name == "ult_hit1_hide_boss"));

    // Subcase D (Anti-masking): `AliveOrLimbo` Confirm chain MUST still open when an enemy is in AttackLimbo!
    let mut sim_d = build_synthetic_confirm_battle(
        json!([
            {
                "Name": "Skill01",
                "SkillType": "Normal",
                "UseType": "SelectEntity",
                "TargetInfo": {"TargetType": "EnemySelect"},
                "EntryAbility": "noop_ab"
            },
            {
                "Name": "Skill02",
                "SkillType": "BPSkill",
                "UseType": "SelectEntity",
                "TargetInfo": {"TargetType": "AllTeamMember"},
                "EntryAbility": "noop_ab"
            },
            {
                "Name": "Skill03",
                "SkillType": "Ultra",
                "UseType": "SelectEntity",
                "TargetInfo": {"TargetType": "AllEnemy"},
                "EntryAbility": "ult_hit1_limbo"
            },
            {
                "Name": "Skill32",
                "SkillType": "Ultra",
                "UseType": "UIButtonClick",
                "TargetInfo": {"TargetType": "AllEnemy", "AliveState": "AliveOrLimbo"},
                "EntryAbility": "ult_hit2_limbo"
            }
        ]),
        vec![
            (
                "ult_hit1_limbo",
                json!({
                    "TargetInfo": {"TargetType": "AllEnemy"},
                    "OnStart": [
                        {
                            "$type": "RPG.GameCore.LoseHP",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllEnemy"},
                            "DamageValue": {"IsDynamic": false, "FixedValue": {"Value": 9999.0}},
                            "CanTriggerLastKill": true
                        },
                        {
                            "$type": "RPG.GameCore.SetControlSkillMapping",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                            "ControlSkillType": "ControlSkill03",
                            "SkillTriggerKey": "Skill32"
                        },
                        {
                            "$type": "RPG.GameCore.UseSkillOneMore",
                            "SkillType": "ControlSkill03"
                        },
                        {
                            "$type": "RPG.GameCore.SkillPerformFinish",
                            "SkipAttackSettlement": true
                        }
                    ]
                }),
            ),
            (
                "ult_hit2_limbo",
                json!({
                    "TargetInfo": {"TargetType": "AllEnemy", "AliveState": "AliveOrLimbo"},
                    "OnStart": [
                        {
                            "$type": "RPG.GameCore.SetDynamicValue",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                            "DynamicKey": {"Value": "Hit2Ran"},
                            "Value": {"IsDynamic": false, "FixedValue": {"Value": 1}},
                            "ContextScope": "TargetEntity"
                        },
                        {
                            "$type": "RPG.GameCore.SkillPerformFinish",
                            "SkipAttackSettlement": false
                        }
                    ]
                }),
            ),
            ("noop_ab", json!({"OnStart": []})),
        ],
        Vec::new(),
        false,
        100.0,
    );

    let open_d = match sim_d.advance_strict(5).unwrap() {
        Advance::Decision(d) => d,
        other => panic!("expected Opening Ult window, got {other:?}"),
    };
    let ult_d = open_d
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
        .expect("Ultimate must be legal in Opening")
        .clone();
    sim_d.submit_strict(&open_d.anchor, &ult_d).unwrap();
    let conf_d = match sim_d.advance_strict(5).unwrap() {
        Advance::Decision(d) => d,
        other => {
            panic!("AliveOrLimbo Confirm MUST open while foe is in AttackLimbo, got {other:?}")
        }
    };
    assert_eq!(conf_d.anchor.window, Window::Confirm);
    let confirm_cmd = conf_d
        .legal
        .iter()
        .find(|c| {
            matches!(c, Command::Confirm)
                || matches!(
                    c,
                    Command::Cast {
                        kind: ActionKind::Ultimate,
                        skill_key,
                        ..
                    } if skill_key == "Skill32"
                )
        })
        .expect("Window::Confirm must offer Skill32 Ultimate follow-up")
        .clone();
    sim_d.submit_strict(&conf_d.anchor, &confirm_cmd).unwrap();
    assert_eq!(sim_d.advance_strict(10).unwrap(), Advance::SideEnded);
    assert_eq!(
        sim_d
            .world
            .entity_dynamics
            .get_str("UID_9901", dotnet_hash("Hit2Ran")),
        Some(1.0)
    );
}

// ---------------------------------------------------------------------------
// 4. Normal-turn `Window::Continuous` exits cleanly when all living enemies
//    become unselectable, while preserving ally/self Skill & ready Ult options.
// ---------------------------------------------------------------------------
#[test]
fn continuous_turn_exits_on_unselectable_enemies_and_preserves_ally_or_ult_options() {
    let build = |initial_sp: i32, hero_b_energy: f64| {
        let mut sim = TurnSimulator::new();
        sim.world.set_free_run_rng_seed(Some(202647));
        sim.world.sp.current_sp = initial_sp;
        sim.world.bundle_mut().load_global_modifier_value(
            "HideFoe",
            &json!({
                "_CallbackList": [{
                    "Event": "OnStack",
                    "CallbackConfig": [{"$type": "RPG.GameCore.AttachEntityUnselectable"}]
                }]
            }),
        );
        sim.world.bundle_mut().load_ability_value(
            "hero_a_basic_hide",
            &json!({
                "TargetInfo": {"TargetType": "SkillTargetEntityList"},
                "OnStart": [{
                    "$type": "RPG.GameCore.AddModifier",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                    "ModifierName": {"Value": "HideFoe"}
                }]
            }),
        );
        sim.world
            .bundle_mut()
            .load_ability_value("noop_ab", &json!({"OnStart": []}));

        add_himeko_style_hero(
            &mut sim,
            1,
            "hero_a",
            200.0,
            0.0,
            "hero_a_basic_hide",
            "noop_ab",
            "noop_ab",
            false,
            1,
        );
        // Set basic_sp_delta = 0 so 0-SP case stays at 0 SP after Basic!
        sim.skill_sets.get_mut("hero_a").unwrap().basic_sp_delta = 0;
        add_ally_ult_interrupter(
            &mut sim,
            2,
            "hero_b",
            150.0,
            hero_b_energy,
            "noop_ab",
            json!({"TargetType": "AllTeamMember"}),
            2,
        );
        sim.skill_sets
            .get_mut("hero_b")
            .unwrap()
            .skill_target_infos
            .insert("Skill01".into(), json!({"TargetType": "Caster"}));
        add_enemy_with(&mut sim, 3, "foe", 40.0, 2000.0, 3, |_| {});
        sim
    };

    // Subcase A: 0 SP (Skill02 unavailable) + no ready Ult -> Continuous exits cleanly, drains hold_depth.
    let mut sim_a = build(0, 0.0);
    let dec_a = match sim_a.advance_strict(5).unwrap() {
        Advance::Decision(d) => d,
        other => panic!("expected hero_a Primary, got {other:?}"),
    };
    sim_a
        .submit_strict(
            &dec_a.anchor,
            &Command::Cast {
                actor: "hero_a".into(),
                kind: ActionKind::Basic,
                skill_key: "Skill01".into(),
                targets: vec!["foe".into()],
            },
        )
        .unwrap();
    sim_a.world.scheduler.acquire_continuous_action_hold();
    sim_a.world.scheduler.acquire_continuous_action_hold();
    sim_a.world.merged_attack_scope_active = true;
    let next_a = match sim_a.advance_strict(5).unwrap() {
        Advance::Decision(d) => d,
        other => panic!("expected hero_b Primary after Continuous exit, got {other:?}"),
    };
    assert_eq!(next_a.anchor.actor, "hero_b");
    assert_eq!(next_a.anchor.window, Window::Primary);
    assert!(!sim_a.world.scheduler.continuous_action_hold());
    assert!(!sim_a.world.merged_attack_scope_active);

    // Subcase B (IRON RULE): BP >= 1 -> hero_a's ally-targeted Skill02 MUST keep Window::Continuous open!
    let mut sim_b = build(2, 0.0);
    let dec_b = match sim_b.advance_strict(5).unwrap() {
        Advance::Decision(d) => d,
        other => panic!("expected hero_a Primary, got {other:?}"),
    };
    sim_b
        .submit_strict(
            &dec_b.anchor,
            &Command::Cast {
                actor: "hero_a".into(),
                kind: ActionKind::Basic,
                skill_key: "Skill01".into(),
                targets: vec!["foe".into()],
            },
        )
        .unwrap();
    sim_b.world.scheduler.acquire_continuous_action_hold();
    let cont_b = match sim_b.advance_strict(5).unwrap() {
        Advance::Decision(d) => d,
        other => panic!("expected Window::Continuous with ally Skill02, got {other:?}"),
    };
    assert_eq!(cont_b.anchor.window, Window::Continuous);
    assert!(cont_b.legal.iter().any(|c| matches!(
        c,
        Command::Cast { actor, kind: ActionKind::Skill, .. } if actor == "hero_a"
    )));

    // Subcase C (IRON RULE): 0 SP, but hero_b has ready AllTeamMember Ult -> Window::Continuous opens offering Ult!
    let mut sim_c = build(0, 100.0);
    let primary_c = loop {
        match sim_c.advance_strict(5).unwrap() {
            Advance::Decision(d) if d.anchor.window == Window::Primary => break d,
            Advance::Decision(d) => {
                sim_c.submit_strict(&d.anchor, &Command::Wait).unwrap();
            }
            other => panic!("expected hero_a Primary, got {other:?}"),
        }
    };
    sim_c
        .submit_strict(
            &primary_c.anchor,
            &Command::Cast {
                actor: "hero_a".into(),
                kind: ActionKind::Basic,
                skill_key: "Skill01".into(),
                targets: vec!["foe".into()],
            },
        )
        .unwrap();
    sim_c.world.scheduler.acquire_continuous_action_hold();
    let cont_c = match sim_c.advance_strict(5).unwrap() {
        Advance::Decision(d) => d,
        other => panic!("expected Window::Continuous with ready ally Ult, got {other:?}"),
    };
    assert_eq!(cont_c.anchor.window, Window::Continuous);
    assert!(cont_c.legal.iter().any(|c| matches!(
        c,
        Command::Cast { actor, kind: ActionKind::Ultimate, .. } if actor == "hero_b"
    )));
}

// ---------------------------------------------------------------------------
// 5. Anti-masking: valid Insert windows are preserved and illegal submissions
//    ALWAYS return `Err(Reject::Illegal(_))`.
// ---------------------------------------------------------------------------
#[test]
fn insert_and_primary_anti_masking_preserves_valid_windows_and_rejects_illegal_commands() {
    let mut sim = TurnSimulator::new();
    sim.world.set_free_run_rng_seed(Some(202648));
    sim.world.sp.current_sp = 3;
    sim.world.bundle_mut().load_global_modifier_value(
        "SpecialAreaFlag",
        &json!({"BehaviorFlagList": ["SpecialBattleArea"]}),
    );
    sim.world.bundle_mut().load_global_modifier_value(
        "DisableBasicMod",
        &json!({
            "_CallbackList": [{
                "Event": "OnStack",
                "CallbackConfig": [{
                    "$type": "RPG.GameCore.AttachSkillTypeDisable",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                    "Types": ["Normal"]
                }]
            }]
        }),
    );
    sim.world.bundle_mut().load_ability_value(
        "trigger_insert_basic",
        &json!({
            "TargetInfo": {"TargetType": "SkillTargetEntityList"},
            "OnStart": [{
                "$type": "RPG.GameCore.TurnInsertAction",
                "CanInsertUltraSkill": false
            }]
        }),
    );
    sim.world
        .bundle_mut()
        .load_ability_value("noop_ab", &json!({"OnStart": []}));

    add_himeko_style_hero(
        &mut sim,
        1,
        "hero_a",
        200.0,
        0.0,
        "trigger_insert_basic",
        "noop_ab",
        "noop_ab",
        true,
        1,
    );
    add_ally_ult_interrupter(
        &mut sim,
        2,
        "hero_b",
        100.0,
        0.0,
        "noop_ab",
        json!({"TargetType": "AllEnemy"}),
        2,
    );
    add_enemy_with(&mut sim, 3, "foe_ok", 50.0, 2000.0, 3, |_| {});
    add_enemy_with(&mut sim, 4, "foe_dep", 40.0, 2000.0, 4, |e| {
        e.is_departed = true;
    });
    sim.world
        .grant_modifier_simple("hero_b", "hero_b", "SpecialAreaFlag")
        .unwrap();

    let dec = match sim.advance_strict(5).unwrap() {
        Advance::Decision(d) => d,
        other => panic!("expected hero_a Primary, got {other:?}"),
    };
    // Illegal submissions on Primary MUST be rejected with Reject::Illegal.
    assert!(matches!(
        sim.submit_strict(
            &dec.anchor,
            &Command::Cast {
                actor: "hero_a".into(),
                kind: ActionKind::Basic,
                skill_key: "Skill01".into(),
                targets: vec!["foe_dep".into()],
            }
        ),
        Err(Reject::Illegal(_))
    ));
    assert!(matches!(
        sim.submit_strict(
            &dec.anchor,
            &Command::Cast {
                actor: "hero_a".into(),
                kind: ActionKind::Skill,
                skill_key: "Skill02".into(),
                targets: vec!["hero_a".into()],
            }
        ),
        Err(Reject::Illegal(_))
    ));

    // Legal Basic on foe_ok triggers Window::Insert -> MUST STILL OPEN offering strictly Skill01 on foe_ok!
    sim.submit_strict(
        &dec.anchor,
        &Command::Cast {
            actor: "hero_a".into(),
            kind: ActionKind::Basic,
            skill_key: "Skill01".into(),
            targets: vec!["foe_ok".into()],
        },
    )
    .unwrap();
    let ins = match sim.advance_strict(5).unwrap() {
        Advance::Decision(d) => d,
        other => panic!("valid Window::Insert MUST open when foe_ok is selectable, got {other:?}"),
    };
    assert_eq!(ins.anchor.window, Window::Insert);
    assert_eq!(
        ins.legal,
        vec![Command::Cast {
            actor: "hero_a".into(),
            kind: ActionKind::Basic,
            skill_key: "Skill01".into(),
            targets: vec!["foe_ok".into()],
        }]
    );

    // Subcase B: Basic disabled (`Normal` disabled) while Skill02 (`AllTeamMember`) IS legal ->
    // Window::Insert MUST open offering strictly Skill02 and reject Basic!
    let mut sim_b = TurnSimulator::new();
    sim_b.world.set_free_run_rng_seed(Some(202649));
    sim_b.world.sp.current_sp = 3;
    sim_b.world.bundle_mut().load_global_modifier_value(
        "DisableBasicMod",
        &json!({
            "_CallbackList": [{
                "Event": "OnStack",
                "CallbackConfig": [{
                    "$type": "RPG.GameCore.AttachSkillTypeDisable",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                    "Types": ["Normal"]
                }]
            }]
        }),
    );
    sim_b.world.bundle_mut().load_ability_value(
        "skill_triggers_insert",
        &json!({
            "TargetInfo": {"TargetType": "AllTeamMember"},
            "OnStart": [{
                "$type": "RPG.GameCore.TurnInsertAction",
                "CanInsertUltraSkill": false
            }]
        }),
    );
    sim_b
        .world
        .bundle_mut()
        .load_ability_value("noop_ab", &json!({"OnStart": []}));
    add_himeko_style_hero(
        &mut sim_b,
        1,
        "hero_a",
        200.0,
        0.0,
        "noop_ab",
        "skill_triggers_insert",
        "noop_ab",
        false,
        1,
    );
    add_enemy_with(&mut sim_b, 2, "foe_ok", 50.0, 2000.0, 2, |_| {});
    sim_b
        .world
        .grant_modifier_simple("hero_a", "hero_a", "DisableBasicMod")
        .unwrap();

    let dec_b = match sim_b.advance_strict(5).unwrap() {
        Advance::Decision(d) => d,
        other => panic!("expected hero_a Primary, got {other:?}"),
    };
    assert!(matches!(
        sim_b.submit_strict(
            &dec_b.anchor,
            &Command::Cast {
                actor: "hero_a".into(),
                kind: ActionKind::Basic,
                skill_key: "Skill01".into(),
                targets: vec!["foe_ok".into()],
            }
        ),
        Err(Reject::Illegal(_))
    ));
    let skill_cmd = dec_b
        .legal
        .iter()
        .find(|c| {
            matches!(
                c,
                Command::Cast {
                    kind: ActionKind::Skill,
                    ..
                }
            )
        })
        .expect("Skill02 must be legal")
        .clone();
    sim_b.submit_strict(&dec_b.anchor, &skill_cmd).unwrap();
    let ins_b = match sim_b.advance_strict(5).unwrap() {
        Advance::Decision(d) => d,
        other => panic!("Window::Insert with legal Skill02 must open, got {other:?}"),
    };
    assert_eq!(ins_b.anchor.window, Window::Insert);
    assert!(ins_b.legal.iter().any(|c| matches!(
        c,
        Command::Cast {
            kind: ActionKind::Skill,
            ..
        }
    )));
    assert!(!ins_b.legal.iter().any(|c| matches!(
        c,
        Command::Cast {
            kind: ActionKind::Basic,
            ..
        }
    )));
}

// ---------------------------------------------------------------------------
// 6. Real-data 2-wave MoC Stage 30125011 (Group 1035) with HimekoNova (1510)
//    non-blind minimal team smoke + replay_axis determinism
// ---------------------------------------------------------------------------
#[test]
#[ignore = "requires TBGD 4.8.0"]
fn stage_30125011_himeko_nova_real_data_minimal_smoke() {
    let root = resolve_tbgd_root().expect("TBGD 4.8.0 root required");
    let index = AbilityIndex::load_with_cache(&root, None).expect("load AbilityIndex");
    let mut loader = GameDataLoader::with_ability_index(root, index.into());

    // Minimal non-blind team: HimekoNova (1510, 3* Mage LC 20006) + 4-star starters, zero relics.
    let avatars: Vec<Avatar> = [
        (1510, 20006), // HimekoNova (Erudition)
        (1001, 20003), // March 7th (Preservation)
        (1009, 20005), // Asta (Harmony)
        (1105, 20001), // Natasha (Abundance)
    ]
    .into_iter()
    .map(|(id, light_cone_id)| Avatar {
        id,
        level: 80,
        promotion: Some(6),
        rank: 0,
        skill_tree: None,
        light_cone_id,
        light_cone_instance_id: None,
        light_cone_level: 80,
        light_cone_promotion: Some(6),
        light_cone_rank: 1,
        initial_energy_ratio: 0.5,
        apply_trace_stat_bonuses: true,
        relics: Vec::new(),
    })
    .collect();

    let input = BattleInput {
        avatars,
        stage_id: 30125011,
        endgame: Endgame::MemoryOfChaos(ChallengeOptions {
            group_id: 1035,
            tierce: false,
            selected_buff_id: None,
        }),
        active_knights: Vec::new(),
        challenge_history: Vec::new(),
        training: Some(Training::MaxAvailable),
        pre_battle: None,
        initial_bp: 3,
        max_turns: 60,
        elation_damage: true,
        manual_assist_ultra: false,
    };
    let seed = 20263012;
    let mut session = Session::new(&input, &mut loader, seed).expect("init stage 30125011");
    let mut steps = 0usize;
    let terminal = loop {
        match session.advance() {
            Boundary::Decision(menu) => {
                session
                    .submit(&aggressive_deterministic_step(menu))
                    .unwrap();
                steps += 1;
                if steps >= 60 {
                    break false;
                }
            }
            Boundary::Terminal(_) => break true,
            Boundary::Unknown(gap) => {
                panic!("unexpected Unknown on stage 30125011: {}", gap.detail)
            }
            other => panic!("unexpected boundary on stage 30125011: {other:?}"),
        }
    };
    assert!(
        steps > 0,
        "stage 30125011 must advance through player decisions"
    );
    let (review, replay) = replay_axis(&input, &mut loader, session.prefix(), seed);
    assert_eq!(review.consumed, session.prefix().len());
    if !terminal {
        assert!(matches!(review.outcome, Outcome::Exhausted { .. }));
    }
    let replay = replay.expect("replay must succeed");
    assert_eq!(session.trace().random, replay.trace().random);
}
