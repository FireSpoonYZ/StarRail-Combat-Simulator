//! Isolated acceptance tests for Cat 4B — Boss Unselectable-Enemy Lifecycle.
//!
//! Derived strictly from raw 4.8.0 game configs (`target/tbg-480`):
//! - `Config/ConfigAbility/Monster/Monster_W1_CocoliaP1_00_IF_02_Ability.json`
//!   (`Monster_W1_CocoliaP1_00_IF_02_Revive` `OnLimboWaitHeal`, `.AbilityList[18]`)
//! - `Config/ConfigAbility/Monster/Monster_W1_CocoliaP2_00_IF_Ability.json`
//!   (`.AbilityList[16]` `SetDieImmediately` + `ForceKill` on `CasterSummoner`)
//! - `Config/ConfigAbility/Monster/Monster_W3_FigureBoss_00_Ability.json`
//!   (`MMonster_W3_DollElite_Boss_Initiate`, `MMonster_W3_DollElite_Commnon_BossEnhance`,
//!    `MMonster_W3_DollElite_Commnon_DamageSplit`, `MMonster_W3_DollElite_Commnon_Phase2Break`)
//! - `Config/ConfigAbility/Monster/Monster_W2_Feixiao_00_Ability_IF.json` &
//!   `Config/ConfigAbility/Monster/Monster_W2_FeixiaoPart_00_Ability_IF.json`
//!   (`203302200 -> 2033022` summon, `AllDarkTeamUnselectable`/`AllUnselectable`
//!    stance transfer, `Monster_W2_Feixiao_00_Unselectable` add/remove lifecycle)
//! - `ExcelOutput/StageConfig.json` (`420392`, `420331`, `420104`, `30119111`)

use hsr_data::{dotnet_hash, AbilityIndex, GameDataLoader};
use hsr_kernel::{
    axis::{
        session::{replay_axis, Boundary, Outcome, Session, Step},
        Avatar, BattleInput, ChallengeOptions, Endgame, Training,
    },
    entity::{DeathState, Entity, EntityId},
    priority_table::ActionKind,
    simulator::{
        strict::{Advance, Command, Decision, Reject, Window},
        ActorSkillSet, TurnSimulator,
    },
    vm::{target_alias::ExecutionContext, world::SummonMonsterBlueprint},
};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::json;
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

fn minimal_non_blind_starter_team() -> Vec<Avatar> {
    // 4-star starter roster with matching-path 3-star light cones, zero relics.
    [
        (1001, 20003), // March 7th (Preservation)
        (1002, 20000), // Dan Heng (Hunt)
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
    .collect()
}

fn make_summon_blueprint(
    monster_id: i32,
    monster_template_id: i32,
    name: &str,
    max_hp: f64,
    speed: f64,
    max_toughness: f64,
    ability_list: Vec<String>,
    passive_start_abilities: Vec<String>,
) -> SummonMonsterBlueprint {
    SummonMonsterBlueprint {
        monster_id,
        monster_template_id,
        name: name.to_string(),
        rank: "BigBoss".to_string(),
        level: 80,
        max_hp,
        base_atk: 100.0,
        base_def: 200.0,
        base_speed: speed,
        max_toughness,
        initial_distance: 10000.0,
        initial_delay_ratio: 1.0,
        is_boss: true,
        weaknesses: vec!["Fire".to_string()],
        damage_res: FxHashMap::default(),
        debuff_resist: FxHashMap::default(),
        effect_res: 0.0,
        effect_hit_rate: 0.0,
        ability_list,
        passive_start_abilities,
        initial_dynamics: FxHashMap::default(),
        custom_value_tag_hashes: FxHashSet::default(),
        ai_spec_json: None,
        max_phase: 1,
        phase_max_hps: vec![max_hp],
        phase_max_toughnesses: vec![max_toughness],
        stance_count: 1,
        summon_ids: Vec::new(),
    }
}

fn add_attack_hero(
    sim: &mut TurnSimulator,
    id: u32,
    name: &str,
    atk: f64,
    basic_pct: f64,
    basic_stance: f64,
    skill_pct: f64,
    skill_stance: f64,
    spawn_seq: usize,
) {
    let mut hero = Entity::new(EntityId(id), name, 130.0, 5000.0, false);
    hero.avatar_id = 1002;
    hero.level = 80;
    hero.element = "Fire".to_string();
    hero.base_atk = atk;
    hero.base_white_atk = atk;
    hero.base_crit_rate = 0.0;
    hero.energy = 0.0;
    hero.max_energy = 120.0;

    let basic_ab = format!("{name}_basic");
    let skill_ab = format!("{name}_skill");
    let ult_ab = format!("{name}_ult");

    sim.world.bundle_mut().load_ability_value(
        &basic_ab,
        &json!({
            "TargetInfo": {"TargetType": "SkillTargetEntityList"},
            "OnStart": [{
                "$type": "RPG.GameCore.DamageByAttackProperty",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                "AttackProperty": {
                    "$type": "RPG.GameCore.AttackData",
                    "DamageType": {"DamageType": "Fire"},
                    "DamagePercentage": {"IsDynamic": false, "FixedValue": {"Value": basic_pct}},
                    "StanceValue": {"IsDynamic": false, "FixedValue": {"Value": basic_stance}},
                    "AttackType": "Normal"
                },
                "CanTriggerLastKill": true
            }]
        }),
    );
    sim.world.bundle_mut().load_ability_value(
        &skill_ab,
        &json!({
            "TargetInfo": {"TargetType": "SkillTargetEntityList"},
            "OnStart": [{
                "$type": "RPG.GameCore.DamageByAttackProperty",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                "AttackProperty": {
                    "$type": "RPG.GameCore.AttackData",
                    "DamageType": {"DamageType": "Fire"},
                    "DamagePercentage": {"IsDynamic": false, "FixedValue": {"Value": skill_pct}},
                    "StanceValue": {"IsDynamic": false, "FixedValue": {"Value": skill_stance}},
                    "AttackType": "BPSkill"
                },
                "CanTriggerLastKill": true
            }]
        }),
    );
    sim.world.bundle_mut().load_ability_value(
        &ult_ab,
        &json!({
            "TargetInfo": {"TargetType": "AllEnemy"},
            "OnStart": []
        }),
    );

    let mut skills = ActorSkillSet::ally(&basic_ab, &skill_ab, &ult_ab);
    skills
        .skill_target_infos
        .insert("Skill01".into(), json!({"TargetType": "EnemySelect"}));
    skills
        .skill_target_infos
        .insert("Skill02".into(), json!({"TargetType": "EnemySelect"}));
    skills
        .skill_target_infos
        .insert("Skill03".into(), json!({"TargetType": "AllEnemy"}));
    sim.add_entity(hero, skills);
    sim.set_entity_spawn_seq(name, spawn_seq);
}

fn load_die_listener_modifier(sim: &mut TurnSimulator, tracked: &[(i32, &str)]) {
    let mut tasks = vec![json!({
        "$type": "RPG.GameCore.PredicateTaskList",
        "Predicate": {
            "$type": "RPG.GameCore.ByTargetTeam",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
            "Team": "TeamDark"
        },
        "SuccessTaskList": [{
            "$type": "RPG.GameCore.SetDynamicValueByAddValue",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
            "Key": {"Value": "DieCount_AnyDark"},
            "AddValue": {"IsDynamic": false, "FixedValue": {"Value": 1}},
            "Min": {"IsDynamic": false, "FixedValue": {"Value": 0}},
            "Max": {"IsDynamic": false, "FixedValue": {"Value": 100}},
            "ContextScope": "TargetEntity"
        }]
    })];
    for (monster_id, key) in tracked {
        tasks.push(json!({
            "$type": "RPG.GameCore.PredicateTaskList",
            "Predicate": {
                "$type": "RPG.GameCore.ByCompareMonsterID",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                "TargetMonsterID": {"IsDynamic": false, "FixedValue": {"Value": monster_id}}
            },
            "SuccessTaskList": [{
                "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                "Key": {"Value": key},
                "AddValue": {"IsDynamic": false, "FixedValue": {"Value": 1}},
                "Min": {"IsDynamic": false, "FixedValue": {"Value": 0}},
                "Max": {"IsDynamic": false, "FixedValue": {"Value": 100}},
                "ContextScope": "TargetEntity"
            }]
        }));
    }
    sim.world.bundle_mut().load_global_modifier_value(
        "MTest_DieListener",
        &json!({
            "_CallbackList": [{
                "Event": "OnListenCharacterDie",
                "CallbackConfig": tasks
            }]
        }),
    );
}

fn die_counter(sim: &TurnSimulator, owner: &str, key: &str) -> i32 {
    sim.world
        .entity_dynamics
        .get_str(owner, dotnet_hash(key))
        .unwrap_or(0.0)
        .round() as i32
}

fn primary_basic_targets(menu: &Decision) -> Vec<String> {
    menu.legal
        .iter()
        .filter_map(|cmd| match cmd {
            Command::Cast {
                kind: ActionKind::Basic,
                targets,
                ..
            } => targets.first().cloned(),
            _ => None,
        })
        .collect()
}

fn has_any_living_dark_entity(sim: &TurnSimulator) -> bool {
    sim.world.entities.iter().any(|e| {
        e.is_enemy
            && !e.is_countdown
            && !e.is_battle_event
            && !e.is_stage_controller
            && !e.is_dummy
            && !e.removed_from_battle
            && e.is_alive_or_limbo()
    })
}

fn advance_to_primary_or_end(sim: &mut TurnSimulator, max_turns: usize) -> Advance {
    loop {
        match sim
            .advance_strict(max_turns)
            .expect("strict advance must not fail with missing legal action")
        {
            Advance::Decision(menu) => {
                if menu.anchor.window == Window::Primary {
                    assert!(
                        !menu.legal.is_empty(),
                        "Window::Primary opened with empty legal actions: {:?}",
                        menu.anchor
                    );
                    return Advance::Decision(menu);
                }
                let cmd = menu
                    .legal
                    .iter()
                    .find(|c| matches!(c, Command::Wait))
                    .or_else(|| menu.legal.iter().find(|c| matches!(c, Command::Confirm)))
                    .unwrap_or_else(|| &menu.legal[0])
                    .clone();
                sim.submit_strict(&menu.anchor, &cmd)
                    .expect("Wait/Confirm on non-Primary window must succeed");
            }
            other => return other,
        }
    }
}

// ---------------------------------------------------------------------------
// 1. Cat 4B — Cocolia + Gepard AS:
//    - OnLimboWaitHeal kills Gepard via ForceKill(ModifierOwnerEntityAllTeammate)
//      before RemoveEntityFromTeamFormation
//    - CocoliaP1 removes itself from formation & summons CocoliaP2
//    - CocoliaP2 executes SetDieImmediately(CasterSummoner) + ForceKill(CasterSummoner)
//      both on P2 death (Subcase A) and during P2 entry SkillPerform01 (Subcase B)
//    - Off-formation CocoliaP1 is confirmed DeathState::Dead with OnListenCharacterDie
//      dispatched, settling cleanly as Victory with zero `no legal Primary action`.
// ---------------------------------------------------------------------------
fn build_cocolia_fixture(kill_summoner_on_p2_entry: bool) -> TurnSimulator {
    let mut sim = TurnSimulator::new();
    sim.world.set_free_run_rng_seed(Some(2026421));

    add_attack_hero(&mut sim, 1, "hero", 4000.0, 2.0, 0.0, 2.0, 0.0, 1);
    load_die_listener_modifier(
        &mut sim,
        &[
            (100401401, "Die_CocoliaP1"),
            (100402601, "Die_Gepard"),
            (100401501, "Die_CocoliaP2"),
        ],
    );
    sim.world
        .grant_modifier_simple("hero", "hero", "MTest_DieListener")
        .unwrap();

    // CocoliaP1: 2-phase boss with Monster_W1_CocoliaP1_00_IF_02_Revive pattern.
    let mut cocolia_p1 = Entity::new(EntityId(10), "cocolia_p1", 50.0, 1000.0, true);
    cocolia_p1.monster_id = 100401401;
    cocolia_p1.monster_template_id = 1004014;
    cocolia_p1.monster_rank = "BigBoss".into();
    cocolia_p1.is_boss = true;
    cocolia_p1.max_phase = 2;
    cocolia_p1.monster_phase = 1;
    cocolia_p1.phase_max_hps = vec![1000.0, 1000.0];
    cocolia_p1.phase_max_toughnesses = vec![120.0, 120.0];
    cocolia_p1.max_toughness = 120.0;
    cocolia_p1.current_toughness = 120.0;
    sim.add_entity(cocolia_p1, ActorSkillSet::enemy(Vec::new()));
    sim.set_entity_spawn_seq("cocolia_p1", 2);

    // Gepard teammate.
    let mut gepard = Entity::new(EntityId(11), "gepard", 40.0, 2000.0, true);
    gepard.monster_id = 100402601;
    gepard.monster_template_id = 1004026;
    gepard.monster_rank = "BigBoss".into();
    gepard.is_boss = true;
    gepard.max_toughness = 120.0;
    gepard.current_toughness = 120.0;
    sim.add_entity(gepard, ActorSkillSet::enemy(Vec::new()));
    sim.set_entity_spawn_seq("gepard", 3);

    sim.world.bundle_mut().load_global_modifier_value(
        "Monster_W1_CocoliaP1_00_RL_Endurance",
        &json!({
            "BehaviorFlagList": ["Endurance"]
        }),
    );

    // Grounded in Monster_W1_CocoliaP1_00_IF_02_Ability.json:Monster_W1_CocoliaP1_00_IF_02_Revive
    sim.world.bundle_mut().load_global_modifier_value(
        "Monster_W1_CocoliaP1_00_IF_02_Revive",
        &json!({
            "_CallbackList": [{
                "Event": "OnLimboWaitHeal",
                "Priority": -90,
                "CallbackConfig": [{
                    "$type": "RPG.GameCore.PredicateTaskList",
                    "Predicate": {
                        "$type": "RPG.GameCore.ByCompareHP",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                        "CompareType": "LessEqual",
                        "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 0}}
                    },
                    "SuccessTaskList": [
                        {
                            "$type": "RPG.GameCore.ForceKill",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntityAllTeammate"}
                        },
                        {
                            "$type": "RPG.GameCore.PredicateTaskList",
                            "Predicate": {
                                "$type": "RPG.GameCore.ByCompareMonsterPhase",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                                "CompareType": "Equal",
                                "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                            },
                            "SuccessTaskList": [
                                {
                                    "$type": "RPG.GameCore.AddModifier",
                                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                                    "AliveOnly": false,
                                    "ModifierName": {"Value": "Monster_W1_CocoliaP1_00_RL_Endurance"}
                                },
                                {
                                    "$type": "RPG.GameCore.SetMonsterPhase",
                                    "SetMode": "Inc"
                                },
                                {
                                    "$type": "RPG.GameCore.TurnInsertAbility",
                                    "AbilityName": {"Value": "Monster_W1_CocoliaP1_IF_02_ChangePhase_Insert_Phase03"},
                                    "InsertAbilityPriority": "MonsterChangeState",
                                    "OwnerAliveState": "Mask_AliveOrLimbo",
                                    "TargetAliveState": "Mask_AliveOrLimbo",
                                    "CanRunOnUnselectableTarget": true
                                }
                            ]
                        }
                    ]
                }]
            }]
        }),
    );

    // Grounded in Monster_W1_CocoliaP2_00_IF_Ability.json:.AbilityList[16]
    sim.world.bundle_mut().load_ability_value(
        "Monster_W1_CocoliaP2_00_IF_SkillPerform01_Phase02",
        &json!({
            "TargetInfo": {"TargetType": "Caster"},
            "OnStart": [
                {
                    "$type": "RPG.GameCore.SetDieImmediately",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "CasterSummoner"}
                },
                {
                    "$type": "RPG.GameCore.ForceKill",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "CasterSummoner"}
                }
            ]
        }),
    );

    // Death-time summoner cleanup modifier for Subcase A (when P2 dies, kill off-formation P1).
    sim.world.bundle_mut().load_global_modifier_value(
        "MTest_CocoliaP2_KillSummonerOnDeath",
        &json!({
            "BehaviorFlagList": ["KeepOnDeathrattle"],
            "_CallbackList": [{
                "Event": "OnBeforeDying",
                "CallbackConfig": [
                    {
                        "$type": "RPG.GameCore.SetDieImmediately",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "CasterSummoner"}
                    },
                    {
                        "$type": "RPG.GameCore.ForceKill",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "CasterSummoner"}
                    }
                ]
            }]
        }),
    );

    sim.world.bundle_mut().load_ability_value(
        "CocoliaP2_Init",
        &json!({
            "TargetInfo": {"TargetType": "Caster"},
            "OnAdd": if kill_summoner_on_p2_entry {
                json!([])
            } else {
                json!([{
                    "$type": "RPG.GameCore.AddModifier",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                    "ModifierName": {"Value": "MTest_CocoliaP2_KillSummonerOnDeath"}
                }])
            }
        }),
    );

    // Grounded in Monster_W1_CocoliaP1_00_IF_02_Ability.json:.AbilityList[18]
    let mut change_phase_tasks = vec![
        json!({
            "$type": "RPG.GameCore.RemoveEntityFromTeamFormation",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"}
        }),
        json!({
            "$type": "RPG.GameCore.SummonMonster",
            "SummonMonsterDataList": [{
                "MonsterID": {"IsDynamic": false, "FixedValue": {"Value": 100401501}},
                "LocationType": "Last",
                "InitAnimStateName": "StandBy"
            }],
            "DelayRatio": {"IsDynamic": false, "FixedValue": {"Value": 0}}
        }),
    ];
    if kill_summoner_on_p2_entry {
        change_phase_tasks.push(json!({
            "$type": "RPG.GameCore.RemoveEntityFromTeamFormation",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "LastSummonMonsters"}
        }));
        change_phase_tasks.push(json!({
            "$type": "RPG.GameCore.TurnInsertAbility",
            "AbilityName": {"Value": "Monster_W1_CocoliaP2_00_IF_SkillPerform01_Phase02"},
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "LastSummonMonsters"},
            "InsertAbilityPriority": "MonsterChangeState",
            "CanRunOnUnselectableTarget": true
        }));
        change_phase_tasks.push(json!({
            "$type": "RPG.GameCore.AddEntityToTeamFormation",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "LastSummonMonsters"}
        }));
    }
    sim.world.bundle_mut().load_ability_value(
        "Monster_W1_CocoliaP1_IF_02_ChangePhase_Insert_Phase03",
        &json!({
            "TargetInfo": {"TargetType": "Caster"},
            "OnStart": change_phase_tasks
        }),
    );

    sim.world.summon_blueprints.insert(
        100401501,
        make_summon_blueprint(
            100401501,
            1004015,
            "cocolia_p2",
            1000.0,
            55.0,
            120.0,
            vec!["CocoliaP2_Init".into()],
            Vec::new(),
        ),
    );

    sim.world
        .grant_modifier_simple(
            "cocolia_p1",
            "cocolia_p1",
            "Monster_W1_CocoliaP1_00_IF_02_Revive",
        )
        .unwrap();
    sim
}

#[test]
fn cocolia_off_formation_summoner_force_killed_when_p2_dies() {
    // Subcase A: CocoliaP1 stays off-formation & alive during P2 fight, then P2 death
    // runs SetDieImmediately(CasterSummoner) + ForceKill(CasterSummoner).
    {
        let mut sim = build_cocolia_fixture(false);

        // Turn 1: hero kills CocoliaP1 (phase 1 -> limbo -> kills Gepard + summons CocoliaP2).
        let Advance::Decision(menu1) = advance_to_primary_or_end(&mut sim, 10) else {
            panic!("expected hero Primary decision at start of fight");
        };
        let mut t1 = primary_basic_targets(&menu1);
        t1.sort();
        assert_eq!(t1, vec!["cocolia_p1", "gepard"]);

        sim.submit_strict(
            &menu1.anchor,
            &Command::Cast {
                actor: "hero".into(),
                kind: ActionKind::Basic,
                skill_key: "Skill01".into(),
                targets: vec!["cocolia_p1".into()],
            },
        )
        .expect("attack on CocoliaP1 must succeed");

        // Turn 2: Gepard must already be dead via ModifierOwnerEntityAllTeammate on OnLimboWaitHeal;
        // CocoliaP1 must be off-formation & alive; only summoned CocoliaP2 is selectable.
        let Advance::Decision(menu2) = advance_to_primary_or_end(&mut sim, 10) else {
            panic!("expected hero Primary decision while CocoliaP2 is alive");
        };
        assert_eq!(
            sim.world.get_entity("gepard").unwrap().death_state(),
            DeathState::Dead,
            "Gepard teammate must be killed via ModifierOwnerEntityAllTeammate on OnLimboWaitHeal"
        );
        assert_eq!(
            die_counter(&sim, "hero", "Die_Gepard"),
            1,
            "OnListenCharacterDie must fire for Gepard"
        );

        let p1 = sim.world.get_entity("cocolia_p1").unwrap();
        assert!(
            p1.not_in_formation,
            "CocoliaP1 must be removed from team formation during phase change"
        );
        assert_eq!(
            p1.death_state(),
            DeathState::Alive,
            "Subcase A requires CocoliaP1 to remain alive off-formation until P2 dies"
        );

        let t2 = primary_basic_targets(&menu2);
        assert_eq!(
            t2.len(),
            1,
            "only summoned CocoliaP2 should be selectable, got {t2:?}"
        );
        let p2_name = t2[0].clone();
        assert_ne!(p2_name, "cocolia_p1");
        assert_ne!(p2_name, "gepard");
        assert_eq!(
            sim.world.get_entity(&p2_name).unwrap().monster_id,
            100401501
        );

        // Off-formation CocoliaP1 and dead Gepard must be rejected if targeted directly.
        for illegal in ["cocolia_p1", "gepard"] {
            assert!(matches!(
                sim.submit_strict(
                    &menu2.anchor,
                    &Command::Cast {
                        actor: "hero".into(),
                        kind: ActionKind::Basic,
                        skill_key: "Skill01".into(),
                        targets: vec![illegal.into()],
                    },
                ),
                Err(Reject::Illegal(_))
            ));
        }

        // Hero kills CocoliaP2 -> OnBeforeDying executes SetDieImmediately + ForceKill on CasterSummoner.
        sim.submit_strict(
            &menu2.anchor,
            &Command::Cast {
                actor: "hero".into(),
                kind: ActionKind::Basic,
                skill_key: "Skill01".into(),
                targets: vec![p2_name.clone()],
            },
        )
        .expect("lethal attack on CocoliaP2 must succeed");

        let end = advance_to_primary_or_end(&mut sim, 10);
        assert_eq!(
            end,
            Advance::SideEnded,
            "killing CocoliaP2 must kill off-formation CocoliaP1 and settle Victory cleanly"
        );
        assert_eq!(
            sim.world.get_entity(&p2_name).unwrap().death_state(),
            DeathState::Dead
        );
        let p1_after = sim.world.get_entity("cocolia_p1").unwrap();
        assert_eq!(
            p1_after.death_state(),
            DeathState::Dead,
            "off-formation summoner CocoliaP1 must be DeathState::Dead after P2 ForceKill"
        );
        assert!(
            p1_after.listen_die_dispatched,
            "CocoliaP1 must have OnListenCharacterDie dispatched"
        );
        assert_eq!(die_counter(&sim, "hero", "Die_CocoliaP1"), 1);
        assert_eq!(die_counter(&sim, "hero", "Die_CocoliaP2"), 1);
        assert!(
            !has_any_living_dark_entity(&sim),
            "no living enemy may remain after Victory"
        );
        assert_eq!(
            sim.world.get_entity("hero").unwrap().death_state(),
            DeathState::Alive
        );
    }

    // Subcase B: Exact raw-JSON timing — CocoliaP2 runs SkillPerform01_Phase02 on entry,
    // immediately executing SetDieImmediately(CasterSummoner) + ForceKill(CasterSummoner)
    // while CocoliaP1 is off-formation, then killing CocoliaP2 settles Victory cleanly.
    {
        let mut sim = build_cocolia_fixture(true);
        let Advance::Decision(menu1) = advance_to_primary_or_end(&mut sim, 10) else {
            panic!("expected initial Primary decision");
        };
        sim.submit_strict(
            &menu1.anchor,
            &Command::Cast {
                actor: "hero".into(),
                kind: ActionKind::Basic,
                skill_key: "Skill01".into(),
                targets: vec!["cocolia_p1".into()],
            },
        )
        .unwrap();

        let Advance::Decision(menu2) = advance_to_primary_or_end(&mut sim, 10) else {
            panic!("expected Primary decision against CocoliaP2");
        };
        assert_eq!(
            sim.world.get_entity("gepard").unwrap().death_state(),
            DeathState::Dead
        );
        let p1 = sim.world.get_entity("cocolia_p1").unwrap();
        assert_eq!(
            p1.death_state(),
            DeathState::Dead,
            "SkillPerform01_Phase02 must force-kill off-formation CocoliaP1 immediately on P2 entry"
        );
        assert!(p1.listen_die_dispatched);
        assert_eq!(die_counter(&sim, "hero", "Die_CocoliaP1"), 1);
        assert_eq!(die_counter(&sim, "hero", "Die_Gepard"), 1);

        let t2 = primary_basic_targets(&menu2);
        assert_eq!(t2.len(), 1);
        let p2_name = t2[0].clone();
        assert_eq!(
            sim.world.get_entity(&p2_name).unwrap().monster_id,
            100401501
        );

        sim.submit_strict(
            &menu2.anchor,
            &Command::Cast {
                actor: "hero".into(),
                kind: ActionKind::Basic,
                skill_key: "Skill01".into(),
                targets: vec![p2_name.clone()],
            },
        )
        .unwrap();
        assert_eq!(advance_to_primary_or_end(&mut sim, 10), Advance::SideEnded);
        assert_eq!(
            sim.world.get_entity(&p2_name).unwrap().death_state(),
            DeathState::Dead
        );
        assert_eq!(die_counter(&sim, "hero", "Die_CocoliaP2"), 1);
        assert!(!has_any_living_dark_entity(&sim));
    }
}

// ---------------------------------------------------------------------------
// 2. Cat 4B — FigureBoss (`30119111` / `3004012`):
//    - Hidden controller (`AttachEntityUnselectable` + `RemoveEntityFromTeamFormation`)
//      linked via `DefineHPSharedGroup` to 3 selectable puppets + `ForceKill(AllDarkTeam)`
//      on shared death + `OnBeingBreak -> TriggerStanceCountDown(AllDarkTeam)`.
//    - Anti-masking mid-fight check: while 1+ puppet is alive, battle MUST NOT prematurely
//      end (`Window::Primary` opens offering ONLY living selectable puppets, NEVER controller).
//    - Completion check: lethal `TriggerStanceCountDown` / damage on puppets propagates
//      via `DefineHPSharedGroup` to hidden controller -> controller dies & ForceKills all
//      puppets, settling Victory cleanly without stranding hidden controller alive.
// ---------------------------------------------------------------------------
fn build_figure_boss_fixture(
    shared_hp: f64,
    hero_atk: f64,
    basic_pct: f64,
    basic_stance: f64,
    lock_puppet_hp: bool,
    shared_only_monster_id: Option<i32>,
) -> TurnSimulator {
    let mut sim = TurnSimulator::new();
    sim.world.set_free_run_rng_seed(Some(2026301));

    add_attack_hero(
        &mut sim,
        1,
        "hero",
        hero_atk,
        basic_pct,
        basic_stance,
        basic_pct,
        basic_stance,
        1,
    );
    load_die_listener_modifier(
        &mut sim,
        &[
            (3004012, "Die_DollBoss"),
            (3004013, "Die_Puppet1"),
            (3004014, "Die_Puppet2"),
            (3004015, "Die_Puppet3"),
        ],
    );
    sim.world
        .grant_modifier_simple("hero", "hero", "MTest_DieListener")
        .unwrap();

    // Hidden controller (`doll_boss`).
    let mut boss = Entity::new(EntityId(10), "doll_boss", 20.0, shared_hp, true);
    boss.monster_id = 3004012;
    boss.monster_template_id = 3004012;
    boss.monster_rank = "BigBoss".into();
    boss.is_boss = true;
    boss.max_toughness = 120.0;
    boss.current_toughness = 120.0;
    sim.add_entity(boss, ActorSkillSet::enemy(Vec::new()));
    sim.set_entity_spawn_seq("doll_boss", 2);

    // Three selectable puppets linked to `doll_boss`.
    for (idx, (eid, name, mid)) in [
        (11, "puppet_1", 3004013),
        (12, "puppet_2", 3004014),
        (13, "puppet_3", 3004015),
    ]
    .into_iter()
    .enumerate()
    {
        let mut puppet = Entity::new(EntityId(eid), name, 40.0, shared_hp, true);
        puppet.monster_id = mid;
        puppet.monster_template_id = mid;
        puppet.monster_rank = "Elite".into();
        puppet.weaknesses = vec!["Fire".into()];
        puppet.max_toughness = 30.0;
        puppet.current_toughness = 30.0;
        sim.add_entity(puppet, ActorSkillSet::enemy(Vec::new()));
        sim.set_entity_spawn_seq(name, 3 + idx);
    }

    // Grounded in Monster_W3_FigureBoss_00_Ability.json:
    // MMonster_W3_DollElite_Commnon_BossEnhance
    sim.world.bundle_mut().load_global_modifier_value(
        "MMonster_W3_DollElite_Commnon_BossEnhance",
        &json!({
            "BehaviorFlagList": ["KeepOnDeathrattle"],
            "_CallbackList": [{
                "Event": "OnBeforeDying",
                "CallbackConfig": [{
                    "$type": "RPG.GameCore.ForceKill",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"}
                }]
            }]
        }),
    );

    // MMonster_W3_DollElite_Commnon_DamageSplit
    sim.world.bundle_mut().load_global_modifier_value(
        "MMonster_W3_DollElite_Commnon_DamageSplit",
        &json!({
            "BehaviorFlagList": ["RemoveWhenCasterDead"],
            "_CallbackList": [{
                "Event": "OnStack",
                "CallbackConfig": [{
                    "$type": "RPG.GameCore.LockHP",
                    "Threshold": {"IsDynamic": false, "FixedValue": {"Value": 0.001}}
                }]
            }]
        }),
    );

    // MMonster_W3_DollElite_Commnon_Phase2Break
    sim.world.bundle_mut().load_global_modifier_value(
        "MMonster_W3_DollElite_Commnon_Phase2Break",
        &json!({
            "_CallbackList": [{
                "Event": "OnBeingBreak",
                "CallbackConfig": [{
                    "$type": "RPG.GameCore.TriggerStanceCountDown",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
                    "IgnoreMuteBreak": true
                }]
            }]
        }),
    );

    // MMonster_W3_DollElite_Boss_Initiate
    let mut on_stack = vec![
        json!({"$type": "RPG.GameCore.AttachEntityUnselectable"}),
        json!({
            "$type": "RPG.GameCore.RemoveEntityFromTeamFormation",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"}
        }),
        json!({
            "$type": "RPG.GameCore.AddModifier",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
            "ModifierName": {"Value": "MMonster_W3_DollElite_Commnon_BossEnhance"}
        }),
    ];
    if lock_puppet_hp {
        on_stack.push(json!({
            "$type": "RPG.GameCore.AddModifier",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
            "ModifierName": {"Value": "MMonster_W3_DollElite_Commnon_DamageSplit"}
        }));
    }
    on_stack.push(json!({
        "$type": "RPG.GameCore.AddModifier",
        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
        "ModifierName": {"Value": "MMonster_W3_DollElite_Commnon_Phase2Break"}
    }));

    let enter_battle_retarget = if let Some(mid) = shared_only_monster_id {
        json!({
            "$type": "RPG.GameCore.RetargetList",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
            "Predicate": {
                "$type": "RPG.GameCore.ByCompareMonsterID",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                "TargetMonsterID": {"IsDynamic": false, "FixedValue": {"Value": mid}}
            },
            "TaskList": [{
                "$type": "RPG.GameCore.DefineHPSharedGroup",
                "MainTarget": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                "SubTargets": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntityList"}
            }]
        })
    } else {
        json!({
            "$type": "RPG.GameCore.RetargetList",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
            "TaskList": [{
                "$type": "RPG.GameCore.DefineHPSharedGroup",
                "MainTarget": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                "SubTargets": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntityList"}
            }]
        })
    };

    sim.world.bundle_mut().load_global_modifier_value(
        "MMonster_W3_DollElite_Boss_Initiate",
        &json!({
            "BehaviorFlagList": ["MuteSpeed", "ImmuneDebuff"],
            "_CallbackList": [
                {
                    "Event": "OnDestroy",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.ClearHPSharedGroup",
                        "MainTarget": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"}
                    }]
                },
                {
                    "Event": "OnStack",
                    "CallbackConfig": on_stack
                },
                {
                    "Event": "OnEnterBattle",
                    "CallbackConfig": [enter_battle_retarget]
                }
            ]
        }),
    );

    sim.world
        .grant_modifier_simple(
            "doll_boss",
            "doll_boss",
            "MMonster_W3_DollElite_Boss_Initiate",
        )
        .unwrap();

    // Dispatch OnEnterBattle to bind DefineHPSharedGroup across all 3 puppets.
    let mut enter_ctx = ExecutionContext::new("doll_boss", "OnEnterBattle");
    sim.world
        .dispatch_event("OnEnterBattle", Some("doll_boss"), &mut enter_ctx)
        .unwrap();

    sim
}

#[test]
fn figure_boss_hidden_controller_stays_alive_with_puppets_and_dies_with_all_puppets() {
    // Subcase A: Full FigureBoss shared-HP & TriggerStanceCountDown flow.
    // Mid-fight anti-masking check -> battle MUST stay alive while puppets live & controller
    // is unselectable/off-formation; then lethal TriggerStanceCountDown / damage propagates
    // via DefineHPSharedGroup to hidden controller -> settles Victory cleanly.
    {
        // High enough HP that Turn 1 break + TriggerStanceCountDown leaves shared HP > 0.
        let mut sim = build_figure_boss_fixture(25_000.0, 500.0, 1.0, 30.0, true, None);

        let boss = sim.world.get_entity("doll_boss").unwrap();
        assert!(boss.is_unselectable);
        assert!(boss.not_in_formation);
        assert_eq!(boss.death_state(), DeathState::Alive);

        // Turn 1: MUST NOT prematurely end; Window::Primary offers ONLY the 3 puppets.
        let Advance::Decision(menu1) = advance_to_primary_or_end(&mut sim, 10) else {
            panic!("FigureBoss battle must NOT prematurely end while 3 puppets are alive");
        };
        let mut targets1 = primary_basic_targets(&menu1);
        targets1.sort();
        assert_eq!(targets1, vec!["puppet_1", "puppet_2", "puppet_3"]);

        // Hidden controller MUST be rejected if targeted directly.
        assert!(matches!(
            sim.submit_strict(
                &menu1.anchor,
                &Command::Cast {
                    actor: "hero".into(),
                    kind: ActionKind::Basic,
                    skill_key: "Skill01".into(),
                    targets: vec!["doll_boss".into()],
                },
            ),
            Err(Reject::Illegal(_))
        ));

        // Break puppet_1 -> OnBeingBreak fires TriggerStanceCountDown(AllDarkTeam, IgnoreMuteBreak: true),
        // breaking puppet_2 & puppet_3 and propagating break damage to doll_boss via DefineHPSharedGroup.
        sim.submit_strict(
            &menu1.anchor,
            &Command::Cast {
                actor: "hero".into(),
                kind: ActionKind::Basic,
                skill_key: "Skill01".into(),
                targets: vec!["puppet_1".into()],
            },
        )
        .unwrap();

        let Advance::Decision(menu2) = advance_to_primary_or_end(&mut sim, 10) else {
            panic!("battle must remain alive while shared HP > 0 and puppets live");
        };
        let boss_mid = sim.world.get_entity("doll_boss").unwrap();
        assert!(
            boss_mid.current_hp < 25_000.0 && boss_mid.current_hp > 0.0,
            "shared HP must drop from damage + TriggerStanceCountDown yet remain > 0, got {}",
            boss_mid.current_hp
        );
        assert!(sim.world.get_entity("puppet_1").unwrap().is_broken);
        assert!(
            sim.world.get_entity("puppet_2").unwrap().is_broken
                && sim.world.get_entity("puppet_3").unwrap().is_broken,
            "TriggerStanceCountDown(AllDarkTeam) must break all puppets"
        );
        let mut targets2 = primary_basic_targets(&menu2);
        targets2.sort();
        assert_eq!(targets2, vec!["puppet_1", "puppet_2", "puppet_3"]);
        assert!(has_any_living_dark_entity(&sim));

        // Lower shared HP so the next direct attack finishes doll_boss via DefineHPSharedGroup.
        sim.world.get_entity_mut("doll_boss").unwrap().current_hp = 50.0;
        sim.world.sync_hp_shared_subtargets("doll_boss");

        sim.submit_strict(
            &menu2.anchor,
            &Command::Cast {
                actor: "hero".into(),
                kind: ActionKind::Basic,
                skill_key: "Skill01".into(),
                targets: vec!["puppet_1".into()],
            },
        )
        .unwrap();

        assert_eq!(
            advance_to_primary_or_end(&mut sim, 10),
            Advance::SideEnded,
            "depleting shared HP on puppet must kill hidden controller and ForceKill all puppets"
        );
        for name in ["doll_boss", "puppet_1", "puppet_2", "puppet_3"] {
            assert_eq!(
                sim.world.get_entity(name).unwrap().death_state(),
                DeathState::Dead,
                "{name} must be DeathState::Dead at Victory"
            );
        }
        assert!(!has_any_living_dark_entity(&sim));
        assert_eq!(die_counter(&sim, "hero", "Die_DollBoss"), 1);
    }

    // Subcase B: Lethal TriggerStanceCountDown (break damage alone finishing the shared HP pool)
    // propagates through DefineHPSharedGroup to kill hidden doll_boss & all puppets cleanly.
    {
        // Weak direct hit (basic_pct = 0.01) + lethal TriggerStanceCountDown break damage (3x break
        // across puppet_1/2/3 far exceeds 1500 shared HP).
        let mut sim = build_figure_boss_fixture(1500.0, 200.0, 0.01, 30.0, true, None);
        let Advance::Decision(menu) = advance_to_primary_or_end(&mut sim, 10) else {
            panic!("expected Primary decision before lethal TriggerStanceCountDown");
        };
        sim.submit_strict(
            &menu.anchor,
            &Command::Cast {
                actor: "hero".into(),
                kind: ActionKind::Basic,
                skill_key: "Skill01".into(),
                targets: vec!["puppet_1".into()],
            },
        )
        .unwrap();

        assert_eq!(
            advance_to_primary_or_end(&mut sim, 10),
            Advance::SideEnded,
            "lethal TriggerStanceCountDown break damage propagating via DefineHPSharedGroup must settle Victory cleanly"
        );
        for name in ["doll_boss", "puppet_1", "puppet_2", "puppet_3"] {
            assert_eq!(
                sim.world.get_entity(name).unwrap().death_state(),
                DeathState::Dead,
                "{name} must be dead after lethal TriggerStanceCountDown"
            );
        }
        assert!(!has_any_living_dark_entity(&sim));
    }

    // Subcase C (Anti-masking): Killing 2 of 3 puppets while 1 puppet survives MUST keep the
    // battle alive (offering strictly the 1 surviving puppet, never hidden controller), and
    // killing the final puppet MUST kill the hidden controller via DefineHPSharedGroup -> Victory.
    {
        let mut sim = build_figure_boss_fixture(25_000.0, 2000.0, 1.0, 0.0, false, Some(3004015));
        sim.world.get_entity_mut("puppet_1").unwrap().current_hp = 100.0;
        sim.world.get_entity_mut("puppet_2").unwrap().current_hp = 100.0;

        for victim in ["puppet_1", "puppet_2"] {
            let Advance::Decision(m) = advance_to_primary_or_end(&mut sim, 10) else {
                panic!("battle must stay alive while puppets survive (before killing {victim})");
            };
            let targets = primary_basic_targets(&m);
            assert!(
                !targets.contains(&"doll_boss".to_string()),
                "hidden controller must never be selectable"
            );
            assert!(targets.contains(&victim.to_string()));
            sim.submit_strict(
                &m.anchor,
                &Command::Cast {
                    actor: "hero".into(),
                    kind: ActionKind::Basic,
                    skill_key: "Skill01".into(),
                    targets: vec![victim.into()],
                },
            )
            .unwrap();
            assert_eq!(
                sim.world.get_entity(victim).unwrap().death_state(),
                DeathState::Dead
            );
        }

        // Only puppet_3 and hidden doll_boss remain -> battle MUST stay alive, offering ONLY puppet_3!
        let Advance::Decision(m3) = advance_to_primary_or_end(&mut sim, 10) else {
            panic!("battle must NOT prematurely end while 1 puppet + hidden controller remain");
        };
        assert_eq!(
            primary_basic_targets(&m3),
            vec!["puppet_3"],
            "only the single surviving puppet must be selectable, never hidden doll_boss"
        );
        assert!(has_any_living_dark_entity(&sim));

        // Lower shared HP so killing puppet_3 finishes doll_boss via DefineHPSharedGroup.
        sim.world.get_entity_mut("doll_boss").unwrap().current_hp = 50.0;
        sim.world.sync_hp_shared_subtargets("doll_boss");

        sim.submit_strict(
            &m3.anchor,
            &Command::Cast {
                actor: "hero".into(),
                kind: ActionKind::Basic,
                skill_key: "Skill01".into(),
                targets: vec!["puppet_3".into()],
            },
        )
        .unwrap();
        assert_eq!(
            advance_to_primary_or_end(&mut sim, 10),
            Advance::SideEnded,
            "killing final linked puppet must kill hidden controller and settle Victory cleanly"
        );
        assert_eq!(
            sim.world.get_entity("doll_boss").unwrap().death_state(),
            DeathState::Dead
        );
        assert_eq!(
            sim.world.get_entity("puppet_3").unwrap().death_state(),
            DeathState::Dead
        );
        assert!(!has_any_living_dark_entity(&sim));
    }
}

// ---------------------------------------------------------------------------
// 3. Cat 4B — Feixiao AS (`420392` / `203501202` + `2033022`):
//    - Synthetic `*00` summon `203302200 -> 2033022` (FeixiaoPart unselectable)
//    - Stance transfer via `AllDarkTeamUnselectable` (exact `Monster_W2_FeixiaoPart_00_IF`
//      GlobalTargetAlias) AND `AllUnselectable` breaks unselectable `2033022` part
//    - `FeixiaoPart`'s `OnBeingBreak` removes `Monster_W2_Feixiao_00_Unselectable` from
//      `CasterSummoner` -> `OnDestroy` runs `AddEntityToTeamFormation` on Feixiao boss
//    - Across the entire fight, ZERO player `Window::Primary` ever sees
//      `has_living_side(true)` with 0 selectable enemies.
// ---------------------------------------------------------------------------
fn run_feixiao_part_transition_case(stance_transfer_alias: &str) {
    let mut sim = TurnSimulator::new();
    sim.world.set_free_run_rng_seed(Some(2026423));

    add_attack_hero(&mut sim, 1, "hero", 2000.0, 0.5, 30.0, 3.0, 30.0, 1);

    // Feixiao boss (`203501202`) + selectable head part (`2032042`).
    let mut feixiao = Entity::new(EntityId(10), "feixiao_boss", 40.0, 2000.0, true);
    feixiao.monster_id = 203501202;
    feixiao.monster_template_id = 2035012;
    feixiao.monster_rank = "BigBoss".into();
    feixiao.is_boss = true;
    feixiao.weaknesses = vec!["Fire".into()];
    feixiao.max_toughness = 90.0;
    feixiao.current_toughness = 90.0;
    sim.add_entity(feixiao, ActorSkillSet::enemy(Vec::new()));
    sim.set_entity_spawn_seq("feixiao_boss", 2);

    let mut head = Entity::new(EntityId(11), "feixiao_head", 35.0, 800.0, true);
    head.monster_id = 2032042;
    head.monster_template_id = 203204;
    head.monster_rank = "Elite".into();
    head.weaknesses = vec!["Fire".into()];
    head.max_toughness = 30.0;
    head.current_toughness = 30.0;
    sim.add_entity(head, ActorSkillSet::enemy(Vec::new()));
    sim.set_entity_spawn_seq("feixiao_head", 3);

    // GlobalTargetAlias grounded in Monster_W2_Feixiao_00_Ability_IF.json:GlobalTargetAlias
    let alias_spec = if stance_transfer_alias == "AllDarkTeamUnselectable" {
        json!({
            "$type": "RPG.GameCore.TargetSequence",
            "Sequence": [
                {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeamUnselectable"},
                {
                    "$type": "RPG.GameCore.TargetFilter",
                    "Predicate": {
                        "$type": "RPG.GameCore.ByIsContainModifier",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                        "ModifierName": {"Value": "Monster_W2_FeixiaoPart_00_Unselectable"}
                    }
                }
            ]
        })
    } else {
        json!({
            "$type": "RPG.GameCore.TargetSequence",
            "Sequence": [
                {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllUnselectable"},
                {
                    "$type": "RPG.GameCore.TargetFilter",
                    "Predicate": {
                        "$type": "RPG.GameCore.ByAnd",
                        "PredicateList": [
                            {
                                "$type": "RPG.GameCore.ByTargetTeam",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                                "Team": "TeamDark"
                            },
                            {
                                "$type": "RPG.GameCore.ByIsContainModifier",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                                "ModifierName": {"Value": "Monster_W2_FeixiaoPart_00_Unselectable"}
                            }
                        ]
                    }
                }
            ]
        })
    };
    sim.world
        .bundle_mut()
        .load_global_target_alias_value("Monster_W2_FeixiaoPart_00_IF", &alias_spec);

    // Grounded in Monster_W2_Feixiao_00_Ability.json:Monster_W2_Feixiao_00_Unselectable
    sim.world.bundle_mut().load_global_modifier_value(
        "Monster_W2_Feixiao_00_Unselectable",
        &json!({
            "_CallbackList": [
                {
                    "Event": "OnCreate",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.RemoveEntityFromTeamFormation",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"}
                    }]
                },
                {
                    "Event": "OnDestroy",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.AddEntityToTeamFormation",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"}
                    }]
                }
            ]
        }),
    );

    // Grounded in Monster_W2_FeixiaoPart_00_Ability.json:Monster_W2_FeixiaoPart_00_Unselectable
    sim.world.bundle_mut().load_global_modifier_value(
        "Monster_W2_FeixiaoPart_00_Unselectable",
        &json!({
            "BehaviorFlagList": ["Stealth", "Endurance"],
            "_CallbackList": [{
                "Event": "OnCreate",
                "CallbackConfig": [{"$type": "RPG.GameCore.AttachEntityUnselectable"}]
            }]
        }),
    );

    // Grounded in Monster_W2_FeixiaoPart_00_Ability_IF.json:Monster_W2_FeixiaoPart_00_IF_Status
    sim.world.bundle_mut().load_global_modifier_value(
        "Monster_W2_FeixiaoPart_00_IF_Status",
        &json!({
            "_CallbackList": [{
                "Event": "OnBeingBreak",
                "CallbackConfig": [{
                    "$type": "RPG.GameCore.RemoveModifier",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "CasterSummoner"},
                    "ModifierName": {"Value": "Monster_W2_Feixiao_00_Unselectable"}
                }]
            }]
        }),
    );

    // Grounded in Monster_W2_Feixiao_00_Ability_IF.json:Monster_W2_Feixiao_00_IF_Status
    sim.world.bundle_mut().load_global_modifier_value(
        "Monster_W2_Feixiao_00_IF_Status",
        &json!({
            "BehaviorFlagList": ["KeepOnDeathrattle"],
            "_CallbackList": [
                {
                    "Event": "OnListenBreak",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.PredicateTaskList",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByAnd",
                            "PredicateList": [
                                {
                                    "$type": "RPG.GameCore.ByTargetTeam",
                                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                                    "Team": "TeamDark"
                                },
                                {
                                    "$type": "RPG.GameCore.ByCompareTarget",
                                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                                    "CompareType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Monster_W2_FeixiaoPart_00_IF"},
                                    "Inverse": true
                                }
                            ]
                        },
                        "SuccessTaskList": [{
                            "$type": "RPG.GameCore.DamageStance",
                            "StanceDamageType": {
                                "SourceType": "ReadTargetType",
                                "ReadTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"}
                            },
                            "AttackerTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                            "DefenderTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Monster_W2_FeixiaoPart_00_IF"},
                            "StanceValue": {"IsDynamic": false, "FixedValue": {"Value": 60}},
                            "ForceStanceDamage": true,
                            "IgnoreMuteBreak": true,
                            "TriggerCountDown": true
                        }]
                    }]
                },
                {
                    "Event": "OnBeforeDying",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.ForceKill",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeamWithAllDarkTeamUnselectable"}
                    }]
                }
            ]
        }),
    );

    // FeixiaoPart init ability (`2033022`).
    sim.world.bundle_mut().load_ability_value(
        "Monster_W2_FeixiaoPart_00_IF_PassiveSkillInitiate",
        &json!({
            "TargetInfo": {"TargetType": "Caster"},
            "OnAdd": [
                {
                    "$type": "RPG.GameCore.AddModifier",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                    "ModifierName": {"Value": "Monster_W2_FeixiaoPart_00_Unselectable"}
                },
                {
                    "$type": "RPG.GameCore.AddModifier",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                    "ModifierName": {"Value": "Monster_W2_FeixiaoPart_00_IF_Status"}
                }
            ]
        }),
    );

    // Register blueprint strictly under `2033022` (NOT `203302200`) to test `*00` fallback resolution!
    sim.world.summon_blueprints.insert(
        2033022,
        make_summon_blueprint(
            2033022,
            2033022,
            "feixiao_part",
            2000.0,
            10.0,
            30.0,
            vec!["Monster_W2_FeixiaoPart_00_IF_PassiveSkillInitiate".into()],
            Vec::new(),
        ),
    );

    // Feixiao boss init ability: summons `203302200` (must resolve to `2033022`),
    // attaches status + Monster_W2_Feixiao_00_Unselectable (entering off-formation phase).
    sim.world.bundle_mut().load_ability_value(
        "Monster_W2_Feixiao_00_IF_Passive01",
        &json!({
            "TargetInfo": {"TargetType": "Caster"},
            "OnStart": [
                {
                    "$type": "RPG.GameCore.SummonMonster",
                    "SummonMonsterDataList": [{
                        "MonsterID": {"IsDynamic": false, "FixedValue": {"Value": 203302200}},
                        "LocationType": "BeforeCaster",
                        "InitAnimStateName": "ChangePhaseEnd"
                    }]
                },
                {
                    "$type": "RPG.GameCore.AddModifier",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                    "ModifierName": {"Value": "Monster_W2_Feixiao_00_IF_Status"}
                },
                {
                    "$type": "RPG.GameCore.AddModifier",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                    "ModifierName": {"Value": "Monster_W2_Feixiao_00_Unselectable"}
                }
            ]
        }),
    );

    let init_ctx = ExecutionContext::new("feixiao_boss", "Monster_W2_Feixiao_00_IF_Passive01");
    sim.world
        .execute_ability("Monster_W2_Feixiao_00_IF_Passive01", init_ctx, "OnStart")
        .expect("Feixiao init with 203302200 -> 2033022 summon must succeed");

    // Verify `*00` summon spawned `2033022` as unselectable & linked to `feixiao_boss`.
    let part_name = sim
        .world
        .entities
        .iter()
        .find(|e| e.monster_template_id == 2033022)
        .expect("SummonMonster(203302200) must resolve and spawn blueprint 2033022")
        .name
        .clone();
    assert!(
        sim.world.get_entity(&part_name).unwrap().is_unselectable,
        "summoned FeixiaoPart must be unselectable"
    );
    assert!(
        sim.world
            .get_entity("feixiao_boss")
            .unwrap()
            .not_in_formation,
        "Feixiao boss must be off-formation while Monster_W2_Feixiao_00_Unselectable is active"
    );

    // Turn 1: While Feixiao boss is off-formation and FeixiaoPart is unselectable,
    // Window::Primary offers strictly `feixiao_head` (non-empty selectable enemy board).
    let Advance::Decision(menu1) = advance_to_primary_or_end(&mut sim, 10) else {
        panic!("alias={stance_transfer_alias}: expected Turn 1 Primary decision");
    };
    assert_eq!(
        primary_basic_targets(&menu1),
        vec!["feixiao_head"],
        "alias={stance_transfer_alias}: only selectable head part should be targetable while boss is off-formation"
    );
    for illegal in ["feixiao_boss", part_name.as_str()] {
        assert!(matches!(
            sim.submit_strict(
                &menu1.anchor,
                &Command::Cast {
                    actor: "hero".into(),
                    kind: ActionKind::Basic,
                    skill_key: "Skill01".into(),
                    targets: vec![illegal.into()],
                },
            ),
            Err(Reject::Illegal(_))
        ));
    }

    // Hero uses Basic on `feixiao_head` -> breaks (and kills) `feixiao_head` ->
    // OnListenBreak transfers stance damage via `AllDarkTeamUnselectable`/`AllUnselectable`
    // to unselectable `2033022` -> breaks `2033022` -> clears `Monster_W2_Feixiao_00_Unselectable`
    // -> restores `feixiao_boss` to formation & selectability!
    sim.submit_strict(
        &menu1.anchor,
        &Command::Cast {
            actor: "hero".into(),
            kind: ActionKind::Skill,
            skill_key: "Skill02".into(),
            targets: vec!["feixiao_head".into()],
        },
    )
    .unwrap();

    // Turn 2: `feixiao_head` is dead, `2033022` is broken & still unselectable, and
    // `feixiao_boss` MUST have returned to formation so Window::Primary is NOT stranded!
    let Advance::Decision(menu2) = advance_to_primary_or_end(&mut sim, 10) else {
        panic!(
            "alias={stance_transfer_alias}: expected Turn 2 Primary decision with restored feixiao_boss"
        );
    };
    assert!(
        sim.world.get_entity(&part_name).unwrap().is_broken,
        "alias={stance_transfer_alias}: stance transfer must break unselectable FeixiaoPart"
    );
    assert!(
        !sim.world.modifier_engine.has_modifier(
            "feixiao_boss",
            "Monster_W2_Feixiao_00_Unselectable",
            None
        ),
        "alias={stance_transfer_alias}: FeixiaoPart OnBeingBreak must remove Monster_W2_Feixiao_00_Unselectable"
    );
    assert!(
        !sim.world
            .get_entity("feixiao_boss")
            .unwrap()
            .not_in_formation,
        "alias={stance_transfer_alias}: removing Monster_W2_Feixiao_00_Unselectable must restore Feixiao to formation"
    );
    assert_eq!(
        primary_basic_targets(&menu2),
        vec!["feixiao_boss"],
        "alias={stance_transfer_alias}: restored feixiao_boss must be selectable at Turn 2 Primary"
    );

    // Finish off `feixiao_boss` -> OnBeforeDying ForceKills unselectable `2033022` too -> Victory!
    let mut safety = 0usize;
    let mut cur_menu = menu2;
    let end = loop {
        assert!(
            safety < 10,
            "alias={stance_transfer_alias}: failed to kill feixiao_boss within 10 turns"
        );
        safety += 1;
        let targets = primary_basic_targets(&cur_menu);
        assert!(
            !targets.is_empty(),
            "alias={stance_transfer_alias}: Primary menu must never have 0 selectable enemies while enemies live"
        );
        sim.submit_strict(
            &cur_menu.anchor,
            &Command::Cast {
                actor: "hero".into(),
                kind: ActionKind::Skill,
                skill_key: "Skill02".into(),
                targets: vec![targets[0].clone()],
            },
        )
        .unwrap();
        match advance_to_primary_or_end(&mut sim, 15) {
            Advance::Decision(next) => cur_menu = next,
            other => break other,
        }
    };
    assert_eq!(
        end,
        Advance::SideEnded,
        "alias={stance_transfer_alias}: killing feixiao_boss must settle cleanly as Victory"
    );
    assert_eq!(
        sim.world.get_entity("feixiao_boss").unwrap().death_state(),
        DeathState::Dead
    );
    assert_eq!(
        sim.world.get_entity(&part_name).unwrap().death_state(),
        DeathState::Dead
    );
    assert!(!has_any_living_dark_entity(&sim));
}

#[test]
fn feixiao_part_transitions_never_strand_all_dark_entities_unselectable() {
    run_feixiao_part_transition_case("AllDarkTeamUnselectable");
    run_feixiao_part_transition_case("AllUnselectable");
}

// ---------------------------------------------------------------------------
// 4-6. Real-data minimal non-blind smokes (`#[ignore = "requires TBGD 4.8.0"]`)
//      4-star starter team [1001, 1002, 1009, 1105], zero relics, Training::MaxAvailable,
//      fresh non-blind seeds, verifying zero `no legal Primary/Confirm/Insert action`
//      and bit-for-bit `replay_axis` parity.
// ---------------------------------------------------------------------------
fn deterministic_smoke_step(menu: Decision) -> Step {
    // Deterministic offensive starter policy:
    // - Confirm mandatory prompts immediately
    // - Cast ready Ultimates during Ult windows to push boss phase transitions / breaks
    // - On Primary/Insert, prefer Skill on Dan Heng (UID_1002) & Asta (UID_1009), else Basic
    // - Fall back to Wait or first legal command
    let command = if let Some(cmd) = menu.legal.iter().find(|c| matches!(c, Command::Confirm)) {
        cmd.clone()
    } else if menu.anchor.window != Window::Primary && menu.anchor.window != Window::Insert {
        menu.legal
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
            .or_else(|| menu.legal.iter().find(|c| matches!(c, Command::Wait)))
            .unwrap_or_else(|| &menu.legal[0])
            .clone()
    } else {
        let prefer_skill = matches!(menu.anchor.actor.as_str(), "UID_1002" | "UID_1009");
        if prefer_skill {
            menu.legal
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
                .unwrap_or_else(|| &menu.legal[0])
                .clone()
        } else {
            menu.legal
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
                .unwrap_or_else(|| &menu.legal[0])
                .clone()
        }
    };
    Step {
        anchor: menu.anchor,
        command,
    }
}

fn run_real_data_stage_smoke(
    loader: &mut GameDataLoader,
    stage_id: i64,
    endgame: Endgame,
    seed: u64,
    max_turns: usize,
    max_steps: usize,
    require_primary_window: bool,
) {
    let input = BattleInput {
        avatars: minimal_non_blind_starter_team(),
        stage_id,
        endgame,
        active_knights: Vec::new(),
        challenge_history: Vec::new(),
        training: Some(Training::MaxAvailable),
        pre_battle: None,
        initial_bp: 3,
        max_turns,
        elation_damage: true,
        manual_assist_ultra: false,
    };

    let mut session = Session::new(&input, loader, seed)
        .unwrap_or_else(|e| panic!("init stage {stage_id}: {e:?}"));
    let mut steps = 0usize;
    let mut primary_windows = 0usize;
    let terminal = loop {
        match session.advance() {
            Boundary::Decision(menu) => {
                if menu.anchor.window == Window::Primary {
                    assert!(
                        !menu.legal.is_empty(),
                        "stage {stage_id}: empty Window::Primary legal list at {:?}",
                        menu.anchor
                    );
                    primary_windows += 1;
                }
                let step = deterministic_smoke_step(menu);
                session
                    .submit(&step)
                    .unwrap_or_else(|e| panic!("stage {stage_id} submit failed: {e:?}"));
                steps += 1;
                if steps >= max_steps {
                    break None;
                }
            }
            Boundary::Terminal(score) => break Some(score),
            Boundary::Unknown(gap) => {
                panic!(
                    "stage {stage_id} seed {seed}: unexpected Unknown after {steps} steps: {}",
                    gap.detail
                );
            }
            other => {
                panic!(
                    "stage {stage_id} seed {seed}: unexpected boundary after {steps} steps: {other:?}"
                );
            }
        }
    };

    let snapshot = session.snapshot();
    eprintln!(
        "stage {stage_id} seed {seed}: steps={steps} primary_windows={primary_windows} wave={} turn={} av={:.2} terminal={terminal:?}",
        snapshot.wave, snapshot.turn, snapshot.av
    );

    if require_primary_window {
        assert!(
            primary_windows > 0,
            "stage {stage_id} seed {seed}: expected at least one player Primary decision (terminal={terminal:?}, steps={steps})"
        );
    }

    let (review, replay) = replay_axis(&input, loader, session.prefix(), seed);
    assert_eq!(
        review.consumed,
        session.prefix().len(),
        "stage {stage_id} seed {seed}: replay must consume every recorded step"
    );
    match terminal {
        Some(score) => {
            assert!(
                matches!(review.outcome, Outcome::Victory(_) | Outcome::Defeat(_)),
                "stage {stage_id}: expected terminal replay outcome matching {score:?}, got {:?}",
                review.outcome
            );
        }
        None => {
            assert!(
                matches!(review.outcome, Outcome::Exhausted { .. }),
                "stage {stage_id}: expected Outcome::Exhausted after {steps} steps, got {:?}",
                review.outcome
            );
        }
    }
    let replay = replay.expect("replay_axis must return a replay session");
    assert_eq!(
        session.trace().random,
        replay.trace().random,
        "stage {stage_id} seed {seed}: random trace must replay bit-identically"
    );
    assert_eq!(
        serde_json::to_value(session.snapshot()).unwrap(),
        serde_json::to_value(replay.snapshot()).unwrap(),
        "stage {stage_id} seed {seed}: final snapshot must replay bit-identically"
    );
}

#[test]
#[ignore = "requires TBGD 4.8.0"]
fn stage_420392_feixiao_as_non_blind_smoke_and_replay_parity() {
    let root = resolve_tbgd_root().expect("TBGD 4.8.0 root required");
    let index = AbilityIndex::load_with_cache(&root, None).expect("load AbilityIndex");
    let mut loader = GameDataLoader::with_ability_index(root, index.into());

    // Stage 420392: Apocalyptic Shadow Group 3016 (Feixiao boss 203501202 + FeixiaoPart 2033022).
    run_real_data_stage_smoke(
        &mut loader,
        420392,
        Endgame::ApocalypticShadow(ChallengeOptions {
            group_id: 3016,
            tierce: false,
            selected_buff_id: Some(3111086),
        }),
        20264203,
        60,
        120,
        true,
    );
}

#[test]
#[ignore = "requires TBGD 4.8.0"]
fn stage_420331_and_420104_cocolia_gepard_as_non_blind_smoke_and_replay_parity() {
    let root = resolve_tbgd_root().expect("TBGD 4.8.0 root required");
    let index = AbilityIndex::load_with_cache(&root, None).expect("load AbilityIndex");
    let mut loader = GameDataLoader::with_ability_index(root, index.into());

    // Stage 420331: Apocalyptic Shadow Group 3012 Floor 1 (Lv60 Cocolia+Gepard).
    run_real_data_stage_smoke(
        &mut loader,
        420331,
        Endgame::ApocalypticShadow(ChallengeOptions {
            group_id: 3012,
            tierce: false,
            selected_buff_id: Some(3111068),
        }),
        20264201,
        80,
        160,
        true,
    );

    // Stage 420104: Apocalyptic Shadow Group 3001 Floor 4 (Lv90 Cocolia+Gepard).
    // Lv90 enemies may outspeed and wipe zero-relic 4-stars before their first turn;
    // still assert zero Unknown gaps and bit-identical replay_axis parity.
    run_real_data_stage_smoke(
        &mut loader,
        420104,
        Endgame::ApocalypticShadow(ChallengeOptions {
            group_id: 3001,
            tierce: false,
            selected_buff_id: Some(3111008),
        }),
        20264201,
        60,
        120,
        false,
    );
}

#[test]
#[ignore = "requires TBGD 4.8.0"]
fn stage_30119111_figure_boss_moc_non_blind_smoke_and_replay_parity() {
    let root = resolve_tbgd_root().expect("TBGD 4.8.0 root required");
    let index = AbilityIndex::load_with_cache(&root, None).expect("load AbilityIndex");
    let mut loader = GameDataLoader::with_ability_index(root, index.into());

    // Stage 30119111: Memory of Chaos Group 1029 (Wave 2 FigureBoss 3004012).
    run_real_data_stage_smoke(
        &mut loader,
        30119111,
        Endgame::MemoryOfChaos(ChallengeOptions {
            group_id: 1029,
            tierce: false,
            selected_buff_id: None,
        }),
        20263011,
        80,
        160,
        true,
    );
}
