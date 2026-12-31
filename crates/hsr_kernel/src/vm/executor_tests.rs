use super::*;
use crate::damage::CritMode;
use crate::entity::{Entity, EntityId};

#[test]
fn test_end_to_end_ability_execution_with_prehit_buff_and_damage() {
    let mut world = BattleWorld::new();
    world.crit_mode = CritMode::Always;

    let mut dps = Entity::new(EntityId(1), "DPS", 134.0, 3000.0, false);
    dps.base_atk = 3000.0;
    dps.base_white_atk = 1200.0;
    dps.base_crit_rate = 1.0;
    dps.base_crit_dmg = 1.50;
    dps.element = "Quantum".to_string();
    dps.energy = 0.0;
    dps.max_energy = 120.0;
    world.add_entity(dps);

    let mut boss = Entity::new(EntityId(2), "Boss", 100.0, 100000.0, true);
    boss.level = 90;
    boss.max_toughness = 120.0;
    boss.current_toughness = 120.0;
    boss.weaknesses = vec!["Quantum".to_string()];
    world.add_entity(boss);

    // Compile an ability that:
    // 1. Checks BP >= 3
    // 2. Consumes 1 BP, adds a modifier with +50% ATK & an OnBeforeHitAll callback that adds +0.30 DMG boost
    // 3. Deals 200% ATK Quantum damage with 30 toughness & 30 energy
    let ab_json = r#"{
        "OnStart": [
            {
                "$type": "RPG.GameCore.PredicateTaskList",
                "Predicate": {
                    "$type": "RPG.GameCore.ByCompareBP",
                    "CompareType": "GreaterEqual",
                    "CompareValue": {"FixedValue": {"Value": 3}}
                },
                "SuccessTaskList": [
                    {
                        "$type": "RPG.GameCore.ModifyTeamBoostPoint",
                        "AddValue": {"FixedValue": {"Value": -1}}
                    },
                    {
                        "$type": "RPG.GameCore.AddModifier",
                        "TargetType": {"Alias": "Caster"},
                        "ModifierName": "M_SkillBuff"
                    },
                    {
                        "$type": "RPG.GameCore.DamageByAttackProperty",
                        "TargetType": {"Alias": "AbilityTargetEntity"},
                        "AttackProperty": {
                            "DamageType": "Quantum",
                            "DamageProperty": "Attack",
                            "DamagePercentage": {"FixedValue": {"Value": 2.0}},
                            "StanceValue": {"FixedValue": {"Value": 30.0}},
                            "SPHitRatio": {"FixedValue": {"Value": 1.0}}
                        }
                    }
                ]
            }
        ],
        "Modifiers": {
            "M_SkillBuff": {
                "Stacking": "Replace",
                "LifeTime": {"FixedValue": {"Value": 2}},
                "Properties": {
                    "AttackAddedRatio": {"FixedValue": {"Value": 0.50}}
                },
                "_CallbackList": [
                    {
                        "Event": "OnBeforeHitAll",
                        "Priority": -80,
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.ModifyDamageData",
                                "Property": "AllDamageTypeAddedRatio",
                                "Value": {"FixedValue": {"Value": 0.30}}
                            }
                        ]
                    }
                ]
            }
        }
    }"#;

    world.bundle_mut().load_ability_json("Ab_Skill", ab_json).unwrap();
    world.active_skill_sp_base = Some(30.0);
    let mut ctx = ExecutionContext::new("DPS", "Ab_Skill");
    ctx.ability_target_ids = vec!["Boss".to_string()];
    ctx.current_skill_type = "Skill".to_string();

    world.execute_ability("Ab_Skill", ctx, "OnStart").unwrap();

    // SP consumed 3 -> 2
    assert_eq!(world.sp.current_sp, 2);
    // ATK = 3000 + 1200 * 0.50 = 3600; base_dmg = 7200; crit = 2.5; dmg_boost = 1.3;
    // def_mult = 1000 / (1000 + 1100) = 10/21; res_mult = 1.0 (Quantum weak); toughness = 0.9
    assert_eq!(world.damage_log.len(), 1);
    let rec = &world.damage_log[0];
    let expected = 7200.0 * 2.5 * 1.3 * (1000.0 / 2100.0) * 1.0 * 1.0 * 0.9;
    assert!((rec.breakdown.final_damage - expected).abs() < 1e-6);
    assert!((world.get_entity("Boss").unwrap().current_toughness - 90.0).abs() < 1e-6);
    assert!((world.get_entity("DPS").unwrap().energy - 30.0).abs() < 1e-6);
}

#[test]
fn test_phase3_templates_predicates_hp_lock_dispel_and_v2_obfuscated_ops() {
    let mut world = BattleWorld::new();
    world.crit_mode = CritMode::Always;
    world.stage_type = "Peak".to_string();
    world.elation_points = 5.0;
    *world.invasion_monster_params = vec![1.5, 2.5];

    let mut hero = Entity::new(EntityId(1), "Hero", 140.0, 5000.0, false);
    hero.avatar_id = 1409;
    hero.avatar_base_type = "Memory".to_string();
    hero.base_crit_rate = 1.0;
    hero.base_crit_dmg = 1.0;
    hero.element = "Wind".to_string();
    hero.custom_value_tag_hashes.insert(dotnet_hash("Tag_Ready"));
    world.add_entity(hero);

    let mut boss = Entity::new(EntityId(2), "Boss", 100.0, 10000.0, true);
    boss.monster_id = 501402404;
    boss.monster_rank = "BigBoss".to_string();
    boss.monster_phase = 2;
    boss.max_phase = 3;
    boss.level = 90;
    boss.damage_res.insert("Wind".to_string(), 0.20);
    world.add_entity(boss);

    world
        .invasion_target_cache
        .borrow_mut()
        .insert("Boss".to_string(), true);

    let ab_json = r#"{
        "TargetInfo": {"TargetType": "SkillTargetEntityList"},
        "TaskListTemplate": [
            {
                "Name": "Tpl_Test",
                "TaskList": [
                    {
                        "$type": "RPG.GameCore.LockTargetHP",
                        "TargetType": {"Alias": "AbilityTargetEntity"},
                        "LockKey": "phase_lock",
                        "Threshold": {"FixedValue": {"Value": 5000.0}}
                    },
                    {
                        "$type": "RPG.GameCore.DamageByAttackProperty",
                        "TargetType": {"Alias": "AbilityTargetEntity"},
                        "AttackProperty": {
                            "DamageType": {"DamageType": "Wind"},
                            "FormulaType": "ByMaxHP",
                            "DamagePercentage": {"FixedValue": {"Value": 10.0}}
                        }
                    },
                    {
                        "$type": "RPG.GameCore.TaskTemplateFetchParamSequence",
                        "ParamName": "AfterHit"
                    }
                ]
            }
        ],
        "OnStart": [
            {
                "$type": "JDOLDFECMPL",
                "AJHHCOHFIFA": {"FixedValue": {"Value": 3.0}},
                "FKCKKFALPBK": "ADD"
            },
            {
                "$type": "DIHCJLDIMNA",
                "FHLJGDGMMHK": "ElationSnap"
            },
            {
                "$type": "IJJGPIPMNAE",
                "DKJFDABPLCO": {"FixedValue": {"Value": 1}},
                "FHLJGDGMMHK": "InvParam1",
                "OLPAJJAEEHH": {"Alias": "Caster"}
            },
            {
                "$type": "RPG.GameCore.PredicateTaskList",
                "Predicate": {
                    "$type": "RPG.GameCore.ByAnd",
                    "PredicateList": [
                        {"$type": "RPG.GameCore.ByCompareStageType", "StageType": "Peak"},
                        {"$type": "RPG.GameCore.ByAvatarBaseType", "TargetType": {"Alias": "Caster"}, "AvatarBaseType": "Memory"},
                        {"$type": "RPG.GameCore.ByCompareMonsterRank", "TargetType": {"Alias": "AbilityTargetEntity"}, "Rank": "BigBoss"},
                        {"$type": "RPG.GameCore.ByCompareMonsterPhase", "TargetType": {"Alias": "AbilityTargetEntity"}, "CompareType": "Equal", "CompareValue": {"FixedValue": {"Value": 2}}},
                        {"$type": "RPG.GameCore.ByCheckCustomValueBool", "TargetType": {"Alias": "Caster"}, "Key": "Tag_Ready"},
                        {"$type": "DNILHDGHLGL", "TargetType": {"Alias": "AbilityTargetEntity"}}
                    ]
                },
                "SuccessTaskList": [
                    {
                        "$type": "RPG.GameCore.IncludeTaskListTemplate",
                        "Name": "Tpl_Test",
                        "TemplateParamSequences": {
                            "AfterHit": [
                                {
                                    "$type": "RPG.GameCore.TurnInsertAbility",
                                    "AbilityName": {"Value": "Ab_FollowUp"},
                                    "InsertAbilityPriority": "Character_ChainSkill"
                                }
                            ]
                        }
                    }
                ]
            }
        ]
    }"#;

    world.bundle_mut().load_ability_json("Ab_P3", ab_json).unwrap();
    let mut ctx = ExecutionContext::new("Hero", "Ab_P3");
    ctx.skill_target_ids = vec!["Boss".to_string()];
    ctx.ability_target_ids = vec!["Boss".to_string()];
    world.execute_ability("Ab_P3", ctx, "OnStart").unwrap();

    // Elation points 5 + 3 = 8, captured into ElationSnap; invasion param[1] = 2.5
    assert!((world.elation_points - 8.0).abs() < 1e-6);
    assert!((world.entity_dynamics[&("Hero".to_string(), dotnet_hash("ElationSnap"))] - 8.0).abs() < 1e-6);
    assert!((world.entity_dynamics[&("Hero".to_string(), dotnet_hash("InvParam1"))] - 2.5).abs() < 1e-6);
    // HP locked at 5000 even after massive ByMaxHP hit
    assert_eq!(world.damage_log.len(), 1);
    assert!((world.get_entity("Boss").unwrap().current_hp - 5000.0).abs() < 1e-6);
    // TurnInsertAbility queued via TaskTemplateFetchParamSequence
    assert_eq!(world.scheduler.staging_intents.len(), 1);
    assert_eq!(world.scheduler.staging_intents[0].name, "Ab_FollowUp");

    // FBCGHKLKHJN Disable clears HP lock
    let unlock = serde_json::json!({
        "$type": "FBCGHKLKHJN",
        "MEPFOEEGBEA": "Disable",
        "TargetType": {"Alias": "AbilityTargetEntity"}
    });
    let mut uctx = ExecutionContext::new("Hero", "Ab_P3");
    uctx.ability_target_ids = vec!["Boss".to_string()];
    world.execute_task(&unlock, &mut uctx).unwrap();
    assert!(world.get_entity("Boss").unwrap().locked_hp_thresholds.is_empty());
}

#[test]
fn test_phase3b_switch_case_schema_attack_grouping_and_summon_monster() {
    let mut world = BattleWorld::new();
    world.crit_mode = CritMode::Always;

    let mut hero = Entity::new(EntityId(1), "Hero", 134.0, 4000.0, false);
    hero.base_atk = 1000.0;
    hero.base_crit_rate = 1.0;
    hero.base_crit_dmg = 1.0;
    hero.element = "Ice".to_string();
    world.add_entity(hero);

    let mut boss = Entity::new(EntityId(2), "Boss", 100.0, 100000.0, true);
    boss.level = 80;
    boss.is_boss = true;
    boss.weaknesses = vec!["Ice".to_string()];
    world.add_entity(boss);

    // Register a summon blueprint (monster_id=9001)
    world.summon_blueprints.insert(
        9001,
        SummonMonsterBlueprint {
            monster_id: 9001,
            monster_template_id: 90010,
            name: "Minion".to_string(),
            rank: "Minion".to_string(),
            level: 80,
            max_hp: 5000.0,
            base_atk: 500.0,
            base_def: 500.0,
            base_speed: 110.0,
            max_toughness: 30.0,
            initial_distance: 10000.0,
            initial_delay_ratio: 1.0,
            is_boss: false,
            weaknesses: vec!["Ice".to_string()],
            damage_res: FxHashMap::default(),
            debuff_resist: FxHashMap::default(),
            effect_res: 0.1,
            effect_hit_rate: 0.36,
            ability_list: Vec::new(),
            passive_start_abilities: Vec::new(),
            initial_dynamics: FxHashMap::default(),
            custom_value_tag_hashes: FxHashSet::default(),
            ai_spec_json: None,
            max_phase: 1,
            phase_max_hps: Vec::new(),
            phase_max_toughnesses: Vec::new(),
            stance_count: 1,
            summon_ids: Vec::new(),
        },
    );

    let ab_json = r#"{
        "OnStart": [
            {
                "$type": "RPG.GameCore.AddModifier",
                "TargetType": {"Alias": "Caster"},
                "ModifierName": "M_Hooks"
            },
            {
                "$type": "RPG.GameCore.LoopExecuteTaskList",
                "MaxLoopCount": {"FixedValue": {"Value": 3}},
                "TaskList": [
                    {
                        "$type": "RPG.GameCore.DamageByAttackProperty",
                        "TargetType": {"Alias": "AbilityTargetEntity"},
                        "AttackProperty": {
                            "DamageType": "Ice",
                            "DamageProperty": "Attack",
                            "DamagePercentage": {"FixedValue": {"Value": 1.0}}
                        }
                    }
                ]
            }
        ],
        "Modifiers": {
            "M_Hooks": {
                "Stacking": "Unique",
                "_CallbackList": [
                    {
                        "Event": "OnAttackerPrepareAttackData",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                                "TargetType": {"Alias": "Caster"},
                                "DynamicKey": {"Hash": 101},
                                "AddValue": {"FixedValue": {"Value": 1.0}}
                            }
                        ]
                    },
                    {
                        "Event": "OnAfterAttack",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                                "TargetType": {"Alias": "Caster"},
                                "DynamicKey": {"Hash": 102},
                                "AddValue": {"FixedValue": {"Value": 1.0}}
                            }
                        ]
                    },
                    {
                        "Event": "OnListenBeforeHitAll",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.SetDynamicValueByCharacterCount",
                                "TargetType": {"Alias": "Caster"},
                                "ReadTargetType": {"Alias": "AllDarkTeam"},
                                "AliveOnly": true,
                                "DynamicKey": {"Hash": 103}
                            },
                            {
                                "$type": "RPG.GameCore.SwitchCaseByDynamicValue",
                                "Switch": {"IsDynamic": true, "DynamicKey": {"Hash": 103}},
                                "CompareType": "Equal",
                                "CaseTaskList": [
                                    {
                                        "Case": {"FixedValue": {"Value": 1}},
                                        "TaskList": [
                                            {
                                                "$type": "RPG.GameCore.ModifyDamageData",
                                                "Attacker_BaseDamageMultiRatio": {"FixedValue": {"Value": 1.5}}
                                            }
                                        ]
                                    },
                                    {
                                        "Case": {"FixedValue": {"Value": 3}},
                                        "TaskList": [
                                            {
                                                "$type": "RPG.GameCore.ModifyDamageData",
                                                "Attacker_BaseDamageMultiRatio": {"FixedValue": {"Value": 1.25}}
                                            }
                                        ]
                                    }
                                ]
                            }
                        ]
                    }
                ]
            }
        }
    }"#;

    world.bundle_mut().load_ability_json("Ab_3b", ab_json).unwrap();
    let mut ctx = ExecutionContext::new("Hero", "Ab_3b");
    ctx.ability_target_ids = vec!["Boss".to_string()];
    world.execute_ability("Ab_3b", ctx, "OnStart").unwrap();

    // 3 hits fired, but PrepareAttackData & AfterAttack each fired ONCE
    assert_eq!(world.damage_log.len(), 3);
    assert!((world.entity_dynamics[&("Hero".to_string(), 101)] - 1.0).abs() < 1e-6);
    assert!((world.entity_dynamics[&("Hero".to_string(), 102)] - 1.0).abs() < 1e-6);
    // 1 enemy -> 1.5x BaseDamageMultiRatio -> base_dmg = 1500
    assert!((world.damage_log[0].breakdown.base_dmg - 1500.0).abs() < 1e-6);

    // Summon 2 minions via KeepOnEdge -> alive enemies become 3 ([Minion_2, Boss, Minion_1])
    let summon_task = serde_json::json!({
        "$type": "RPG.GameCore.SummonMonster",
        "SummonMonsterDataList": [
            {"MonsterID": {"FixedValue": {"Value": 9001}}, "LocationType": "KeepOnEdge"},
            {"MonsterID": {"FixedValue": {"Value": 9001}}, "LocationType": "KeepOnEdge"}
        ]
    });
    let mut sctx = ExecutionContext::new("Boss", "Ab_Summon");
    world.execute_task(&summon_task, &mut sctx).unwrap();
    let enemy_names: Vec<&str> = world
        .entities
        .iter()
        .filter(|e| e.is_enemy)
        .map(|e| e.name.as_str())
        .collect();
    assert_eq!(enemy_names, vec!["Minion_2", "Boss", "Minion_1"]);
    assert_eq!(
        world.named_targets_map.get("LastSummonMonsters").unwrap(),
        &vec!["Minion_1".to_string(), "Minion_2".to_string()]
    );

    // Re-cast Ab_3b with 3 enemies -> 1.25x BaseDamageMultiRatio -> base_dmg = 1250
    let mut ctx2 = ExecutionContext::new("Hero", "Ab_3b");
    ctx2.ability_target_ids = vec!["Boss".to_string()];
    world.execute_ability("Ab_3b", ctx2, "OnStart").unwrap();
    assert_eq!(world.damage_log.len(), 6);
    assert!((world.damage_log[3].breakdown.base_dmg - 1250.0).abs() < 1e-6);

    world.is_infinite_wave = true;
    world.infinite_wave_max_count = 1;
    world.infinite_wave_pool.push((world.summon_blueprints[&9001].clone(), 1));
    let refill = serde_json::json!({
        "$type": "RPG.GameCore.SummonMonster",
        "SummonMonsterDataList": [{"LocationType": "FormationRecord"}]
    });
    world.execute_task(&refill, &mut sctx).unwrap();
    let name = &world.named_targets_map["LastSummonMonsters"][0];
    let replacement = world.get_entity(name).unwrap();
    assert!(replacement.infinite_formation_slot.is_some());
    assert_eq!((replacement.base_effect_hit_rate, replacement.base_effect_res), (0.36, 0.1));
}

#[test]
fn test_construct_body_part_and_predicates() {
    let mut world = BattleWorld::new();
    let boss = Entity::new(EntityId(1), "Core", 160.0, 20000.0, true);
    world.add_entity(boss);

    let mk_bp = |id: i32, name: &str| SummonMonsterBlueprint {
        debuff_resist: FxHashMap::default(),
        effect_hit_rate: 0.0,
        monster_id: id,
        monster_template_id: id,
        name: name.to_string(),
        rank: "MinionLv2".to_string(),
        level: 80,
        max_hp: 5000.0,
        base_atk: 500.0,
        base_def: 500.0,
        base_speed: 132.0,
        max_toughness: 30.0,
        initial_distance: 10000.0,
        initial_delay_ratio: 1.0,
        is_boss: false,
        weaknesses: Vec::new(),
        damage_res: FxHashMap::default(),
        effect_res: 0.3,
        ability_list: Vec::new(),
        passive_start_abilities: Vec::new(),
        initial_dynamics: FxHashMap::default(),
        custom_value_tag_hashes: FxHashSet::default(),
        ai_spec_json: None,
        max_phase: 1,
        phase_max_hps: Vec::new(),
        phase_max_toughnesses: Vec::new(),
        stance_count: 1,
        summon_ids: Vec::new(),
    };
    world.summon_blueprints.insert(9101, mk_bp(9101, "LeftPart"));
    world.summon_blueprints.insert(9102, mk_bp(9102, "RightPart"));

    let mut ctx = ExecutionContext::new("Core", "Boss_Init");
    let left_task = serde_json::json!({
        "$type": "RPG.GameCore.ConstructBodyPart",
        "PartName": "TimePart",
        "MonsterID": {"FixedValue": {"Value": 9101}},
        "TeamLocationOffset": -1
    });
    let right_task = serde_json::json!({
        "$type": "RPG.GameCore.ConstructBodyPart",
        "PartName": "EnergyPart",
        "MonsterID": {"FixedValue": {"Value": 9102}},
        "TeamLocationOffset": 1
    });
    world.execute_task(&left_task, &mut ctx).unwrap();
    world.execute_task(&right_task, &mut ctx).unwrap();

    let enemy_names: Vec<&str> = world
        .entities
        .iter()
        .filter(|e| e.is_enemy)
        .map(|e| e.name.as_str())
        .collect();
    assert_eq!(enemy_names, vec!["LeftPart_1", "Core", "RightPart_1"]);
    assert_eq!(
        world.named_targets_map.get("TimePart").unwrap(),
        &vec!["LeftPart_1".to_string()]
    );
    assert_eq!(
        world.named_targets_map.get("EnergyPart").unwrap(),
        &vec!["RightPart_1".to_string()]
    );

    let left_ent = world.get_entity("LeftPart_1").unwrap();
    assert!(left_ent.is_body_part);
    assert_eq!(left_ent.body_part_owner.as_deref(), Some("Core"));
    assert_eq!(left_ent.body_part_name.as_deref(), Some("TimePart"));

    let is_part = serde_json::json!({"$type": "RPG.GameCore.ByIsBodyPart"});
    let is_owner = serde_json::json!({"$type": "RPG.GameCore.ByIsBodyPartOwner"});
    assert!(!eval_predicate(&world, Some(&is_part), &ctx).unwrap());
    assert!(eval_predicate(&world, Some(&is_owner), &ctx).unwrap());

    let pctx = ExecutionContext::new("LeftPart_1", "Part_Init");
    assert!(eval_predicate(&world, Some(&is_part), &pctx).unwrap());
    assert!(!eval_predicate(&world, Some(&is_owner), &pctx).unwrap());
}

#[test]
fn test_set_die_immediately_only_finalizes_limbo_when_enabled() {
    let mut world = BattleWorld::new();
    let servant = Entity::new(EntityId(1), "Servant", 134.0, 4000.0, false);
    world.add_entity(servant);

    // Enable: false on an alive entity must not kill it
    let task_disable = serde_json::json!({
        "$type": "RPG.GameCore.SetDieImmediately",
        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
        "Enable": false
    });
    let mut ctx = ExecutionContext::new("Servant", "Passive");
    world.execute_task(&task_disable, &mut ctx).unwrap();
    assert!((world.get_entity("Servant").unwrap().current_hp - 4000.0).abs() < 1e-6);

    // Enable: true on an alive entity NOT in deathrattle limbo must not kill it
    let task_enable = serde_json::json!({
        "$type": "RPG.GameCore.SetDieImmediately",
        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
        "Enable": true
    });
    world.execute_task(&task_enable, &mut ctx).unwrap();
    assert!((world.get_entity("Servant").unwrap().current_hp - 4000.0).abs() < 1e-6);

    // Enable: true on an entity in deathrattle limbo finalizes its death
    world.get_entity_mut("Servant").unwrap().in_deathrattle_limbo = true;
    world.execute_task(&task_enable, &mut ctx).unwrap();
    let s = world.get_entity("Servant").unwrap();
    assert_eq!(s.current_hp, 0.0);
    assert!(!s.in_deathrattle_limbo);
}

#[test]
fn test_sync_entity_hp_after_max_hp_change() {
    let mut world = BattleWorld::new();
    let mut hero = Entity::new(EntityId(1), "Hero", 100.0, 2000.0, false);
    hero.base_white_hp = 1000.0;
    hero.current_hp = 1000.0; // 50% HP
    world.add_entity(hero);

    let ab_json = serde_json::json!({
        "Name": "Ab_MaxHpBuff",
        "Modifiers": {
            "M_HpUp": {
                "ModifierName": "M_HpUp",
                "Properties": {
                    "HPAddedRatio": {"FixedValue": {"Value": 0.5}}
                }
            }
        }
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_MaxHpBuff", &ab_json.to_string())
        .unwrap();

    let ctx = ExecutionContext::new("Hero", "Ab_MaxHpBuff");
    let uid = world
        .add_modifier_with_lifecycle(
            "Hero",
            "M_HpUp",
            "",
            None,
            None,
            None,
            false,
            None,
            false,
            FxHashMap::default(),
            FxHashMap::default(),
            false,
            &ctx,
        )
        .unwrap()
        .unwrap();
    // MaxHP: 2000 -> 2500 (+500 from 1000 * 0.5), HP scales 1000 -> 1250
    let new_max = world.calculate_entity_stat("Hero", StatType::MaxHpPercent, false, None);
    assert!((new_max - 2500.0).abs() < 1e-6);
    assert!((world.get_entity("Hero").unwrap().current_hp - 1250.0).abs() < 1e-6);

    // Removing the buff scales HP back 1250 -> 1000
    world.destroy_modifier_with_lifecycle(uid).unwrap();
    let restored_max = world.calculate_entity_stat("Hero", StatType::MaxHpPercent, false, None);
    assert!((restored_max - 2000.0).abs() < 1e-6);
    assert!((world.get_entity("Hero").unwrap().current_hp - 1000.0).abs() < 1e-6);
}

#[test]
fn test_create_servant_attaches_existing_halos_and_scales_white_hp() {
    let mut world = BattleWorld::new();
    let mut master = Entity::new(EntityId(1), "Master", 100.0, 4000.0, false);
    master.base_white_hp = 2000.0;
    world.add_entity(master);

    let ab_json = serde_json::json!({
        "Name": "Ab_Halo",
        "Modifiers": {
            "M_HaloHolder": {
                "ModifierName": "M_HaloHolder",
                "AdditionConfig": {
                    "SubModifierList": [
                        {
                            "Name": "M_TeamHpHalo",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllTeamMember"},
                            "IsHaloStatus": true
                        }
                    ]
                }
            },
            "M_TeamHpHalo": {
                "ModifierName": "M_TeamHpHalo",
                "Properties": {
                    "HPAddedRatio": {"FixedValue": {"Value": 0.2}}
                }
            }
        }
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_Halo", &ab_json.to_string())
        .unwrap();

    let ctx = ExecutionContext::new("Master", "Ab_Halo");
    world
        .add_modifier_with_lifecycle(
            "Master",
            "M_HaloHolder",
            "",
            None,
            None,
            None,
            false,
            None,
            false,
            FxHashMap::default(),
            FxHashMap::default(),
            false,
            &ctx,
        )
        .unwrap();

    world.servant_blueprints.insert(
        11413,
        ServantBlueprint {
            servant_id: 11413,
            name: "Memo".to_string(),
            hp_inherit: 0.5,
            hp_base: 300.0,
            speed_inherit: 0.0,
            speed_base: 160.0,
            ability_list: Vec::new(),
            passive_start_abilities: Vec::new(),
            initial_dynamics: FxHashMap::default(),
            basic_ability: String::new(),
            skill_ability: String::new(),
            skill_abilities_by_key: FxHashMap::default(),
            skill_sp_bases: FxHashMap::default(),
            skill_ids_by_key: FxHashMap::default(),
            skill_target_infos: FxHashMap::default(),
            is_player_controlled: false,
        },
    );

    let summon_task = serde_json::json!({
        "$type": "RPG.GameCore.CreateServant",
        "ServantID": {"FixedValue": {"Value": 11413}}
    });
    let mut sctx = ExecutionContext::new("Master", "Ab_Summon");
    world.execute_task(&summon_task, &mut sctx).unwrap();

    let (memo_white_hp, memo_cur_hp) = {
        let memo = world.get_entity("Memo").unwrap();
        (memo.base_white_hp, memo.current_hp)
    };
    // base_white_hp = 2000 * 0.5 = 1000 (no + hp_base)
    assert!((memo_white_hp - 1000.0).abs() < 1e-6);
    // base_max_hp = 4000 * 0.5 + 300 = 2300; halo adds 1000 * 0.2 = 200 -> 2500
    let memo_max = world.calculate_entity_stat("Memo", StatType::MaxHpPercent, false, None);
    assert!((memo_max - 2500.0).abs() < 1e-6);
    assert!((memo_cur_hp - 2500.0).abs() < 1e-6);
}

#[test]
fn test_retarget_filters_deathrattle_limbo_unless_targeting_dying_state() {
    let mut world = BattleWorld::new();
    let ally = Entity::new(EntityId(1), "Ally", 100.0, 4000.0, false);
    world.add_entity(ally);
    let mut enemy_limbo = Entity::new(EntityId(2), "EnemyLimbo", 100.0, 1000.0, true);
    enemy_limbo.current_hp = 0.0;
    enemy_limbo.in_deathrattle_limbo = true;
    world.add_entity(enemy_limbo);

    let retarget_normal = serde_json::json!({
        "$type": "RPG.GameCore.Retarget",
        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
        "TaskList": [{
            "$type": "RPG.GameCore.SetDynamicValue",
            "TargetType": "Caster",
            "Key": "NormalMatched",
            "Value": {"FixedValue": {"Value": 1.0}}
        }],
        "FailedTaskList": [{
            "$type": "RPG.GameCore.SetDynamicValue",
            "TargetType": "Caster",
            "Key": "NormalFailed",
            "Value": {"FixedValue": {"Value": 1.0}}
        }]
    });
    let mut ctx = ExecutionContext::new("Ally", "Ab_Test");
    world.execute_task(&retarget_normal, &mut ctx).unwrap();
    assert_eq!(world.get_dynamic_value("Ally", dotnet_hash("NormalMatched"), &ctx), 0.0);
    assert_eq!(world.get_dynamic_value("Ally", dotnet_hash("NormalFailed"), &ctx), 1.0);

    let retarget_dying_alias = serde_json::json!({
        "$type": "RPG.GameCore.Retarget",
        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeamDyingCharacter"},
        "TaskList": [{
            "$type": "RPG.GameCore.SetDynamicValue",
            "TargetType": "Caster",
            "Key": "DyingAliasMatched",
            "Value": {"FixedValue": {"Value": 1.0}}
        }]
    });
    world.execute_task(&retarget_dying_alias, &mut ctx).unwrap();
    assert_eq!(world.get_dynamic_value("Ally", dotnet_hash("DyingAliasMatched"), &ctx), 1.0);

    let retarget_query = serde_json::json!({
        "$type": "RPG.GameCore.Retarget",
        "TargetType": {
            "$type": "RPG.GameCore.TargetQuery",
            "Team": "Dark",
            "AliveStateMask": "Bit_Deathrattle"
        },
        "TaskList": [{
            "$type": "RPG.GameCore.SetDynamicValue",
            "TargetType": "Caster",
            "Key": "QueryMatched",
            "Value": {"FixedValue": {"Value": 1.0}}
        }]
    });
    world.execute_task(&retarget_query, &mut ctx).unwrap();
    assert_eq!(world.get_dynamic_value("Ally", dotnet_hash("QueryMatched"), &ctx), 1.0);
}

#[test]
fn test_destroy_battle_character_clears_added_abilities_for_recreate() {
    let mut world = BattleWorld::new();
    let enemy = Entity::new(EntityId(1), "Enemy", 100.0, 1000.0, true);
    world.add_entity(enemy);

    let be_ab_json = serde_json::json!({
        "Name": "Ab_BE_Check",
        "Modifiers": {
            "M_BE_Check": {
                "_CallbackList": []
            }
        },
        "OnAdd": [{
            "$type": "RPG.GameCore.AddModifier",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
            "ModifierName": {"Value": "M_BE_Check"}
        }]
    });
    std::sync::Arc::make_mut(&mut world.bundle)
        .load_ability_json("Ab_BE_Check", &be_ab_json.to_string())
        .unwrap();
    world.battle_event_blueprints.insert(
        99901,
        BattleEventBlueprint {
            event_id: 99901,
            event_sub_type: String::new(),
            team: "TeamDark".to_string(),
            level: 80,
            base_speed: 100.0,
            base_atk: 100.0,
            max_hp: 1000.0,
            max_sp: 0.0,
            element: String::new(),
            have_action_delay: true,
            is_player_controlled: true,
            ability_list: vec!["Ab_BE_Check".to_string()],
            passive_start_abilities: Vec::new(),
            initial_dynamics: FxHashMap::default(),
            skills: FxHashMap::default(),
            default_skill_key: "Skill01".to_string(),
            elation_skills: Vec::new(),
            skill_list: Vec::new(),
            skill_tags: FxHashMap::default(),
        },
    );

    let create_task = serde_json::json!({
        "$type": "RPG.GameCore.CreateBattleEvent",
        "EventID": {"FixedValue": {"Value": 99901}},
        "Team": "TeamDark"
    });
    let destroy_task = serde_json::json!({
        "$type": "RPG.GameCore.DestroyBattleCharacter",
        "CharacterUniqueName": "BE_Unique"
    });
    let mut ctx = ExecutionContext::new("Enemy", "Ab_Spawner");

    // First create: OnAdd attaches M_BE_Check.
    world.execute_task(&create_task, &mut ctx).unwrap();
    assert!(world.modifier_engine.has_modifier("BattleEvent_99901", "M_BE_Check", None));
    assert!(world.get_entity("BattleEvent_99901").unwrap().is_player_controlled);
    world.get_entity_mut("BattleEvent_99901").unwrap().is_player_controlled = false;
    world.execute_task(&create_task, &mut ctx).unwrap();
    // Creating an active event again allocates a sibling, not a reset of the first.
    assert!(!world.get_entity("BattleEvent_99901").unwrap().is_player_controlled);
    assert!(world.get_entity("BattleEvent_99901_2").unwrap().is_player_controlled);
    world.named_targets_map.insert("BE_Unique".to_string(), vec!["BattleEvent_99901".to_string()]);

    // Destroy via DestroyBattleCharacter: must clear modifiers and added_abilities.
    world.execute_task(&destroy_task, &mut ctx).unwrap();
    assert!(!world.modifier_engine.has_modifier("BattleEvent_99901", "M_BE_Check", None));
    assert!(!world.added_abilities.contains(&("BattleEvent_99901".to_string(), "Ab_BE_Check".to_string())));

    // Re-create: OnAdd must run again and re-attach M_BE_Check.
    world.execute_task(&create_task, &mut ctx).unwrap();
    assert!(world.modifier_engine.has_modifier("BattleEvent_99901", "M_BE_Check", None));
    assert!(world.get_entity("BattleEvent_99901").unwrap().is_player_controlled);
}

#[test]
fn test_create_battle_event_runs_ability_list_on_add_not_on_start() {
    let mut world = BattleWorld::new();
    let ab_passive = r#"{
        "OnAdd": [
            {
                "$type": "RPG.GameCore.AddModifier",
                "TargetType": {"Alias": "Caster"},
                "ModifierName": {"Value": "M_BE_OnAdd"}
            }
        ],
        "Modifiers": { "M_BE_OnAdd": {} }
    }"#;
    let ab_insert = r#"{
        "OnStart": [
            {
                "$type": "RPG.GameCore.AddModifier",
                "TargetType": {"Alias": "Caster"},
                "ModifierName": {"Value": "M_BE_InsertOnly"}
            }
        ],
        "Modifiers": { "M_BE_InsertOnly": {} }
    }"#;
    let ab_passive_start = r#"{
        "OnStart": [
            {
                "$type": "RPG.GameCore.AddModifier",
                "TargetType": {"Alias": "Caster"},
                "ModifierName": {"Value": "M_BE_PassiveStart"}
            }
        ],
        "Modifiers": { "M_BE_PassiveStart": {} }
    }"#;
    world.bundle_mut().load_ability_json("Ab_BE_Passive", ab_passive).unwrap();
    world.bundle_mut().load_ability_json("Ab_BE_Insert", ab_insert).unwrap();
    world.bundle_mut().load_ability_json("Ab_BE_PassiveStart", ab_passive_start).unwrap();
    world.add_entity(Entity::new(EntityId(1), "Host", 100.0, 1000.0, false));
    world.battle_event_blueprints.insert(
        99911,
        BattleEventBlueprint {
            is_player_controlled: false,
            event_id: 99911,
            event_sub_type: "AssistEvent".to_string(),
            team: "TeamLight".to_string(),
            level: 80,
            base_speed: 100.0,
            base_atk: 0.0,
            max_hp: 100.0,
            max_sp: 0.0,
            element: String::new(),
            have_action_delay: false,
            ability_list: vec!["Ab_BE_Passive".to_string(), "Ab_BE_Insert".to_string()],
            passive_start_abilities: vec!["Ab_BE_PassiveStart".to_string()],
            initial_dynamics: FxHashMap::default(),
            skills: FxHashMap::default(),
            default_skill_key: "Skill01".to_string(),
            elation_skills: Vec::new(),
            skill_list: Vec::new(),
            skill_tags: FxHashMap::default(),
        },
    );
    let create_task = serde_json::json!({
        "$type": "RPG.GameCore.CreateBattleEvent",
        "EventID": {"FixedValue": {"Value": 99911}},
        "Team": "TeamLight"
    });
    let mut ctx = ExecutionContext::new("Host", "Ab_Spawner");
    world.execute_task(&create_task, &mut ctx).unwrap();
    assert!(world.modifier_engine.has_modifier("BattleEvent_99911", "M_BE_OnAdd", None));
    assert!(world.modifier_engine.has_modifier("BattleEvent_99911", "M_BE_PassiveStart", None));
    assert!(!world.modifier_engine.has_modifier("BattleEvent_99911", "M_BE_InsertOnly", None));
}

#[test]
fn test_retarget_preserves_ability_target_entity() {
    let mut world = BattleWorld::new();
    let ab_json = r#"{
        "OnStart": [
            {
                "$type": "RPG.GameCore.Retarget",
                "TargetType": { "Alias": "AllDarkTeam" },
                "TaskList": [
                    {
                        "$type": "RPG.GameCore.PredicateTaskList",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByTargetListIntersects",
                            "FirstTargetType": { "Alias": "ParamEntity" },
                            "SecondTargetType": { "Alias": "AbilityTargetEntity" }
                        },
                        "SuccessTaskList": [
                            {
                                "$type": "RPG.GameCore.AddModifier",
                                "TargetType": { "Alias": "ParamEntity" },
                                "ModifierName": { "Value": "M_Primary" }
                            }
                        ],
                        "FailedTaskList": [
                            {
                                "$type": "RPG.GameCore.AddModifier",
                                "TargetType": { "Alias": "ParamEntity" },
                                "ModifierName": { "Value": "M_Secondary" }
                            }
                        ]
                    }
                ]
            }
        ],
        "Modifiers": { "M_Primary": {}, "M_Secondary": {} }
    }"#;
    world.bundle_mut().load_ability_json("Ab_Retarget", ab_json).unwrap();
    world.add_entity(Entity::new(EntityId(1), "Ally", 100.0, 1000.0, false));
    world.add_entity(Entity::new(EntityId(2), "Enemy1", 100.0, 1000.0, true));
    world.add_entity(Entity::new(EntityId(3), "Enemy2", 100.0, 1000.0, true));
    let mut ctx = ExecutionContext::new("Ally", "Ab_Retarget");
    ctx.ability_target_ids = vec!["Enemy1".to_string()];
    world.execute_ability("Ab_Retarget", ctx, "OnStart").unwrap();
    assert!(world.modifier_engine.has_modifier("Enemy1", "M_Primary", None));
    assert!(!world.modifier_engine.has_modifier("Enemy1", "M_Secondary", None));
    assert!(!world.modifier_engine.has_modifier("Enemy2", "M_Primary", None));
    assert!(world.modifier_engine.has_modifier("Enemy2", "M_Secondary", None));
}

#[test]
fn test_create_battle_event_multi_instance_and_reuse() {
    let mut world = BattleWorld::new();
    let caster = Entity::new(EntityId(1), "Caster", 100.0, 1000.0, false);
    world.add_entity(caster);
    world.battle_event_blueprints.insert(
        99902,
        BattleEventBlueprint {
            is_player_controlled: false,
            event_id: 99902,
            event_sub_type: "Normal".to_string(),
            team: "TeamLight".to_string(),
            level: 80,
            base_speed: 70.0,
            base_atk: 100.0,
            max_hp: 1000.0,
            max_sp: 0.0,
            element: String::new(),
            have_action_delay: true,
            ability_list: Vec::new(),
            passive_start_abilities: Vec::new(),
            initial_dynamics: FxHashMap::default(),
            skills: FxHashMap::default(),
            default_skill_key: String::new(),
            elation_skills: Vec::new(),
            skill_list: Vec::new(),
            skill_tags: FxHashMap::default(),
        },
    );

    let create_1 = serde_json::json!({
        "$type": "RPG.GameCore.CreateBattleEvent",
        "EventID": {"FixedValue": {"Value": 99902}},
        "Team": "TeamLight",
        "DynamicValues": {"BE_Index": {"FixedValue": {"Value": 1.0}}}
    });
    let create_2 = serde_json::json!({
        "$type": "RPG.GameCore.CreateBattleEvent",
        "EventID": {"FixedValue": {"Value": 99902}},
        "Team": "TeamLight",
        "DynamicValues": {"BE_Index": {"FixedValue": {"Value": 2.0}}}
    });
    let mut ctx = ExecutionContext::new("Caster", "Ab_MultiBE");

    world.execute_task(&create_1, &mut ctx).unwrap();
    world.execute_task(&create_2, &mut ctx).unwrap();

    let h_idx = dotnet_hash("BE_Index");
    assert!(world.get_entity("BattleEvent_99902").is_some());
    assert!(world.get_entity("BattleEvent_99902_2").is_some());
    assert_eq!(
        world.entity_dynamics.get(&("BattleEvent_99902".to_string(), h_idx)).copied(),
        Some(1.0)
    );
    assert_eq!(
        world.entity_dynamics.get(&("BattleEvent_99902_2".to_string(), h_idx)).copied(),
        Some(2.0)
    );
    let be_list = world.named_targets_map.get("BattleEventEntityList").unwrap();
    assert!(be_list.contains(&"BattleEvent_99902".to_string()));
    assert!(be_list.contains(&"BattleEvent_99902_2".to_string()));

    // Destroy the first slot via DestroyBattleCharacter; recreating should reuse BattleEvent_99902.
    world.named_targets_map.insert("BE_Slot1".to_string(), vec!["BattleEvent_99902".to_string()]);
    let destroy_1 = serde_json::json!({
        "$type": "RPG.GameCore.DestroyBattleCharacter",
        "CharacterUniqueName": "BE_Slot1"
    });
    world.execute_task(&destroy_1, &mut ctx).unwrap();
    assert!(world.get_entity("BattleEvent_99902").is_none());

    let create_3 = serde_json::json!({
        "$type": "RPG.GameCore.CreateBattleEvent",
        "EventID": {"FixedValue": {"Value": 99902}},
        "Team": "TeamLight",
        "DynamicValues": {"BE_Index": {"FixedValue": {"Value": 3.0}}}
    });
    world.execute_task(&create_3, &mut ctx).unwrap();
    let reused = world.get_entity("BattleEvent_99902").unwrap();
    assert!(!reused.removed_from_battle && reused.current_hp > 0.0);
    assert_eq!(
        world.entity_dynamics.get(&("BattleEvent_99902".to_string(), h_idx)).copied(),
        Some(3.0)
    );
    assert!(world.get_entity("BattleEvent_99902_3").is_none());
}

#[test]
fn summon_monster_inherits_phase_hp_and_toughness_for_set_monster_phase() {
    let mut world = BattleWorld::new();
    let boss = Entity::new(EntityId(1), "Boss", 120.0, 10000.0, true);
    world.add_entity(boss);
    let ab_json = serde_json::json!({
        "Name": "Ab_SummonPhase3",
        "OnStart": [
            {
                "$type": "RPG.GameCore.SetMonsterPhase",
                "PhaseNum": 3
            }
        ]
    });
    std::sync::Arc::make_mut(&mut world.bundle)
        .load_ability_json("Ab_SummonPhase3", &ab_json.to_string())
        .unwrap();
    world.summon_blueprints.insert(
        9050,
        SummonMonsterBlueprint {
            monster_id: 9050,
            monster_template_id: 90500,
            name: "BossAvatar".to_string(),
            rank: "BigBoss".to_string(),
            level: 100,
            max_hp: 10000.0,
            base_atk: 700.0,
            base_def: 1200.0,
            base_speed: 140.0,
            max_toughness: 1200.0,
            initial_distance: 10000.0,
            initial_delay_ratio: 1.0,
            is_boss: true,
            weaknesses: vec!["Fire".to_string()],
            damage_res: FxHashMap::default(),
            debuff_resist: [("STAT_CTRL".to_string(), 1.0)].into_iter().collect(),
            effect_res: 0.3,
            effect_hit_rate: 0.4,
            ability_list: vec!["Ab_SummonPhase3".to_string()],
            passive_start_abilities: vec!["Ab_SummonPhase3".to_string()],
            initial_dynamics: FxHashMap::default(),
            custom_value_tag_hashes: FxHashSet::default(),
            ai_spec_json: None,
            max_phase: 3,
            phase_max_hps: vec![10000.0, 12000.0, 16500.0],
            phase_max_toughnesses: vec![1200.0, 1320.0, 2040.0],
            stance_count: 1,
            summon_ids: Vec::new(),
        },
    );

    let summon_task = serde_json::json!({
        "$type": "RPG.GameCore.SummonMonster",
        "SummonMonsterDataList": [
            {
                "MonsterID": {"FixedValue": {"Value": 9050}}
            }
        ]
    });
    let mut ctx = ExecutionContext::new("Boss", "Ab_PhaseTransition");
    world.execute_task(&summon_task, &mut ctx).unwrap();

    let summoned = world
        .get_entity("BossAvatar_1")
        .expect("summoned boss avatar should exist");
    assert_eq!(summoned.monster_phase, 3);
    assert_eq!(summoned.debuff_resist["STAT_CTRL"], 1.0);
    assert_eq!(summoned.base_effect_res, 0.3);
    assert_eq!(summoned.base_effect_hit_rate, 0.4);
    assert_eq!(summoned.max_phase, 3);
    assert!((summoned.base_max_hp - 16500.0).abs() < 1e-6);
    assert!((summoned.current_hp - 16500.0).abs() < 1e-6);
    assert!((summoned.max_toughness - 2040.0).abs() < 1e-6);
    assert!((summoned.current_toughness - 2040.0).abs() < 1e-6);
}

#[test]
fn damage_by_attack_property_is_nonlethal_clamps_to_one_hp() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Boss", 120.0, 10000.0, true));
    let mut add = Entity::new(EntityId(2), "Minion", 100.0, 500.0, true);
    add.current_hp = 200.0;
    world.add_entity(add);

    let dmg_task = serde_json::json!({
        "$type": "RPG.GameCore.DamageByAttackProperty",
        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
        "AttackProperty": {
            "$type": "RPG.GameCore.AttackData",
            "DamageType": {"DamageType": "Fire"},
            "FormulaType": "ByMaxHP",
            "DamagePercentage": {"IsDynamic": false, "FixedValue": {"Value": 0.05}},
            "AttackType": "Pursued",
            "FinalFormulaType": "ByBaseDamage",
            "IsNonlethal": true
        }
    });
    let mut ctx = ExecutionContext::new("Boss", "Ab_Nonlethal");
    world.execute_task(&dmg_task, &mut ctx).unwrap();

    let minion = world.get_entity("Minion").expect("minion should exist");
    assert!((minion.current_hp - 1.0).abs() < 1e-6);
    assert!(world.pending_dying_entities.is_empty());

    let boss = world.get_entity("Boss").expect("boss should exist");
    assert!((boss.current_hp - 9500.0).abs() < 1e-6);
}

#[test]
fn damage_by_attack_property_is_nonlethal_does_not_trigger_one_hp_lock() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Boss", 120.0, 10000.0, true));
    let mut add = Entity::new(EntityId(2), "Minion", 100.0, 500.0, true);
    add.current_hp = 200.0;
    add.locked_hp_thresholds.insert("LockOneHP".to_string(), 1.0);
    world.add_entity(add);

    let ab_json = serde_json::json!({
        "Name": "Ab_Nonlethal",
        "Modifiers": {
            "M_LockWatcher": {
                "_CallbackList": [
                    {
                        "Event": "OnLockHPThresholdReached",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.AddModifier",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                                "ModifierName": {"Value": "M_LockReachedMark"}
                            }
                        ]
                    }
                ]
            },
            "M_LockReachedMark": {}
        }
    });
    std::sync::Arc::make_mut(&mut world.bundle)
        .load_ability_json("Ab_Nonlethal", &ab_json.to_string())
        .unwrap();
    let mut setup_ctx = ExecutionContext::new("Boss", "Ab_Nonlethal");
    let add_mod = serde_json::json!({
        "$type": "RPG.GameCore.AddModifier",
        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
        "ModifierName": {"Value": "M_LockWatcher"}
    });
    world.execute_task(&add_mod, &mut setup_ctx).unwrap();

    let nonlethal_dmg = serde_json::json!({
        "$type": "RPG.GameCore.DamageByAttackProperty",
        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
        "AttackProperty": {
            "$type": "RPG.GameCore.AttackData",
            "DamageType": {"DamageType": "Fire"},
            "FormulaType": "ByMaxHP",
            "DamagePercentage": {"IsDynamic": false, "FixedValue": {"Value": 0.05}},
            "AttackType": "Pursued",
            "FinalFormulaType": "ByBaseDamage",
            "IsNonlethal": true
        }
    });
    let mut ctx = ExecutionContext::new("Boss", "Ab_Nonlethal");
    world.execute_task(&nonlethal_dmg, &mut ctx).unwrap();

    let minion = world.get_entity("Minion").expect("minion should exist");
    assert!((minion.current_hp - 1.0).abs() < 1e-6);
    assert!(!world.modifier_engine.has_modifier("Minion", "M_LockReachedMark", None));

    let lethal_dmg = serde_json::json!({
        "$type": "RPG.GameCore.DamageByAttackProperty",
        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
        "AttackProperty": {
            "$type": "RPG.GameCore.AttackData",
            "DamageType": {"DamageType": "Fire"},
            "FormulaType": "ByMaxHP",
            "DamagePercentage": {"IsDynamic": false, "FixedValue": {"Value": 0.05}},
            "AttackType": "Pursued",
            "FinalFormulaType": "ByBaseDamage"
        }
    });
    world.execute_task(&lethal_dmg, &mut ctx).unwrap();

    let minion = world.get_entity("Minion").expect("minion should exist");
    assert!((minion.current_hp - 1.0).abs() < 1e-6);
    assert!(world.modifier_engine.has_modifier("Minion", "M_LockReachedMark", None));
}

#[test]
fn test_set_dynamic_value_by_delay_cumulate_uses_global_elapsed_av() {
    let mut world = BattleWorld::new();
    world.current_av = 182.5;
    let mut hero = Entity::new(EntityId(1), "Hero", 100.0, 1000.0, false);
    hero.distance_remaining = 4321.0;
    world.add_entity(hero);

    let task = serde_json::json!({
        "$type": "RPG.GameCore.SetDynamicValueByDelayCumulate",
        "DynamicKey": "DelayVal"
    });
    let h_delay = dotnet_hash("DelayVal");

    let mut hero_ctx = ExecutionContext::new("Hero", "");
    world.execute_task(&task, &mut hero_ctx).unwrap();
    let hero_val = world
        .entity_dynamics
        .get(&("Hero".to_string(), h_delay))
        .copied()
        .unwrap_or(-1.0);
    assert!(
        (hero_val - 182.5).abs() < 1e-6,
        "expected global elapsed AV 182.5, got {hero_val}"
    );

    let mut level_ctx = ExecutionContext::new("__LEVEL__", "");
    world.execute_task(&task, &mut level_ctx).unwrap();
    let level_val = world
        .entity_dynamics
        .get(&("__LEVEL__".to_string(), h_delay))
        .copied()
        .unwrap_or(-1.0);
    assert!(
        (level_val - 182.5).abs() < 1e-6,
        "expected global elapsed AV 182.5 on __LEVEL__, got {level_val}"
    );
}

#[test]
fn test_set_dynamic_value_by_current_bp_handles_dirty_value_type() {
    let mut world = BattleWorld::new();
    world.sp.max_sp = 9;
    world.sp.current_sp = 7;
    world.add_entity(Entity::new(EntityId(1), "Hero", 100.0, 1000.0, false));

    let mut ctx = ExecutionContext::new("Hero", "");
    let task_normal = serde_json::json!({
        "$type": "RPG.GameCore.SetDynamicValueByCurrentBP",
        "DynamicKey": "CurBP"
    });
    let task_dirty = serde_json::json!({
        "$type": "RPG.GameCore.SetDynamicValueByCurrentBP",
        "DynamicKey": "DirtyBP",
        "ValueType": "Dirty"
    });
    world.execute_task(&task_normal, &mut ctx).unwrap();
    world.execute_task(&task_dirty, &mut ctx).unwrap();

    let h_cur = dotnet_hash("CurBP");
    let h_dirty = dotnet_hash("DirtyBP");
    let cur_val = world
        .entity_dynamics
        .get(&("Hero".to_string(), h_cur))
        .copied()
        .unwrap_or(-1.0);
    let dirty_val = world
        .entity_dynamics
        .get(&("Hero".to_string(), h_dirty))
        .copied()
        .unwrap_or(-1.0);
    assert!((cur_val - 7.0).abs() < 1e-6, "expected CurBP=7.0, got {cur_val}");
    assert!(
        (dirty_val - 0.0).abs() < 1e-6,
        "expected DirtyBP=0.0 before any overflow, got {dirty_val}"
    );

    // Overflow above the cap is retained as the engine's Dirty BP value.
    assert_eq!(world.sp.generate(6, "Hero", "Ultimate", 1.0), 2);
    assert_eq!(world.sp.current_sp, 9);
    assert_eq!(world.sp.dirty_sp, 4);
    let read_bp = |world: &mut BattleWorld, ctx: &mut ExecutionContext| -> (f64, f64) {
        world.execute_task(&task_normal, ctx).unwrap();
        world.execute_task(&task_dirty, ctx).unwrap();
        (
            world
                .entity_dynamics
                .get(&("Hero".to_string(), h_cur))
                .copied()
                .unwrap(),
            world
                .entity_dynamics
                .get(&("Hero".to_string(), h_dirty))
                .copied()
                .unwrap(),
        )
    };
    let (cur_val, dirty_val) = read_bp(&mut world, &mut ctx);
    assert!((cur_val - 9.0).abs() < 1e-6, "expected capped CurBP=9.0, got {cur_val}");
    assert!((dirty_val - 4.0).abs() < 1e-6, "expected overflow DirtyBP=4.0, got {dirty_val}");

    // Spending BP does not erase overflow that is still awaiting recovery.
    assert!(world.sp.consume(5, "Hero", "Skill", 2.0));
    let (cur_val, dirty_val) = read_bp(&mut world, &mut ctx);
    assert!((cur_val - 4.0).abs() < 1e-6, "expected CurBP=4.0, got {cur_val}");
    assert!((dirty_val - 4.0).abs() < 1e-6, "spending must retain DirtyBP=4.0, got {dirty_val}");

    // Recovery adds fit under the cap, so their Dirty value is zero.
    assert_eq!(world.sp.generate(3, "Hero", "RecoverOverflow", 3.0), 3);
    let (cur_val, dirty_val) = read_bp(&mut world, &mut ctx);
    assert!((cur_val - 7.0).abs() < 1e-6, "expected recovered CurBP=7.0, got {cur_val}");
    assert!((dirty_val - 0.0).abs() < 1e-6, "recovered BP must clear DirtyBP, got {dirty_val}");

    // A later overflowing gain records only that operation's overflow.
    assert_eq!(world.sp.generate(3, "Hero", "OverflowAgain", 4.0), 2);
    let (cur_val, dirty_val) = read_bp(&mut world, &mut ctx);
    assert!((cur_val - 9.0).abs() < 1e-6, "expected CurBP=9.0, got {cur_val}");
    assert!((dirty_val - 1.0).abs() < 1e-6, "expected DirtyBP=1.0, got {dirty_val}");
}

#[test]
fn test_stack_boost_point_dirty_tracks_modifier_lifecycle() {
    let mut world = BattleWorld::new();
    world.sp.max_sp = 5;
    world.sp.current_sp = 5;
    world.add_entity(Entity::new(EntityId(1), "Hero", 100.0, 1000.0, false));
    let ab_json = serde_json::json!({
        "Name": "Ab_BossDirty",
        "Modifiers": {
            "M_BanUltra": {
                "_CallbackList": [
                    {
                        "Event": "OnStack",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.StackBoostPointDirty",
                                "DirtyCount": {
                                    "IsDynamic": true,
                                    "PostfixExpr": {
                                        "OpCodes": "AQAR",
                                        "FixedValues": [],
                                        "DynamicHashes": [dotnet_hash("MDF_Dirty")]
                                    }
                                }
                            }
                        ]
                    }
                ]
            }
        }
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_BossDirty", &ab_json.to_string())
        .unwrap();

    let read_dirty = serde_json::json!({
        "$type": "RPG.GameCore.SetDynamicValueByCurrentBP",
        "DynamicKey": "OutDirty",
        "ValueType": "Dirty"
    });
    let h_out = dotnet_hash("OutDirty");
    let mut ctx = ExecutionContext::new("Hero", "Ab_BossDirty");
    let mut d1 = FxHashMap::default();
    d1.insert(dotnet_hash("MDF_Dirty"), 2.0);
    let uid = world
        .add_modifier_with_lifecycle(
            "Hero",
            "M_BanUltra",
            "Ab_BossDirty",
            None,
            None,
            None,
            false,
            None,
            false,
            d1,
            FxHashMap::default(),
            false,
            &ctx,
        )
        .unwrap()
        .unwrap();
    world.execute_task(&read_dirty, &mut ctx).unwrap();
    assert_eq!(world.modifier_engine.total_boost_point_dirty(), 2);
    assert!(
        (world
            .entity_dynamics
            .get(&("Hero".to_string(), h_out))
            .copied()
            .unwrap()
            - 2.0)
            .abs()
            < 1e-6
    );

    // Updating the same modifier's dirty count replaces its contribution.
    let mut mctx = ExecutionContext::new("Hero", "Ab_BossDirty");
    mctx.modifier_uid = Some(uid);
    let restack = serde_json::json!({
        "$type": "RPG.GameCore.StackBoostPointDirty",
        "DirtyCount": {"IsDynamic": false, "FixedValue": {"Value": 999}}
    });
    world.execute_task(&restack, &mut mctx).unwrap();
    assert_eq!(world.modifier_engine.total_boost_point_dirty(), 999);

    // Removing the modifier clears its dirty BP contribution.
    world.destroy_modifier_with_lifecycle(uid).unwrap();
    assert_eq!(world.modifier_engine.total_boost_point_dirty(), 0);
    world.execute_task(&read_dirty, &mut ctx).unwrap();
    assert!(
        (world
            .entity_dynamics
            .get(&("Hero".to_string(), h_out))
            .copied()
            .unwrap()
            - 0.0)
            .abs()
            < 1e-6
    );
}

#[test]
fn test_compare_current_skill_effect_is_damaging_uses_active_skill_classification() {
    let mut world = BattleWorld::new();
    let mut hero = Entity::new(EntityId(1), "Hero", 100.0, 1000.0, false);
    hero.damaging_skill_keys.insert("Skill03".to_string());
    hero.damaging_skill_keys
        .insert("Avatar_Hero_00_Skill03_Phase02".to_string());
    world.add_entity(hero);

    let pred = serde_json::json!({
        "$type": "RPG.GameCore.ByCompareCurrentSkillEffectIsDamaging",
        "AccessClientActiveSkill": true
    });
    let inverse = serde_json::json!({
        "$type": "RPG.GameCore.ByCompareCurrentSkillEffectIsDamaging",
        "Inverse": true
    });
    let mut ctx = ExecutionContext::new("Hero", "");

    world.current_skill_name = "Skill03".to_string();
    assert!(eval_predicate(&world, Some(&pred), &ctx).unwrap());
    assert!(!eval_predicate(&world, Some(&inverse), &ctx).unwrap());

    // A non-damaging active skill (for example a heal/support phase) is false.
    world.current_skill_name = "Skill02".to_string();
    assert!(!eval_predicate(&world, Some(&pred), &ctx).unwrap());
    assert!(eval_predicate(&world, Some(&inverse), &ctx).unwrap());

    // Without an outer frame name, fall back to the executing ability name.
    world.current_skill_name.clear();
    ctx.ability_name = "Avatar_Hero_00_Skill03_Phase02".to_string();
    assert!(eval_predicate(&world, Some(&pred), &ctx).unwrap());
    ctx.caster_id = "Other".to_string();
    assert!(!eval_predicate(&world, Some(&pred), &ctx).unwrap());

    // Cross-actor listener: Ellen's Skill02 is damaging, while Support's Skill02 is not
    // and Support's Skill03 is damaging. Evaluating must inspect current_skill_actor.
    let mut ellen = Entity::new(EntityId(2), "Ellen", 100.0, 1000.0, false);
    ellen.damaging_skill_keys.insert("Skill02".to_string());
    world.add_entity(ellen);
    let mut support = Entity::new(EntityId(3), "Support", 100.0, 1000.0, false);
    support.damaging_skill_keys.insert("Skill03".to_string());
    world.add_entity(support);

    let mut listener_ctx = ExecutionContext::new("Ellen", "Avatar_Ellen_00_PassiveSkill");
    world.current_skill_actor = "Support".to_string();
    world.current_skill_name = "Skill02".to_string();
    assert!(!eval_predicate(&world, Some(&pred), &listener_ctx).unwrap());
    assert!(eval_predicate(&world, Some(&inverse), &listener_ctx).unwrap());

    world.current_skill_name = "Skill03".to_string();
    assert!(eval_predicate(&world, Some(&pred), &listener_ctx).unwrap());
    assert!(!eval_predicate(&world, Some(&inverse), &listener_ctx).unwrap());

    world.current_skill_actor.clear();
    world.current_skill_name.clear();
    listener_ctx.ability_name = "Avatar_Ellen_00_PassiveSkill".to_string();
    assert!(!eval_predicate(&world, Some(&pred), &listener_ctx).unwrap());
}

#[test]
fn test_target_fetch_current_damage_defender_tracks_context_team() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Hero", 100.0, 1000.0, false));
    world.add_entity(Entity::new(EntityId(2), "Enemy", 100.0, 1000.0, true));
    let pred = serde_json::json!({
        "$type": "RPG.GameCore.ByTargetTeam",
        "TargetType": {"$type": "RPG.GameCore.TargetFetchCurrentDamageDefender"},
        "Team": "TeamDark"
    });
    let mut ctx = ExecutionContext::new("Hero", "");

    // No damage is active: the fetch target is empty and cannot satisfy TeamDark.
    assert!(!eval_predicate(&world, Some(&pred), &ctx).unwrap());

    ctx.current_damage_defender = Some("Enemy".to_string());
    let targets = crate::vm::target_alias::resolve_target_type(&world, Some(&pred["TargetType"]), &ctx);
    assert_eq!(targets, vec!["Enemy".to_string()]);
    assert!(eval_predicate(&world, Some(&pred), &ctx).unwrap());

    // A hit on a light-team defender must not be classified as TeamDark even
    // if an earlier hit in the same enclosing action targeted an enemy.
    ctx.current_damage_defender = Some("Hero".to_string());
    assert!(!eval_predicate(&world, Some(&pred), &ctx).unwrap());
}

#[test]
fn test_same_av_cross_ally_bp_listener_buff_expires_on_owner_turn_end() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "AllyA", 100.0, 1000.0, false));
    world.add_entity(Entity::new(EntityId(2), "AllyB", 100.0, 1000.0, false));

    let ab_json = serde_json::json!({
        "Name": "Ab_BpListenerCounterexample",
        "Modifiers": {
            "M_BpWatcher": {
                "_CallbackList": [
                    {
                        "Event": "OnListenBpChange",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.AddModifier",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                                "ModifierName": {"Value": "M_OneTurnBuff"},
                                "LifeTime": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                            }
                        ]
                    }
                ]
            },
            "M_OneTurnBuff": {
                "Stacking": "ReplaceByCaster",
                "LifeStepMoment": "TurnEnd"
            }
        }
    });
    std::sync::Arc::make_mut(&mut world.bundle)
        .load_ability_json("Ab_BpListenerCounterexample", &ab_json.to_string())
        .unwrap();

    let mut setup_ctx = ExecutionContext::new("AllyB", "Ab_BpListenerCounterexample");
    let add_watcher = serde_json::json!({
        "$type": "RPG.GameCore.AddModifier",
        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
        "ModifierName": {"Value": "M_BpWatcher"}
    });
    world.execute_task(&add_watcher, &mut setup_ctx).unwrap();

    // AllyA acts at AV 54.1589 and changes BP, applying a 1-turn buff to AllyB.
    world.current_av = 54.1589;
    world.current_turn_entity = Some("AllyA".to_string());
    world.current_turn_id = 1;
    world.dispatch_listen_bp_change("AllyA", 1, 1).unwrap();
    assert!(
        world.modifier_engine.has_modifier("AllyB", "M_OneTurnBuff", None),
        "M_OneTurnBuff should be active on AllyB after AllyA's BP change"
    );

    // AllyB immediately takes a full turn at the exact same AV 54.1589 and reaches TurnEnd.
    // The 1-turn buff granted outside AllyB's own turn MUST tick down and expire.
    world.current_turn_entity = Some("AllyB".to_string());
    world.current_turn_id = 2;
    world.tick_life_step_with_lifecycle("TurnEnd", "AllyB").unwrap();
    assert!(
        !world.modifier_engine.has_modifier("AllyB", "M_OneTurnBuff", None),
        "1-turn buff applied during AllyA's action at the same AV must expire at AllyB's TurnEnd"
    );
}

#[test]
fn test_depleted_personal_shield_destroys_modifier_and_fires_lifecycle() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Tank", 100.0, 2000.0, false));

    let ab_json = serde_json::json!({
        "Name": "Ab_ShieldLifecycleTest",
        "Modifiers": {
            "M_ShieldBuff": {
                "Stacking": "Unique",
                "_CallbackList": [
                    {
                        "Event": "OnDestroy",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.SetDynamicValue",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                                "DynamicKey": "ShieldDestroyed",
                                "Value": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                            }
                        ]
                    }
                ]
            }
        }
    });
    std::sync::Arc::make_mut(&mut world.bundle)
        .load_ability_json("Ab_ShieldLifecycleTest", &ab_json.to_string())
        .unwrap();

    let mut ctx = ExecutionContext::new("Tank", "Ab_ShieldLifecycleTest");
    let add_mod = serde_json::json!({
        "$type": "RPG.GameCore.AddModifier",
        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
        "ModifierName": {"Value": "M_ShieldBuff"}
    });
    world.execute_task(&add_mod, &mut ctx).unwrap();

    // Attach a personal shield value of 500 to M_ShieldBuff and sync entity shield.
    let uid = *world
        .modifier_engine
        .owner_modifier_uids_slice("Tank", None)
        .first()
        .unwrap();
    world
        .modifier_engine
        .by_uid
        .get_mut(&uid)
        .unwrap()
        .shield_value = 500.0;
    world.get_entity_mut("Tank").unwrap().shield = 500.0;

    // Absorb 600 damage -> shield fully depleted (500 absorbed, 100 remaining).
    let (absorbed, remaining) = world.absorb_entity_shield("Tank", 600.0, false).unwrap();
    assert!((remaining - 100.0).abs() < 1e-6, "expected 100 remaining, got {remaining}");
    assert!((absorbed - 500.0).abs() < 1e-6, "expected 500 absorbed, got {absorbed}");
    assert!(
        !world.modifier_engine.has_modifier("Tank", "M_ShieldBuff", None),
        "depleted personal shield modifier uid={uid} should be destroyed"
    );
    let destroyed_flag = world
        .entity_dynamics
        .get(&("Tank".to_string(), dotnet_hash("ShieldDestroyed")))
        .copied()
        .unwrap_or(0.0);
    assert!(
        (destroyed_flag - 1.0).abs() < 1e-6,
        "OnDestroy callback must fire when personal shield is depleted"
    );
}

#[test]
fn test_set_dynamic_value_by_bp_change_unclamped_delta() {
    let mut world = BattleWorld::new();
    world.sp.max_sp = 5;
    world.sp.current_sp = 4;
    world.add_entity(Entity::new(EntityId(1), "Sparkle", 100.0, 1000.0, false));

    let ab_json = serde_json::json!({
        "Name": "Ab_BpDeltaTest",
        "Modifiers": {
            "M_BpDeltaListener": {
                "_CallbackList": [
                    {
                        "Event": "OnListenBpChange",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.SetDynamicValueByBPChange",
                                "DynamicKey": "ActualDelta"
                            },
                            {
                                "$type": "RPG.GameCore.SetDynamicValueByBPChange",
                                "DynamicKey": "RawDelta",
                                "ValueType": "UnclampedDelta"
                            },
                            {
                                "$type": "RPG.GameCore.SetDynamicValueByBPChange",
                                "DynamicKey": "RawDeltaAlias",
                                "ValueType": "RawDelta"
                            },
                            {
                                "$type": "RPG.GameCore.SetDynamicValueByBPChange",
                                "DynamicKey": "AbsDeltaValue",
                                "ValueType": "AbsDelta"
                            }
                        ]
                    }
                ]
            }
        }
    });
    std::sync::Arc::make_mut(&mut world.bundle)
        .load_ability_json("Ab_BpDeltaTest", &ab_json.to_string())
        .unwrap();

    let mut ctx = ExecutionContext::new("Sparkle", "Ab_BpDeltaTest");
    let add_mod = serde_json::json!({
        "$type": "RPG.GameCore.AddModifier",
        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
        "ModifierName": {"Value": "M_BpDeltaListener"}
    });
    world.execute_task(&add_mod, &mut ctx).unwrap();

    // Adding +4 SP when at 4/5 yields actual=+1, unclamped=+4.
    world.dispatch_listen_bp_change("Sparkle", 1, 4).unwrap();
    let actual = world
        .entity_dynamics
        .get(&("Sparkle".to_string(), dotnet_hash("ActualDelta")))
        .copied()
        .unwrap_or(-1.0);
    let raw = world
        .entity_dynamics
        .get(&("Sparkle".to_string(), dotnet_hash("RawDelta")))
        .copied()
        .unwrap_or(-1.0);
    assert!((actual - 1.0).abs() < 1e-6, "expected ActualDelta=1.0, got {actual}");
    assert!((raw - 4.0).abs() < 1e-6, "expected RawDelta=4.0, got {raw}");
    let read_dyn = |world: &BattleWorld, key: &str| {
        world
            .entity_dynamics
            .get(&("Sparkle".to_string(), dotnet_hash(key)))
            .copied()
            .unwrap_or(f64::NAN)
    };
    assert!((read_dyn(&world, "RawDeltaAlias") - 4.0).abs() < 1e-6);
    assert!((read_dyn(&world, "AbsDeltaValue") - 1.0).abs() < 1e-6);

    // Spending reports the signed actual change by default, while explicit
    // RawDelta/UnclampedDelta keeps the pre-clamp value and AbsDelta takes |actual|.
    world.dispatch_listen_bp_change("Sparkle", -2, -3).unwrap();
    assert!((read_dyn(&world, "ActualDelta") + 2.0).abs() < 1e-6);
    assert!((read_dyn(&world, "RawDelta") + 3.0).abs() < 1e-6);
    assert!((read_dyn(&world, "RawDeltaAlias") + 3.0).abs() < 1e-6);
    assert!((read_dyn(&world, "AbsDeltaValue") - 2.0).abs() < 1e-6);
}

#[test]
fn test_pending_dead_enemies_included_during_multi_hit_attack() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Attacker", 100.0, 1000.0, false));
    world.add_entity(Entity::new(EntityId(2), "EnemyA", 100.0, 1000.0, true));
    world.add_entity(Entity::new(EntityId(3), "EnemyB", 100.0, 1000.0, true));

    // Simulate EnemyA killed by an earlier hit within the same attack (pending death).
    world.get_entity_mut("EnemyA").unwrap().current_hp = 0.0;
    world.sync_views();
    world
        .pending_dying_entities
        .push(("EnemyA".to_string(), "Attacker".to_string()));

    let ctx = ExecutionContext::new("Attacker", "");
    let target_all = serde_json::json!({"$type": "RPG.GameCore.TargetAlias", "Alias": "AllEnemy"});

    world.include_pending_dead_enemies = false;
    let normal_targets =
        crate::vm::target_alias::resolve_target_type(&world, Some(&target_all), &ctx);
    assert_eq!(normal_targets, vec!["EnemyB".to_string()]);

    world.include_pending_dead_enemies = true;
    let multi_hit_targets =
        crate::vm::target_alias::resolve_target_type(&world, Some(&target_all), &ctx);
    assert_eq!(
        multi_hit_targets,
        vec!["EnemyA".to_string(), "EnemyB".to_string()]
    );
}

#[test]
fn test_reduce_stance_ratio_reduces_by_max_toughness_ratio() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Attacker", 100.0, 1000.0, false));
    let mut boss = Entity::new(EntityId(2), "Boss", 100.0, 10000.0, true);
    boss.max_toughness = 720.0;
    boss.current_toughness = 720.0;
    world.add_entity(boss);

    let mut ctx = ExecutionContext::new("Attacker", "");
    let task = serde_json::json!({
        "$type": "RPG.GameCore.ReduceStanceRatio",
        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllEnemy"},
        "ReduceValue": {"IsDynamic": false, "FixedValue": {"Value": 0.25}}
    });
    world.execute_task(&task, &mut ctx).unwrap();

    let cur = world.get_entity("Boss").unwrap().current_toughness;
    assert!(
        (cur - 540.0).abs() < 1e-6,
        "expected current_toughness=540.0 after 25% ReduceStanceRatio on 720, got {cur}"
    );

    // 0.99 fixed ratio (as in Monster_W4_Herta_00_Ability.json) clamps to 0 when exceeding remaining toughness
    let task_99 = serde_json::json!({
        "$type": "RPG.GameCore.ReduceStanceRatio",
        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllEnemy"},
        "ReduceValue": {"IsDynamic": false, "FixedValue": {"Value": 0.99}}
    });
    world.execute_task(&task_99, &mut ctx).unwrap();
    assert!(world.get_entity("Boss").unwrap().current_toughness.abs() < 1e-6);
}

#[test]
fn test_reduce_stance_ratio_dynamic_expr_and_broken_boundary() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Attacker", 100.0, 1000.0, false));
    let mut alive = Entity::new(EntityId(2), "EnemyA", 100.0, 10000.0, true);
    alive.max_toughness = 300.0;
    alive.current_toughness = 300.0;
    world.add_entity(alive);
    let mut broken = Entity::new(EntityId(3), "EnemyB", 100.0, 10000.0, true);
    broken.max_toughness = 300.0;
    broken.current_toughness = 50.0;
    broken.is_broken = true;
    world.add_entity(broken);

    // Dynamic PostfixExpr reading dynamic float "StanceCut" = 0.99 on Attacker
    let h_cut = dotnet_hash("StanceCut");
    world
        .entity_dynamics
        .insert(("Attacker".to_string(), h_cut), 0.99);
    // OpCodes: [1, 0, 17] (PUSH_VAR 0, RET) -> base64 "AQAR"
    let mut ctx = ExecutionContext::new("Attacker", "");
    let task_dyn = serde_json::json!({
        "$type": "RPG.GameCore.ReduceStanceRatio",
        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllEnemy"},
        "ReduceValue": {
            "IsDynamic": true,
            "PostfixExpr": {
                "OpCodes": "AQAR",
                "FixedValues": [],
                "DynamicHashes": [h_cut]
            }
        }
    });
    world.execute_task(&task_dyn, &mut ctx).unwrap();

    let ea = world.get_entity("EnemyA").unwrap();
    assert!(
        (ea.current_toughness - 3.0).abs() < 1e-6,
        "expected EnemyA toughness=3.0 (1% of 300 after 0.99 dynamic cut), got {}",
        ea.current_toughness
    );
    assert!(!ea.is_broken, "0.99 ReduceStanceRatio must not break toughness");

    // Already-broken target must remain untouched
    let eb = world.get_entity("EnemyB").unwrap();
    assert!(
        (eb.current_toughness - 50.0).abs() < 1e-6,
        "broken target must not be modified by ReduceStanceRatio, got {}",
        eb.current_toughness
    );
}

#[test]
fn test_set_monster_phase_does_not_emit_duplicate_custom_events() {
    let mut world = BattleWorld::new();
    let mut boss = Entity::new(EntityId(1), "Boss", 100.0, 1000.0, true);
    boss.monster_phase = 1;
    boss.phase_max_hps = vec![1000.0, 2000.0];
    boss.phase_max_toughnesses = vec![300.0, 600.0];
    boss.current_hp = 0.0;
    world.add_entity(boss);

    let ab_json = serde_json::json!({
        "Name": "Ab_PhaseCustomEventSpy",
        "Modifiers": {
            "M_PhaseSpy": {
                "BehaviorFlagList": ["1006", "CustomEvent_MonsterChangePhaseTrigger", "KeepOnDeathrattle"],
                "_CallbackList": [
                    {
                        "Event": "OnCustomEvent",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.SetDynamicValue",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                                "ContextScope": "TargetEntity",
                                "DynamicKey": {"Value": "CustomEventCount"},
                                "Value": {"IsDynamic": false, "FixedValue": {"Value": 1.0}},
                                "ModifyFunction": "Add"
                            }
                        ]
                    },
                    {
                        "Event": "OnMonsterPhaseChanged",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.SetDynamicValue",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                                "ContextScope": "TargetEntity",
                                "DynamicKey": {"Value": "PhaseChangedCount"},
                                "Value": {"IsDynamic": false, "FixedValue": {"Value": 1.0}},
                                "ModifyFunction": "Add"
                            }
                        ]
                    }
                ]
            }
        }
    });
    std::sync::Arc::make_mut(&mut world.bundle)
        .load_ability_json("Ab_PhaseCustomEventSpy", &ab_json.to_string())
        .unwrap();

    let mut ctx = ExecutionContext::new("Boss", "Ab_PhaseCustomEventSpy");
    let add_mod = serde_json::json!({
        "$type": "RPG.GameCore.AddModifier",
        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
        "AliveOnly": false,
        "ModifierName": {"Value": "M_PhaseSpy"}
    });
    world.execute_task(&add_mod, &mut ctx).unwrap();

    let set_phase = serde_json::json!({
        "$type": "RPG.GameCore.SetMonsterPhase",
        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
        "SetMode": "Inc"
    });
    world.execute_task(&set_phase, &mut ctx).unwrap();

    let b = world.get_entity("Boss").unwrap();
    assert_eq!(b.monster_phase, 2);
    assert!((b.current_hp - 2000.0).abs() < 1e-6);
    let custom_cnt = world
        .entity_dynamics
        .get(&("Boss".to_string(), dotnet_hash("CustomEventCount")))
        .copied()
        .unwrap_or(0.0);
    let phase_cnt = world
        .entity_dynamics
        .get(&("Boss".to_string(), dotnet_hash("PhaseChangedCount")))
        .copied()
        .unwrap_or(0.0);
    assert!(
        custom_cnt.abs() < 1e-6,
        "SetMonsterPhase must not synthetically fire CustomEvent 13/8 (owned by Monster_ChangePhase); got {custom_cnt}"
    );
    assert!(
        (phase_cnt - 1.0).abs() < 1e-6,
        "SetMonsterPhase must dispatch OnMonsterPhaseChanged once; got {phase_cnt}"
    );
}

#[test]
fn test_change_battle_event_owner_updates_summoner_dynamics_and_event() {
    let mut world = BattleWorld::new();
    let ally_a = Entity::new(EntityId(1), "AllyA", 100.0, 3000.0, false);
    let ally_b = Entity::new(EntityId(2), "AllyB", 100.0, 3000.0, false);
    let mut be = Entity::new(EntityId(3), "BattleEvent_9901", 165.0, 1.0, false);
    be.is_battle_event = true;
    be.is_countdown = true;
    be.master_name = Some("AllyA".to_string());
    world.add_entity(ally_a);
    world.add_entity(ally_b);
    world.add_entity(be);

    let ab_json = serde_json::json!({
        "Name": "Ab_BEOwnerSpy",
        "Modifiers": {
            "M_BEOwnerSpy": {
                "_CallbackList": [
                    {
                        "Event": "OnOwnerChanged",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.SetDynamicValue",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity.GetSummoner"},
                                "DynamicKey": {"Value": "OwnerChangedHit"},
                                "Value": {"FixedValue": {"Value": 1.0}}
                            }
                        ]
                    }
                ]
            }
        }
    });
    std::sync::Arc::make_mut(&mut world.bundle)
        .load_ability_json("Ab_BEOwnerSpy", &ab_json.to_string())
        .unwrap();

    let mut ctx = ExecutionContext::new("AllyA", "Ab_BEOwnerSpy");
    let add_mod = serde_json::json!({
        "$type": "RPG.GameCore.AddModifier",
        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "BattleEvent_9901"},
        "ModifierName": {"Value": "M_BEOwnerSpy"}
    });
    world.execute_task(&add_mod, &mut ctx).unwrap();

    ctx.ability_target_ids = vec!["AllyB".to_string()];
    let change_owner = serde_json::json!({
        "$type": "RPG.GameCore.ChangeBattleEventOwner",
        "BattleEvent": {"$type": "RPG.GameCore.TargetAlias", "Alias": "BattleEvent_9901"},
        "Owner": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
        "DynamicValues": {
            "MDF_Stance": {"FixedValue": {"Value": 20.0}}
        }
    });
    world.execute_task(&change_owner, &mut ctx).unwrap();

    let be_ent = world.get_entity("BattleEvent_9901").unwrap();
    assert_eq!(be_ent.master_name.as_deref(), Some("AllyB"));
    assert_eq!(
        world.entity_dynamics.get(&("BattleEvent_9901".to_string(), dotnet_hash("MDF_Stance"))).copied(),
        Some(20.0)
    );
    assert_eq!(
        world.entity_dynamics.get(&("AllyB".to_string(), dotnet_hash("OwnerChangedHit"))).copied(),
        Some(1.0),
        "OnOwnerChanged must fire after updating summoner so ModifierOwnerEntity.GetSummoner resolves to AllyB"
    );
}

#[test]
fn test_set_and_remove_bp_feature() {
    let mut world = BattleWorld::new();
    let boss = Entity::new(crate::entity::EntityId(1), "BossSam", 100.0, 1000.0, true);
    world.add_entity(boss);
    let ab_json = serde_json::json!({
        "Name": "Ab_BpFeatureTest",
        "Modifiers": {
            "M_BurningBP": {}
        }
    });
    std::sync::Arc::make_mut(&mut world.bundle)
        .load_ability_json("Ab_BpFeatureTest", &ab_json.to_string())
        .unwrap();

    let mut ctx = ExecutionContext::new("BossSam", "Ab_BpFeatureTest");
    let set_task = serde_json::json!({
        "$type": "RPG.GameCore.SetBpFeature",
        "SpecialBpFeature": {
            "ModifierName": "M_BurningBP",
            "DisplayStyle": "SamBurning"
        }
    });
    world.execute_task(&set_task, &mut ctx).unwrap();
    assert!(
        !world
            .modifier_engine
            .get_owner_modifier_uids("BossSam", Some("M_BurningBP"))
            .is_empty(),
        "SetBpFeature should attach SpecialBpFeature.ModifierName to owner"
    );

    let rm_task = serde_json::json!({
        "$type": "RPG.GameCore.RemoveBpFeature",
        "ModifierNameOfSpeicalBp": "M_BurningBP"
    });
    world.execute_task(&rm_task, &mut ctx).unwrap();
    assert!(
        world
            .modifier_engine
            .get_owner_modifier_uids("BossSam", Some("M_BurningBP"))
            .is_empty(),
        "RemoveBpFeature should destroy the attached BP feature modifier"
    );
}

#[test]
fn test_bp_feature_attaches_to_sp_spender_and_clears_on_remove() {
    let mut world = BattleWorld::new();
    let boss = Entity::new(crate::entity::EntityId(1), "BossSam", 100.0, 1000.0, true);
    let ally = Entity::new(crate::entity::EntityId(2), "AllyA", 100.0, 1000.0, false);
    world.add_entity(boss);
    world.add_entity(ally);
    world.sp.set_max_sp(5);
    world.sp.current_sp = 5;

    let ab_json = serde_json::json!({
        "Name": "Ab_BpFeatureSpTest",
        "Modifiers": {
            "M_UseBurningBP": {
                "_CallbackList": [
                    {
                        "Event": "OnActionEnd",
                        "CallbackConfig": [
                            { "$type": "RPG.GameCore.RemoveSelfModifier" }
                        ]
                    }
                ]
            }
        }
    });
    std::sync::Arc::make_mut(&mut world.bundle)
        .load_ability_json("Ab_BpFeatureSpTest", &ab_json.to_string())
        .unwrap();

    let mut ctx = ExecutionContext::new("BossSam", "Ab_BpFeatureSpTest");
    let set_task = serde_json::json!({
        "$type": "RPG.GameCore.SetBpFeature",
        "SpecialBpFeature": {
            "ModifierName": "M_UseBurningBP",
            "DisplayStyle": "SamBurning"
        }
    });
    world.execute_task(&set_task, &mut ctx).unwrap();

    // Even after the boss's own copy ends on OnActionEnd, the BP feature stays registered.
    let mut boss_end_ctx = ExecutionContext::new("BossSam", "Ab_BpFeatureSpTest");
    world
        .dispatch_event("OnActionEnd", Some("BossSam"), &mut boss_end_ctx)
        .unwrap();
    assert!(world
        .modifier_engine
        .get_owner_modifier_uids("BossSam", Some("M_UseBurningBP"))
        .is_empty());

    // Zero-cost action does not attach the BP feature modifier.
    assert!(world.consume_sp_with_boost("AllyA", 0, "Basic"));
    assert!(world
        .modifier_engine
        .get_owner_modifier_uids("AllyA", Some("M_UseBurningBP"))
        .is_empty());

    // SP-consuming action attaches the BP feature modifier to the acting ally.
    assert!(world.consume_sp_with_boost("AllyA", 1, "Skill"));
    assert!(!world
        .modifier_engine
        .get_owner_modifier_uids("AllyA", Some("M_UseBurningBP"))
        .is_empty());

    // RemoveBpFeature clears both the registry and any remaining ally instance.
    let rm_task = serde_json::json!({
        "$type": "RPG.GameCore.RemoveBpFeature",
        "ModifierNameOfSpeicalBp": "M_UseBurningBP"
    });
    world.execute_task(&rm_task, &mut ctx).unwrap();
    assert!(world.active_bp_features.is_empty());
    assert!(world
        .modifier_engine
        .get_owner_modifier_uids("AllyA", Some("M_UseBurningBP"))
        .is_empty());

    // Subsequent SP consumption no longer attaches the feature modifier.
    assert!(world.consume_sp_with_boost("AllyA", 1, "Skill"));
    assert!(world
        .modifier_engine
        .get_owner_modifier_uids("AllyA", Some("M_UseBurningBP"))
        .is_empty());
}

#[test]
fn test_set_target_team_location_reorders_formation() {
    let mut world = BattleWorld::new();
    let e_a = Entity::new(crate::entity::EntityId(1), "A", 100.0, 1000.0, true);
    let e_b = Entity::new(crate::entity::EntityId(2), "B", 100.0, 1000.0, true);
    let m1 = Entity::new(crate::entity::EntityId(3), "M1", 100.0, 500.0, true);
    let m2 = Entity::new(crate::entity::EntityId(4), "M2", 100.0, 500.0, true);
    let m3 = Entity::new(crate::entity::EntityId(5), "M3", 100.0, 500.0, true);
    for e in [m1, e_a, m3, e_b, m2] {
        world.add_entity(e);
    }
    let names = |w: &BattleWorld| -> Vec<String> {
        w.entities.iter().map(|e| e.name.clone()).collect()
    };

    // Simulate alternating KeepOnFirst / KeepOnLast on [M1, M2, M3].
    let mut ctx = ExecutionContext::new("B", "Ab_Loc");
    for (tgt, loc) in [("M1", "KeepOnFirst"), ("M2", "KeepOnLast"), ("M3", "KeepOnFirst")] {
        ctx.ability_target_ids = vec![tgt.to_string()];
        let task = serde_json::json!({
            "$type": "RPG.GameCore.SetTargetTeamLocation",
            "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity" },
            "Location": loc
        });
        world.execute_task(&task, &mut ctx).unwrap();
    }
    assert_eq!(names(&world), vec!["M3", "M1", "A", "B", "M2"]);

    // BeforeCaster / AfterCaster relative to CustomCaster.
    ctx.ability_target_ids = vec!["M2".to_string()];
    let before = serde_json::json!({
        "$type": "RPG.GameCore.SetTargetTeamLocation",
        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity" },
        "Location": "BeforeCaster",
        "CustomCaster": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" }
    });
    world.execute_task(&before, &mut ctx).unwrap();
    assert_eq!(names(&world), vec!["M3", "M1", "A", "M2", "B"]);
}

#[test]
fn test_sync_views_fast_dirty_tracking_and_arc_template_ctx() {
    let mut world = BattleWorld::new();
    let mut ally = Entity::new(crate::entity::EntityId(1), "AllyA", 120.0, 2000.0, false);
    ally.element = "Fire".to_string();
    ally.master_name = Some("Owner1".to_string());
    let mut enemy = Entity::new(crate::entity::EntityId(2), "EnemyB", 100.0, 5000.0, true);
    enemy.weaknesses = vec!["Ice".to_string()];
    world.add_entity(ally);
    world.add_entity(enemy);

    world.sync_views_fast();
    assert_eq!(world.entity_views.len(), 2);
    assert_eq!(world.entity_views[0].master_name.as_deref(), Some("Owner1"));
    assert_eq!(world.entity_views[1].weaknesses, vec!["Ice".to_string()]);
    assert_eq!(world.entity_views[1].current_hp, 5000.0);

    // Live scalar mutations must still propagate on sync_views_fast without mark_views_dirty
    if let Some(e) = world.get_entity_mut("EnemyB") {
        e.current_hp = 2500.0;
        e.is_broken = true;
        e.is_departed = true;
    }
    world.sync_views_fast();
    assert_eq!(world.entity_views[1].current_hp, 2500.0);
    assert!(world.entity_views[1].is_broken);
    assert!(world.entity_views[1].is_departed);
    if let Some(e) = world.get_entity_mut("EnemyB") {
        e.is_departed = false;
    }
    world.sync_views_fast();
    assert!(!world.entity_views[1].is_departed);

    // Base stat mutation (speed / max_hp) must recompute views
    if let Some(e) = world.get_entity_mut("AllyA") {
        e.base_speed = 150.0;
        e.base_max_hp = 3000.0;
    }
    world.sync_views_fast();
    assert!((world.entity_views[0].speed - 150.0).abs() < 1e-9);
    assert!((world.entity_views[0].max_hp - 3000.0).abs() < 1e-9);

    // External link mutation caught by full sync_views()
    if let Some(e) = world.get_entity_mut("AllyA") {
        e.master_name = Some("Owner2".to_string());
    }
    world.sync_views();
    assert_eq!(world.entity_views[0].master_name.as_deref(), Some("Owner2"));

    // Weakness implant, skill_tags, and unselectable_by_teams via mark_views_dirty / ops
    let mut ctx = ExecutionContext::new("AllyA", "Ab_Test");
    let stack_weak = serde_json::json!({
        "$type": "RPG.GameCore.StackWeakness",
        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllEnemy"},
        "OPType": "Add",
        "WeakList": ["Fire"]
    });
    world.execute_task(&stack_weak, &mut ctx).unwrap();
    world.sync_views_fast();
    assert!(world.entity_views[1].weaknesses.contains(&"Fire".to_string()));

    if let Some(e) = world.get_entity_mut("EnemyB") {
        e.skill_tags
            .entry("Skill01".to_string())
            .or_default()
            .push((8, 1));
        e.unselectable_by_teams.insert("TeamLight".to_string());
    }
    world.mark_views_dirty();
    world.sync_views_fast();
    assert_eq!(
        world.entity_views[1]
            .skill_tags
            .get("Skill01")
            .map(Vec::as_slice),
        Some(&[(8, 1)][..])
    );
    assert!(world.entity_views[1]
        .unselectable_by_teams
        .contains(&"TeamLight".to_string()));

    // Spawn and despawn update view length and slots
    let extra = Entity::new(crate::entity::EntityId(3), "EnemyC", 90.0, 1000.0, true);
    world.add_entity(extra);
    world.sync_views_fast();
    assert_eq!(world.entity_views.len(), 3);
    world.entities.remove(1);
    world.sync_views_fast();
    assert_eq!(world.entity_views.len(), 2);
    assert_eq!(world.entity_views[1].name, "EnemyC");

    // build_template_sub_ctx shares Arc for template_param_sequences and template_param_target_spec
    let tpl_node = serde_json::json!({
        "ParamTarget": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
        "TemplateParamSequences": {
            "SeqA": [{"$type": "RPG.GameCore.WaitSeconds", "Second": 0.0}]
        }
    });
    let sub = world.build_template_sub_ctx(tpl_node.as_object().unwrap(), &ctx, "TplA");
    let sub_clone = sub.clone_with_param(Some("AllyA".to_string()));
    assert!(std::sync::Arc::ptr_eq(
        sub.template_param_target_spec.as_ref().unwrap(),
        sub_clone.template_param_target_spec.as_ref().unwrap()
    ));
    assert!(std::sync::Arc::ptr_eq(
        sub.template_param_sequences.as_ref().unwrap(),
        sub_clone.template_param_sequences.as_ref().unwrap()
    ));
}

#[test]
fn test_views_dirty_mask_partial_and_full_sync() {
    let mut world = BattleWorld::new();
    let a = Entity::new(crate::entity::EntityId(1), "Ally0", 120.0, 2000.0, false);
    let b = Entity::new(crate::entity::EntityId(2), "Enemy1", 100.0, 5000.0, true);
    world.add_entity(a);
    world.add_entity(b);
    world.sync_views_fast();
    assert_eq!(world.views_dirty_mask, 0);

    if let Some(e) = world.get_entity_mut("Enemy1") {
        e.current_hp = 3210.0;
    }
    assert_eq!(world.views_dirty_mask, 1u64 << 1);
    world.sync_views_fast();
    assert_eq!(world.views_dirty_mask, 0);
    assert_eq!(world.entity_views[0].current_hp, 2000.0);
    assert_eq!(world.entity_views[1].current_hp, 3210.0);

    world.mark_entities_dirty();
    assert_eq!(world.views_dirty_mask, u64::MAX);
    world.sync_views_fast();
    assert_eq!(world.views_dirty_mask, 0);
}

#[test]
fn test_batch1_missing_operators_semantics() {
    let mut world = BattleWorld::new();
    let mut a1 = Entity::new(crate::entity::EntityId(1), "A1", 100.0, 1000.0, false);
    a1.current_hp = 300.0;
    a1.distance_remaining = 5000.0;
    a1.spawn_seq = 1;
    a1.element = "Wind".to_string();
    let mut a2 = Entity::new(crate::entity::EntityId(2), "A2", 100.0, 1000.0, false);
    a2.current_hp = 900.0;
    a2.distance_remaining = 8000.0;
    a2.spawn_seq = 2;
    let mut e1 = Entity::new(crate::entity::EntityId(3), "E1", 100.0, 5000.0, true);
    e1.is_enemy = true;
    e1.base_weaknesses = Some(vec!["Wind".to_string()]);
    e1.weaknesses = vec!["Wind".to_string(), "Ice".to_string(), "Quantum".to_string()];
    e1.max_toughness = 30.0;
    e1.current_toughness = 30.0;
    e1.distance_remaining = 2000.0;
    e1.spawn_seq = 3;
    world.entities.push(a1);
    world.entities.push(a2);
    world.entities.push(e1);
    world.hp_shared_groups.insert("E1".to_string(), "Boss".to_string());
    std::sync::Arc::make_mut(&mut world.bundle).load_ability_json("Ab_M", r#"{"Modifiers":{"M_Mark":{"Stacking":"Multiple"}}}"#).unwrap();
    world.modifier_engine.add_modifier(
        &world.bundle,
        crate::vm::modifier_engine::AddModifierParams {
            owner_id: "E1",
            caster_id: "A1",
            mod_name: "M_Mark",
            ability_name: "Ab_M",
            count: Some(4),
            ..Default::default()
        },
        |_| 0.0,
    );
    world.sync_views();

    let mut ctx = ExecutionContext::new("A1", "Ab_M");
    ctx.current_skill_type = "Normal".to_string();
    ctx.custom_strings.insert("Tag".to_string(), "Yes".to_string());

    // SetDynamicValueByWeaknessCount (All=3, Original=1, Added=2)
    for (wf, exp) in [("All", 3.0), ("Original", 1.0), ("Added", 2.0)] {
        let t = serde_json::json!({
            "$type": "RPG.GameCore.SetDynamicValueByWeaknessCount",
            "ContextScope": "ContextAbility",
            "DynamicKey": "_WC",
            "WeaknessFilter": wf,
            "TargetType": {"Alias": "AllEnemy"}
        });
        world.execute_task(&t, &mut ctx).unwrap();
        assert_eq!(ctx.local_dynamics.get(&dotnet_hash("_WC")).copied(), Some(exp));
    }

    // LockTargetActionDelay
    let lock_t = serde_json::json!({
        "$type": "RPG.GameCore.LockTargetActionDelay",
        "Lock": true,
        "TargetType": {"Alias": "AllEnemy"}
    });
    world.execute_task(&lock_t, &mut ctx).unwrap();
    assert!(world.get_entity("E1").unwrap().action_delay_locked);
    let unlock_t = serde_json::json!({
        "$type": "RPG.GameCore.LockTargetActionDelay",
        "Lock": false,
        "TargetType": {"Alias": "AllEnemy"}
    });
    world.execute_task(&unlock_t, &mut ctx).unwrap();
    assert!(!world.get_entity("E1").unwrap().action_delay_locked);

    // TriggerBreak
    let brk_t = serde_json::json!({
        "$type": "RPG.GameCore.TriggerBreak",
        "TargetType": {"Alias": "AllEnemy"}
    });
    world.execute_task(&brk_t, &mut ctx).unwrap();
    assert!(world.get_entity("E1").unwrap().is_broken);

    // Predicates
    let p_min = serde_json::json!({
        "$type": "RPG.GameCore.ByIsPropertyValueMinOrMax",
        "TargetType": {"Alias": "Caster"},
        "CompareTargetType": {"Alias": "AllTeamMember"},
        "PropertyRatioType": "HPRatio"
    });
    assert!(eval_predicate(&world, Some(&p_min), &ctx).unwrap());
    let p_hp_sub = serde_json::json!({
        "$type": "RPG.GameCore.ByIsSubTargetOfHpSharedGroup",
        "TargetType": {"Alias": "AllEnemy"}
    });
    assert!(eval_predicate(&world, Some(&p_hp_sub), &ctx).unwrap());
    assert!(!eval_predicate(&world, Some(&serde_json::json!({"$type": "RPG.GameCore.ByTurnOwnerHasActionInTurn"})), &ctx).unwrap());
    world.turn_primary_action_done = true;
    assert!(eval_predicate(&world, Some(&serde_json::json!({"$type": "RPG.GameCore.ByTurnOwnerHasActionInTurn"})), &ctx).unwrap());
    assert!(eval_predicate(&world, Some(&serde_json::json!({"$type": "RPG.GameCore.ByIsCurrentSkillActive", "TargetType": {"Alias": "Caster"}})), &ctx).unwrap());
    assert!(eval_predicate(&world, Some(&serde_json::json!({"$type": "RPG.GameCore.ByContainCustomString", "Key": "Tag"})), &ctx).unwrap());
    assert!(eval_predicate(&world, Some(&serde_json::json!({
        "$type": "RPG.GameCore.ByCompareCustomString",
        "CompareType": "Equal",
        "LeftValue": {"Custom": true, "Key": "Tag"},
        "RightValue": {"Value": "Yes"}
    })), &ctx).unwrap());

    // TargetTypes
    let sort_spec = serde_json::json!({
        "$type": "RPG.GameCore.TargetSequence",
        "Sequence": [
            {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllLightTeam+AllEnemy"},
            {"$type": "RPG.GameCore.TargetSortByModifierValue", "ModifierName": "M_Mark", "ValueType": "Layer", "HighestFirst": true}
        ]
    });
    assert_eq!(resolve_target_type(&world, Some(&sort_spec), &ctx).first().map(String::as_str), Some("E1"));

    // Action bar order: E1 (2000) < A1 (5000) < A2 (8000)
    let adj_spec = serde_json::json!({
        "$type": "RPG.GameCore.TargetSequence",
        "Sequence": [
            {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
            {"$type": "RPG.GameCore.TargetMapActionBarAdjoinEntityList", "ContainsSource": false, "LessMaxCount": {"FixedValue": {"Value": 1}}, "GreaterMaxCount": {"FixedValue": {"Value": 1}}}
        ]
    });
    let adj = resolve_target_type(&world, Some(&adj_spec), &ctx);
    assert_eq!(adj, vec!["E1".to_string(), "A2".to_string()]);
}

#[test]
fn test_batch2_missing_operators_semantics() {
    let mut world = BattleWorld::new();
    let mut a1 = Entity::new(EntityId(1), "A1", 100.0, 1000.0, false);
    a1.distance_remaining = 5000.0;
    a1.element = "Fire".to_string();
    let mut a2 = Entity::new(EntityId(2), "A2", 100.0, 1000.0, false);
    a2.distance_remaining = 8000.0;
    a2.element = "Ice".to_string();
    let mut a3 = Entity::new(EntityId(3), "A3", 100.0, 1000.0, false);
    a3.distance_remaining = 3000.0;
    a3.element = "Fire".to_string();
    let mut e1 = Entity::new(EntityId(4), "E1", 100.0, 1000.0, true);
    e1.distance_remaining = 2000.0;
    e1.weaknesses = vec!["Fire".to_string()];
    world.add_entity(a1);
    world.add_entity(a2);
    world.add_entity(a3);
    world.add_entity(e1);
    world
        .entity_dynamics
        .insert_str("A1", dotnet_hash("DamageCarry"), 5.0);
    world
        .entity_dynamics
        .insert_str("A2", dotnet_hash("DamageCarry"), 10.0);
    world
        .entity_dynamics
        .insert_str("A3", dotnet_hash("DamageCarry"), 5.0);
    world.sync_views();

    let mut ctx = ExecutionContext::new("A1", "TestAbility");
    ctx.skill_target_ids = vec!["E1".to_string(), "A2".to_string()];
    ctx.current_skill_type = "Blast".to_string();
    ctx.current_attack_type = "Insert".to_string();
    ctx.param_strings = vec!["ExtraTag".to_string()];

    // TargetCompute Minus / Union / Intersect
    let minus_spec = serde_json::json!({
        "$type": "RPG.GameCore.TargetCompute",
        "ComputeType": "Minus",
        "Targets": [
            {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllLightTeam"},
            {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"}
        ]
    });
    assert_eq!(
        resolve_target_type(&world, Some(&minus_spec), &ctx),
        vec!["A2".to_string(), "A3".to_string()]
    );

    let inter_spec = serde_json::json!({
        "$type": "RPG.GameCore.TargetCompute",
        "ComputeType": "Intersect",
        "Targets": [
            {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllLightTeam"},
            {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"}
        ]
    });
    assert_eq!(
        resolve_target_type(&world, Some(&inter_spec), &ctx),
        vec!["A1".to_string()]
    );

    // TargetFilterTargetType
    let flt_spec = serde_json::json!({
        "$type": "RPG.GameCore.TargetSequence",
        "Sequence": [
            {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllLightTeam"},
            {"$type": "RPG.GameCore.TargetFilterTargetType", "ExcludeTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"}}
        ]
    });
    assert_eq!(
        resolve_target_type(&world, Some(&flt_spec), &ctx),
        vec!["A2".to_string(), "A3".to_string()]
    );

    // TargetSortByActionOrder
    let ao_spec = serde_json::json!({
        "$type": "RPG.GameCore.TargetSequence",
        "Sequence": [
            {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllLightTeam"},
            {"$type": "RPG.GameCore.TargetSortByActionOrder"}
        ]
    });
    assert_eq!(
        resolve_target_type(&world, Some(&ao_spec), &ctx),
        vec!["A3".to_string(), "A1".to_string(), "A2".to_string()]
    );

    // TargetSortSequence: AITag (clamped to 5) then WeaknessMatch (Fire) then ActionOrder (A3 < A1)
    let seq_sort_spec = serde_json::json!({
        "$type": "RPG.GameCore.TargetSequence",
        "Sequence": [
            {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllLightTeam"},
            {
                "$type": "RPG.GameCore.TargetSortSequence",
                "SortSequence": [
                    {"$type": "RPG.GameCore.TargetSortByAITag", "AITagKey": "DamageCarry", "HighestFirst": true, "MaxClamp": {"FixedValue": {"Value": 5}}},
                    {"$type": "RPG.GameCore.TargetSortByWeaknessMatch", "Defenders": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllEnemy"}, "MatchFirst": true},
                    {"$type": "RPG.GameCore.TargetSortByActionOrder"}
                ]
            }
        ]
    });
    assert_eq!(
        resolve_target_type(&world, Some(&seq_sort_spec), &ctx),
        vec!["A3".to_string(), "A1".to_string(), "A2".to_string()]
    );

    // TargetMapSkillTarget & TargetMapSkillSubTarget
    let st_spec = serde_json::json!({
        "$type": "RPG.GameCore.TargetSequence",
        "Sequence": [
            {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
            {"$type": "RPG.GameCore.TargetMapSkillTarget"}
        ]
    });
    assert_eq!(resolve_target_type(&world, Some(&st_spec), &ctx), vec!["E1".to_string()]);
    let sst_spec = serde_json::json!({
        "$type": "RPG.GameCore.TargetSequence",
        "Sequence": [
            {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
            {"$type": "RPG.GameCore.TargetMapSkillSubTarget"}
        ]
    });
    assert_eq!(resolve_target_type(&world, Some(&sst_spec), &ctx), vec!["A2".to_string()]);

    // ByCheckInsertAction & ByCurrentSkillEffect
    assert!(eval_predicate(
        &world,
        Some(&serde_json::json!({
            "$type": "RPG.GameCore.ByCheckInsertAction",
            "ActionTypeIs": "Insert",
            "CasterIs": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
            "CustomTagIs": "ExtraTag",
            "Selection": "Executing"
        })),
        &ctx
    )
    .unwrap());
    assert!(eval_predicate(
        &world,
        Some(&serde_json::json!({
            "$type": "RPG.GameCore.ByCurrentSkillEffect",
            "SkillEffectList": ["Blast", "AoEAttack"]
        })),
        &ctx
    )
    .unwrap());
    assert!(!eval_predicate(
        &world,
        Some(&serde_json::json!({
            "$type": "RPG.GameCore.ByCurrentSkillEffect",
            "SkillEffectList": ["Support"]
        })),
        &ctx
    )
    .unwrap());

    // SetDynamicValueByBattleTargetID
    world
        .execute_task(
            &serde_json::json!({
                "$type": "RPG.GameCore.SetDynamicValueByBattleTargetID",
                "BattleTargetIDKey": "_BTKey"
            }),
            &mut ctx,
        )
        .unwrap();
    assert_eq!(
        world.entity_dynamics.get_str("A1", dotnet_hash("_BTKey")),
        Some(0.0)
    );
}

#[test]
fn test_batch3_missing_operators_semantics() {
    let mut world = BattleWorld::new();
    let mut a1 = Entity::new(EntityId(1), "A1", 100.0, 1000.0, false);
    a1.element = "Fire".to_string();
    let mut e1 = Entity::new(EntityId(2), "E1", 100.0, 2000.0, true);
    e1.monster_id = 1005013;
    e1.weaknesses = vec!["Fire".to_string()];
    let mut e2 = Entity::new(EntityId(3), "E2", 100.0, 1500.0, true);
    e2.monster_id = 1005013;
    world.add_entity(a1);
    world.add_entity(e1);
    world.add_entity(e2);
    world.sync_views();

    let mut ctx = ExecutionContext::new("A1", "StageAbility");
    ctx.change_reason = "CasterDead".to_string();
    ctx.damage_tags = vec!["AdditionalDamage".to_string()];

    // VersusBar lifecycle
    world
        .execute_task(&serde_json::json!({"$type": "RPG.GameCore.SetVersusBar"}), &mut ctx)
        .unwrap();
    world
        .execute_task(
            &serde_json::json!({
                "$type": "RPG.GameCore.ModifyVersusBarProperty",
                "Team": "TeamLight",
                "ModifyOp": "Add",
                "ModifyValue": {"FixedValue": {"Value": 25}}
            }),
            &mut ctx,
        )
        .unwrap();
    assert_eq!(world.versus_bar.light_progress, 75.0);
    // Lock blocks edits until IsUnlock=true
    world
        .execute_task(&serde_json::json!({"$type": "RPG.GameCore.LockVersusBar"}), &mut ctx)
        .unwrap();
    world
        .execute_task(
            &serde_json::json!({
                "$type": "RPG.GameCore.ModifyVersusBarProperty",
                "Team": "TeamLight",
                "ModifyOp": "Set",
                "ModifyValue": {"FixedValue": {"Value": 10}}
            }),
            &mut ctx,
        )
        .unwrap();
    assert_eq!(world.versus_bar.light_progress, 75.0);
    world
        .execute_task(
            &serde_json::json!({"$type": "RPG.GameCore.LockVersusBar", "IsUnlock": true}),
            &mut ctx,
        )
        .unwrap();
    world
        .execute_task(
            &serde_json::json!({
                "$type": "RPG.GameCore.SetDynamicValueByVersusBar",
                "DynamicKey": "LightProgress",
                "Team": "TeamLight"
            }),
            &mut ctx,
        )
        .unwrap();
    world
        .execute_task(
            &serde_json::json!({
                "$type": "RPG.GameCore.SetDynamicValueByVersusBar",
                "DynamicKey": "LightRatio",
                "Team": "TeamLight",
                "ValueType": "ExRatio"
            }),
            &mut ctx,
        )
        .unwrap();
    assert_eq!(
        world.entity_dynamics.get_str("A1", dotnet_hash("LightProgress")),
        Some(75.0)
    );
    assert_eq!(
        world.entity_dynamics.get_str("A1", dotnet_hash("LightRatio")),
        Some(0.75)
    );

    // MechanismBar
    world
        .execute_task(
            &serde_json::json!({"$type": "RPG.GameCore.ChangeMechanismBarValue", "ID": 4, "DeltaValue": 2}),
            &mut ctx,
        )
        .unwrap();
    assert_eq!(world.mechanism_bars.get(&4).copied(), Some(2.0));

    // SetDynamicValueByTotalHPFromMonsterID
    world
        .execute_task(
            &serde_json::json!({
                "$type": "RPG.GameCore.SetDynamicValueByTotalHPFromMonsterID",
                "DynamicKey": "SumHP",
                "MonsterID": {"FixedValue": {"Value": 1005013}}
            }),
            &mut ctx,
        )
        .unwrap();
    assert_eq!(
        world.entity_dynamics.get_str("A1", dotnet_hash("SumHP")),
        Some(3500.0)
    );

    // Predicates (run before enemies leave the stage)
    assert!(eval_predicate(
        &world,
        Some(&serde_json::json!({
            "$type": "RPG.GameCore.ByIsEnemy",
            "TargetTypeA": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
            "TargetTypeB": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllEnemy"}
        })),
        &ctx
    )
    .unwrap());
    assert!(eval_predicate(
        &world,
        Some(&serde_json::json!({
            "$type": "RPG.GameCore.ByTargetIsStanceWeakForCurrentHit",
            "AttackerType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllEnemy"}
        })),
        &ctx
    )
    .unwrap());
    assert!(eval_predicate(
        &world,
        Some(&serde_json::json!({
            "$type": "RPG.GameCore.ByCheckModifierDeathSource",
            "DeathSource": "CasterDead"
        })),
        &ctx
    )
    .unwrap());
    assert!(eval_predicate(
        &world,
        Some(&serde_json::json!({"$type": "RPG.GameCore.ByIsIndirectDamage"})),
        &ctx
    )
    .unwrap());

    // CharacterLeaveStage + TargetFetchUnstageTarget
    world
        .execute_task(
            &serde_json::json!({
                "$type": "RPG.GameCore.CharacterLeaveStage",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllEnemy"}
            }),
            &mut ctx,
        )
        .unwrap();
    let unstaged = resolve_target_type(
        &world,
        Some(&serde_json::json!({
            "$type": "RPG.GameCore.TargetSequence",
            "Sequence": [
                {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllEnemy"},
                {"$type": "RPG.GameCore.TargetFetchUnstageTarget", "ReasonKey": "Vanish"}
            ]
        })),
        &ctx,
    );
    assert_eq!(unstaged, vec!["E1".to_string(), "E2".to_string()]);
}

#[test]
fn test_batch4_obfuscated_operators_semantics() {
    let mut world = BattleWorld::new();
    let a1 = Entity::new(EntityId(1), "A1", 100.0, 1000.0, false);
    world.add_entity(a1);
    world.sync_views();

    // Add a modifier with life_time = 2 on A1 for IDNEFFCGFFL test
    std::sync::Arc::make_mut(&mut world.bundle)
        .load_ability_json(
            "AddElationEchoPoint",
            r#"{"Modifiers":{"MBattleEvent_Elation_ElationEchoPointBuff":{"Stacking":"Replace"}}}"#,
        )
        .unwrap();
    world.modifier_engine.add_modifier(
        &world.bundle,
        crate::vm::modifier_engine::AddModifierParams {
            owner_id: "A1",
            caster_id: "A1",
            mod_name: "MBattleEvent_Elation_ElationEchoPointBuff",
            ability_name: "AddElationEchoPoint",
            life_time: Some(2.0),
            ..Default::default()
        },
        |_| 0.0,
    );

    let mut ctx = ExecutionContext::new("A1", "AddElationEchoPoint");
    ctx.param_entity_id = Some("A1".to_string());
    ctx.damage_tags = vec!["DirtyHPDamage".to_string()];
    ctx.change_reason = "PierceCost".to_string();

    // EPJLDNFONEE
    assert!(eval_predicate(
        &world,
        Some(&serde_json::json!({
            "$type": "EPJLDNFONEE",
            "LJKFAPCKIHF": ["DirtyHPDamage"]
        })),
        &ctx
    )
    .unwrap());
    assert!(!eval_predicate(
        &world,
        Some(&serde_json::json!({
            "$type": "EPJLDNFONEE",
            "LJKFAPCKIHF": ["OtherTag"]
        })),
        &ctx
    )
    .unwrap());

    // IMNNDJAAKBC
    assert!(!eval_predicate(
        &world,
        Some(&serde_json::json!({"$type": "IMNNDJAAKBC"})),
        &ctx
    )
    .unwrap());
    world.in_elation_time = true;
    assert!(eval_predicate(
        &world,
        Some(&serde_json::json!({"$type": "IMNNDJAAKBC"})),
        &ctx
    )
    .unwrap());

    // KKGGBIEDPKJ
    assert!(eval_predicate(
        &world,
        Some(&serde_json::json!({
            "$type": "KKGGBIEDPKJ",
            "GMPGDEINODK": "PierceCost"
        })),
        &ctx
    )
    .unwrap());

    // JCBAIKOADID
    assert!(!eval_predicate(
        &world,
        Some(&serde_json::json!({"$type": "JCBAIKOADID"})),
        &ctx
    )
    .unwrap());

    // IDNEFFCGFFL (reads LifeTime of modifier into ContextTaskTemplate local_dynamics)
    world
        .execute_task(
            &serde_json::json!({
                "$type": "IDNEFFCGFFL",
                "ACBKMOPHPLE": "LifeTime",
                "AMEKHLANFKP": "ContextTaskTemplate",
                "FHLJGDGMMHK": "_FinalLifeTime",
                "HILNFHCPEAD": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                "IFNAGLOMHBK": {"Value": "MBattleEvent_Elation_ElationEchoPointBuff"}
            }),
            &mut ctx,
        )
        .unwrap();
    assert_eq!(
        ctx.local_dynamics.get(&dotnet_hash("_FinalLifeTime")).copied(),
        Some(2.0)
    );

    // BDDPLIAEAIN (ModifyElationEchoPoint on __LEVEL__)
    world
        .execute_task(
            &serde_json::json!({
                "$type": "BDDPLIAEAIN",
                "FHLJGDGMMHK": {"Value": "ElationEchoPoint"},
                "FKCKKFALPBK": "Add",
                "KHBBNDBJAFK": {"FixedValue": {"Value": 3.0}}
            }),
            &mut ctx,
        )
        .unwrap();
    assert_eq!(
        world
            .entity_dynamics
            .get_str("__LEVEL__", dotnet_hash("ElationEchoPoint")),
        Some(3.0)
    );
}

#[test]
fn test_track_action_tags_records_include_template_only_when_enabled() {
    let mut world = BattleWorld::new();
    let mut bundle = crate::vm::ir::CompiledAbilityBundle::new();
    bundle
        .global_templates
        .insert("Test_GrandPrize".to_string(), std::sync::Arc::from([]));
    bundle
        .compiled_global_templates
        .insert("Test_GrandPrize".to_string(), std::sync::Arc::from([]));
    world.bundle = std::sync::Arc::new(bundle);

    let mut ctx = ExecutionContext::new("UnitA".to_string(), "Ab".to_string());
    let task = serde_json::json!({
        "$type": "RPG.GameCore.IncludeTaskListTemplate",
        "Name": "Test_GrandPrize"
    });

    // Disabled by default -> zero tags recorded.
    assert!(!world.track_action_tags);
    world.execute_task(&task, &mut ctx).unwrap();
    assert!(world.action_template_tags.is_empty());

    // Enabled -> template name captured without duplicates.
    world.track_action_tags = true;
    world.execute_task(&task, &mut ctx).unwrap();
    world.execute_task(&task, &mut ctx).unwrap();
    assert_eq!(world.action_template_tags, vec!["Test_GrandPrize".to_string()]);
}

#[test]
fn test_hp_shared_no_sub_die_floor_and_propagate_metadata() {
    let mut world = BattleWorld::new();
    world.crit_mode = CritMode::Never;

    let mut hero = Entity::new(EntityId(1), "Hero", 120.0, 3000.0, false);
    hero.base_atk = 5000.0;
    hero.element = "Fire".to_string();
    world.add_entity(hero);

    let mut boss = Entity::new(EntityId(2), "Boss", 100.0, 1000.0, true);
    boss.max_phase = 2;
    boss.monster_phase = 1;
    boss.locked_hp_thresholds.insert("lock".to_string(), 100.0);
    world.add_entity(boss);

    let mut sub = Entity::new(EntityId(3), "SubPart", 100.0, 100.0, true);
    sub.max_phase = 2;
    sub.monster_phase = 1;
    world.add_entity(sub);

    world.hp_shared_no_sub_die.insert("SubPart".to_string());

    // Direct lethal LoseHP on no-sub-die multi-phase subtarget clamps to 0.001 and never enters PhaseLimbo
    let mut ctx = ExecutionContext::new("Hero".to_string(), "TestMod".to_string());
    world
        .execute_task(
            &serde_json::json!({
                "$type": "RPG.GameCore.LoseHP",
                "TargetType": {"Alias": "AllEnemy"},
                "DamageValue": {"FixedValue": {"Value": 5000.0}}
            }),
            &mut ctx,
        )
        .unwrap();
    let sub_after = world.get_entity("SubPart").unwrap();
    assert!((sub_after.current_hp - 0.001).abs() < 1e-9);
    assert!(!sub_after.vm_limbo_pending);

    let ab_json = r#"{
        "OnStart": [],
        "Modifiers": {
            "M_BossWatch": {
                "_CallbackList": [
                    {
                        "Event": "OnLockHPThresholdReached",
                        "CallbackConfig": [{
                            "$type": "RPG.GameCore.SetDynamicValue",
                            "TargetType": {"Alias": "ModifierOwnerEntity"},
                            "DynamicKey": {"Value": "HitLock"},
                            "Value": {"FixedValue": {"Value": 1.0}}
                        }]
                    },
                    {
                        "Event": "OnHPChange",
                        "CallbackConfig": [{
                            "$type": "RPG.GameCore.SetDynamicValue",
                            "TargetType": {"Alias": "ModifierOwnerEntity"},
                            "DynamicKey": {"Value": "SawHPChange"},
                            "Value": {"FixedValue": {"Value": 1.0}}
                        }]
                    }
                ]
            },
            "M_HeroWatch": {
                "_CallbackList": [{
                    "Event": "OnHPChange",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.PredicateTaskList",
                        "Predicate": {"$type": "RPG.GameCore.ByAttackType", "AttackType": "Ultra"},
                        "SuccessTaskList": [{
                            "$type": "RPG.GameCore.SetDynamicValue",
                            "TargetType": {"Alias": "ModifierOwnerEntity"},
                            "DynamicKey": {"Value": "SawUltra"},
                            "Value": {"FixedValue": {"Value": 1.0}}
                        }]
                    }]
                }]
            }
        }
    }"#;
    world.bundle_mut().load_ability_json("TestAb", ab_json).unwrap();
    world.grant_modifier_simple("Boss", "Boss", "M_BossWatch").unwrap();
    world.get_entity_mut("Boss").unwrap().current_hp = 1000.0;
    world
        .hp_shared_groups
        .insert("SubPart".to_string(), "Boss".to_string());

    // Direct propagate_hp_shared_group_with_floor respects locked HP floor & triggers OnLockHPThresholdReached
    let loss = world
        .propagate_hp_shared_group_with_floor("SubPart", 2000.0, "Hero", "Normal", false)
        .unwrap();
    assert!((loss - 900.0).abs() < 1e-9);
    assert!((world.get_entity("Boss").unwrap().current_hp - 100.0).abs() < 1e-9);
    assert!(!world.get_entity("Boss").unwrap().vm_limbo_pending);
    assert_eq!(
        world.entity_dynamics.get_str("Boss", dotnet_hash("HitLock")),
        Some(1.0)
    );
    assert_eq!(
        world.entity_dynamics.get_str("Boss", dotnet_hash("SawHPChange")),
        Some(1.0)
    );

    // Clear lock -> lethal shared damage sets PhaseLimbo at 0.0 HP without pushing pending_dying_entities
    world.get_entity_mut("Boss").unwrap().locked_hp_thresholds.clear();
    world
        .propagate_hp_shared_group_with_floor("SubPart", 500.0, "Hero", "Ultra", false)
        .unwrap();
    let boss_limbo = world.get_entity("Boss").unwrap();
    assert_eq!(boss_limbo.current_hp, 0.0);
    assert!(boss_limbo.vm_limbo_pending);
    assert!(world.pending_dying_entities.is_empty());
    assert!((world.get_entity("SubPart").unwrap().current_hp - 0.001).abs() < 1e-9);

    // emit_hp_change forwards attack_type and omits AttackerID when attacker_id is empty
    world.get_entity_mut("Hero").unwrap().current_hp = 2000.0;
    world.grant_modifier_simple("Hero", "Hero", "M_HeroWatch").unwrap();
    world.emit_hp_change("Hero", -10.0, Some(""), "Ultra", true).unwrap();
    assert_eq!(
        world.entity_dynamics.get_str("Hero", dotnet_hash("SawUltra")),
        Some(1.0)
    );
}

#[test]
fn test_dispel_only_alive_and_exit_break_vs_reset_stance_and_force_ctrl() {
    let mut world = BattleWorld::new();
    let ab_json = r#"{
        "OnStart": [],
        "Modifiers": {
            "M_Buff": { "BehaviorFlagList": ["Buff"] },
            "M_Endurance": { "BehaviorFlagList": ["Endurance"] },
            "M_PlainCtrl": { "BehaviorFlagList": ["STAT_CTRL"] },
            "M_ForceCtrl": { "BehaviorFlagList": ["STAT_CTRL", "STAT_ForceControl"] }
        }
    }"#;
    world.bundle_mut().load_ability_json("Ab", ab_json).unwrap();

    let mut mob = Entity::new(EntityId(1), "Mob", 100.0, 1000.0, true);
    mob.max_toughness = 120.0;
    mob.current_toughness = 60.0;
    mob.vm_limbo_pending = true;
    world.add_entity(mob);

    world.grant_modifier_simple("Mob", "Mob", "M_Buff").unwrap();
    let mut ctx = ExecutionContext::new("Mob".to_string(), "Ab".to_string());

    // DispelStatus default OnlyAlive=true skips PhaseLimbo entity
    world
        .execute_task(
            &serde_json::json!({
                "$type": "RPG.GameCore.DispelStatus",
                "TargetType": {"Alias": "Caster"},
                "BehaviorFlags": ["Buff"]
            }),
            &mut ctx,
        )
        .unwrap();
    assert!(world.modifier_engine.has_modifier("Mob", "M_Buff", None));

    // OnlyAlive=false dispels PhaseLimbo entity
    world
        .execute_task(
            &serde_json::json!({
                "$type": "RPG.GameCore.DispelStatus",
                "TargetType": {"Alias": "Caster"},
                "BehaviorFlags": ["Buff"],
                "OnlyAlive": false
            }),
            &mut ctx,
        )
        .unwrap();
    assert!(!world.modifier_engine.has_modifier("Mob", "M_Buff", None));

    // ExitBreakState is no-op when not broken (toughness=60/120); ResetStance restores to 120
    world.get_entity_mut("Mob").unwrap().vm_limbo_pending = false;
    world
        .execute_task(
            &serde_json::json!({
                "$type": "RPG.GameCore.ExitBreakState",
                "TargetType": {"Alias": "Caster"}
            }),
            &mut ctx,
        )
        .unwrap();
    assert!((world.get_entity("Mob").unwrap().current_toughness - 60.0).abs() < 1e-9);

    world
        .execute_task(
            &serde_json::json!({
                "$type": "RPG.GameCore.ResetStance",
                "TargetType": {"Alias": "Caster"}
            }),
            &mut ctx,
        )
        .unwrap();
    assert!((world.get_entity("Mob").unwrap().current_toughness - 120.0).abs() < 1e-9);

    // STAT_ForceControl bypasses Endurance while plain STAT_CTRL is blocked
    world.grant_modifier_simple("Mob", "Mob", "M_Endurance").unwrap();
    world.grant_modifier_simple("Mob", "Mob", "M_PlainCtrl").unwrap();
    assert!(!world.modifier_engine.has_modifier("Mob", "M_PlainCtrl", None));
    world.grant_modifier_simple("Mob", "Mob", "M_ForceCtrl").unwrap();
    assert!(world.modifier_engine.has_modifier("Mob", "M_ForceCtrl", None));
}

#[test]
fn test_endurance_enemy_logic_only_and_flag_501_clear_ctrl() {
    let mut world = BattleWorld::new();
    let ab_json = r#"{
        "OnStart": [],
        "Modifiers": {
            "M_Debuff": { "StatusType": "Debuff", "BehaviorFlagList": ["STAT_DefenceDown"] },
            "M_PlainCtrl": { "StatusType": "Debuff", "BehaviorFlagList": ["STAT_CTRL", "DisableAction"] },
            "M_ForceCtrl": { "StatusType": "Debuff", "BehaviorFlagList": ["STAT_CTRL", "STAT_ForceControl"] },
            "M_ImmuneCtrl": { "BehaviorFlagList": ["EnduranceEnemyLogicOnly", 501] },
            "M_DispelFired": {},
            "M_ListenDispel": {
                "_CallbackList": [{
                    "Event": "OnListenModifierDispel",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.AddModifier",
                        "TargetType": { "Alias": "ParamEntity" },
                        "ModifierName": { "Value": "M_DispelFired" }
                    }]
                }]
            }
        }
    }"#;
    world.bundle_mut().load_ability_json("Ab", ab_json).unwrap();
    world.add_entity(Entity::new(EntityId(1), "Ally1", 100.0, 1000.0, false));
    world.add_entity(Entity::new(EntityId(2), "Ally2", 100.0, 1000.0, false));
    world.add_entity(Entity::new(EntityId(3), "Enemy", 100.0, 1000.0, true));

    // Pre-apply dispel listener, regular debuff, plain CTRL, and ForceControl
    world.grant_modifier_simple("Ally2", "Ally2", "M_ListenDispel").unwrap();
    world.grant_modifier_simple("Ally1", "Enemy", "M_Debuff").unwrap();
    world.grant_modifier_simple("Ally1", "Enemy", "M_PlainCtrl").unwrap();
    world.grant_modifier_simple("Ally1", "Enemy", "M_ForceCtrl").unwrap();
    assert!(world.modifier_engine.has_modifier("Ally1", "M_Debuff", None));
    assert!(world.modifier_engine.has_modifier("Ally1", "M_PlainCtrl", None));
    assert!(world.modifier_engine.has_modifier("Ally1", "M_ForceCtrl", None));

    // Applying flag 501 clears plain CTRL, emits OnListenModifierDispel, and preserves non-CTRL debuffs and ForceControl
    world.grant_modifier_simple("Ally1", "Ally2", "M_ImmuneCtrl").unwrap();
    assert!(world.modifier_engine.has_modifier("Ally1", "M_Debuff", None));
    assert!(!world.modifier_engine.has_modifier("Ally1", "M_PlainCtrl", None));
    assert!(world.modifier_engine.has_modifier("Ally1", "M_ForceCtrl", None));
    assert!(world.modifier_engine.has_modifier("Ally1", "M_DispelFired", None));

    // EnduranceEnemyLogicOnly blocks opposing-team plain CTRL, allows same-team and ForceControl
    world.grant_modifier_simple("Ally1", "Enemy", "M_PlainCtrl").unwrap();
    assert!(!world.modifier_engine.has_modifier("Ally1", "M_PlainCtrl", None));
    world.grant_modifier_simple("Ally1", "Ally2", "M_PlainCtrl").unwrap();
    assert!(world.modifier_engine.has_modifier("Ally1", "M_PlainCtrl", None));
}

#[test]
fn test_reinit_base_speed_target_sort_and_merged_limbo_defer() {
    let mut world = BattleWorld::new();
    let mut a = Entity::new(EntityId(1), "A", 100.0, 500.0, false);
    a.initial_override_base_speed = 100.0;
    world.add_entity(a);
    let b = Entity::new(EntityId(2), "B", 120.0, 200.0, false);
    world.add_entity(b);

    let mut ctx = ExecutionContext::new("A".to_string(), "Ab".to_string());
    world
        .execute_task(
            &serde_json::json!({
                "$type": "RPG.GameCore.ReinitProperty",
                "TargetType": {"Alias": "Caster"},
                "Property": "BaseSpeed",
                "InitValue": {"FixedValue": {"Value": 150.0}}
            }),
            &mut ctx,
        )
        .unwrap();
    let ea = world.get_entity("A").unwrap();
    assert!((ea.base_speed - 150.0).abs() < 1e-9);
    assert!((ea.base_white_speed - 150.0).abs() < 1e-9);
    assert!((ea.initial_override_base_speed - 150.0).abs() < 1e-9);

    // TargetSortByProperty defaults to ascending (HighestFirst=false) and accepts Property alias
    let sort_spec = serde_json::json!({
        "$type": "RPG.GameCore.TargetSequence",
        "Sequence": [
            {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllTeamMember"},
            {"$type": "RPG.GameCore.TargetSortByProperty", "Property": "CurrentHP"}
        ]
    });
    assert_eq!(
        resolve_target_type(&world, Some(&sort_spec), &ctx),
        vec!["B".to_string(), "A".to_string()]
    );

    // merged_attack_scope_active defers flush_pending_limbo
    world.get_entity_mut("A").unwrap().vm_limbo_pending = true;
    world.merged_attack_scope_active = true;
    world.flush_pending_limbo().unwrap();
    assert!(world.get_entity("A").unwrap().vm_limbo_pending);
}

#[test]
fn test_wave_stage_count_formation_index_redirect_delay_and_sp_tag() {
    let mut world = BattleWorld::new();
    world.current_wave = 2;
    let mut a = Entity::new(EntityId(1), "A", 100.0, 500.0, false);
    a.formation_index = Some(3);
    a.distance_remaining = 5000.0;
    world.add_entity(a);
    let mut b = Entity::new(EntityId(2), "B", 100.0, 500.0, false);
    b.distance_remaining = 5000.0;
    world.add_entity(b);
    let mut ctx = ExecutionContext::new("A", "TestAb");

    // SetDynamicValueByWaveStageCount uses WriteToKey
    let wave_task = serde_json::json!({
        "$type": "RPG.GameCore.SetDynamicValueByWaveStageCount",
        "WriteToKey": "MDF_WaveStageCount",
        "ContextScope": "ContextCaster"
    });
    world.execute_task(&wave_task, &mut ctx).unwrap();
    assert!(
        (world
            .entity_dynamics
            .get_str("A", dotnet_hash("MDF_WaveStageCount"))
            .unwrap_or(0.0)
            - 2.0)
            .abs()
            < 1e-9
    );

    // SetDynamicValueByFormationIndex reads entity.formation_index
    let fi_task = serde_json::json!({
        "$type": "RPG.GameCore.SetDynamicValueByFormationIndex",
        "DynamicKey": "_enemyIndex",
        "ContextScope": "ContextCaster",
        "ReadTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"}
    });
    world.execute_task(&fi_task, &mut ctx).unwrap();
    assert!(
        (world
            .entity_dynamics
            .get_str("A", dotnet_hash("_enemyIndex"))
            .unwrap_or(0.0)
            - 3.0)
            .abs()
            < 1e-9
    );

    // RedirectActionDelayChange routes ModifyActionDelay from A -> B until cancelled
    let redir = serde_json::json!({
        "$type": "RPG.GameCore.RedirectActionDelayChange",
        "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
        "ToTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllTeamMember - Caster"}
    });
    world.execute_task(&redir, &mut ctx).unwrap();
    let delay_task = serde_json::json!({
        "$type": "RPG.GameCore.ModifyActionDelay",
        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
        "AddNormalizedValue": {"IsDynamic": false, "FixedValue": {"Value": -0.25}}
    });
    world.execute_task(&delay_task, &mut ctx).unwrap();
    assert!((world.get_entity("A").unwrap().distance_remaining - 5000.0).abs() < 1e-6);
    assert!((world.get_entity("B").unwrap().distance_remaining - 2500.0).abs() < 1e-6);

    let cancel = serde_json::json!({
        "$type": "RPG.GameCore.RedirectActionDelayChange",
        "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
        "IsCancel": true
    });
    world.execute_task(&cancel, &mut ctx).unwrap();
    world.execute_task(&delay_task, &mut ctx).unwrap();
    assert!((world.get_entity("A").unwrap().distance_remaining - 2500.0).abs() < 1e-6);

    // ByCompareSPChangeTag matches (EnumIndex, Value) pairs on ctx.sp_change_tags
    let sp_pred = serde_json::json!({
        "$type": "RPG.GameCore.ByCompareSPChangeTag",
        "TagList": [{"EnumIndex": 6, "Value": 1}]
    });
    assert!(!eval_predicate(&world, Some(&sp_pred), &ctx).unwrap());
    ctx.sp_change_tags.push((6, 1));
    assert!(eval_predicate(&world, Some(&sp_pred), &ctx).unwrap());

    // LAJIKDENEOO honors FKCKKFALPBK = "Set" (vs default "Add")
    let add_energy = serde_json::json!({
        "$type": "LAJIKDENEOO",
        "HILNFHCPEAD": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
        "FHLJGDGMMHK": "_EnergyBar_CurrentValue",
        "AJHHCOHFIFA": {"IsDynamic": false, "FixedValue": {"Value": 42.0}}
    });
    let set_energy = serde_json::json!({
        "$type": "LAJIKDENEOO",
        "HILNFHCPEAD": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
        "FHLJGDGMMHK": "_EnergyBar_CurrentValue",
        "AJHHCOHFIFA": {"IsDynamic": false, "FixedValue": {"Value": 0.0}},
        "FKCKKFALPBK": "Set"
    });
    world.execute_task(&add_energy, &mut ctx).unwrap();
    assert!(
        (world
            .entity_dynamics
            .get_str("A", dotnet_hash("_EnergyBar_CurrentValue"))
            .unwrap_or(-1.0)
            - 42.0)
            .abs()
            < 1e-9
    );
    world.execute_task(&set_energy, &mut ctx).unwrap();
    assert!(
        world
            .entity_dynamics
            .get_str("A", dotnet_hash("_EnergyBar_CurrentValue"))
            .unwrap_or(-1.0)
            .abs()
            < 1e-9
    );
}

#[test]
fn test_turn_action_entity_skill_target_alias() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Hero", 120.0, 1000.0, false));
    world.add_entity(Entity::new(EntityId(2), "Boss", 100.0, 1000.0, true));
    world.current_turn_skill_targets = vec!["Boss".to_string()];
    world.sync_views_fast();

    let ctx = ExecutionContext::new("Hero".to_string(), "".to_string());
    assert!(ctx.skill_target_ids.is_empty());
    let spec = serde_json::json!({
        "$type": "RPG.GameCore.TargetAlias",
        "Alias": "TurnActionEntitySkillTarget"
    });
    assert_eq!(
        resolve_target_type(&world, Some(&spec), &ctx),
        vec!["Boss".to_string()]
    );
}

#[test]
fn test_exit_break_state_mid_attack_defers_tdr_restore() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Hero", 120.0, 1000.0, false));
    let mut boss = Entity::new(EntityId(2), "Boss", 100.0, 1000.0, true);
    boss.max_toughness = 180.0;
    boss.current_toughness = 0.0;
    boss.is_broken = true;
    boss.toughness_dmg_reduction = 0.10;
    world.add_entity(boss);

    let mut side = Entity::new(EntityId(3), "SideEnemy", 100.0, 1000.0, true);
    side.max_toughness = 180.0;
    side.current_toughness = 0.0;
    side.is_broken = true;
    side.toughness_dmg_reduction = 0.10;
    world.add_entity(side);

    world.in_after_attack = true;
    world.settling_attack_targets = vec!["Boss".to_string()];
    let mut ctx = ExecutionContext::new("Hero".to_string(), "".to_string());
    let task = serde_json::json!({
        "$type": "RPG.GameCore.ExitBreakState",
        "TargetType": {
            "$type": "RPG.GameCore.TargetAlias",
            "Alias": "AllEnemy"
        },
        "CancelRecoverAnim": true
    });
    world.execute_task(&task, &mut ctx).unwrap();

    let boss_mid = world.get_entity("Boss").unwrap();
    assert!(!boss_mid.is_broken);
    assert!((boss_mid.current_toughness - 180.0).abs() < 1e-6);
    assert!((boss_mid.toughness_dmg_reduction - 0.0).abs() < 1e-9);

    let side_mid = world.get_entity("SideEnemy").unwrap();
    assert!(!side_mid.is_broken);
    assert!((side_mid.current_toughness - 180.0).abs() < 1e-6);
    assert!((side_mid.toughness_dmg_reduction - 0.10).abs() < 1e-9);

    world.in_after_attack = false;
    world.settling_attack_targets.clear();
    world.pending_after_attack = Some(PendingAfterAttack {
        attacker_id: "Hero".to_string(),
        ability_name: String::new(),
        target_ids: vec!["Boss".to_string()],
        attack_type: "Normal".to_string(),
        skill_type: "Normal".to_string(),
        total_damage: 0.0,
        base_ddata: FxHashMap::default(),
    });
    world.settle_attack_boundary().unwrap();

    let boss_after = world.get_entity("Boss").unwrap();
    assert!((boss_after.toughness_dmg_reduction - 0.10).abs() < 1e-9);
}

#[test]
fn test_multiphase_on_before_mortally_wonded_before_phase_limbo() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Hero", 120.0, 1000.0, false));
    let mut boss = Entity::new(EntityId(2), "Boss", 100.0, 1000.0, true);
    boss.monster_phase = 1;
    boss.max_phase = 2;
    boss.current_hp = 500.0;
    world.add_entity(boss);

    let mut sub = Entity::new(EntityId(3), "Sub", 100.0, 1000.0, true);
    sub.monster_phase = 1;
    sub.max_phase = 2;
    sub.current_hp = 500.0;
    world.add_entity(sub);
    world
        .hp_shared_groups
        .insert("Sub".to_string(), "Boss".to_string());

    let ab_json = r#"{
        "OnStart": [],
        "Modifiers": {
            "M_MortalLock": {
                "_CallbackList": [
                    {
                        "Event": "OnBeforeMortallyWonded",
                        "CallbackConfig": [{
                            "$type": "RPG.GameCore.LockTargetHP",
                            "TargetType": {
                                "$type": "RPG.GameCore.TargetAlias",
                                "Alias": "ModifierOwnerEntity"
                            },
                            "LockKey": "M_Test",
                            "Threshold": {
                                "IsDynamic": false,
                                "FixedValue": { "Value": 1.0 }
                            }
                        }]
                    }
                ]
            }
        }
    }"#;
    world
        .bundle_mut()
        .load_ability_json("TestMortalLock", ab_json)
        .unwrap();
    world
        .grant_modifier_simple("Boss", "Boss", "M_MortalLock")
        .unwrap();

    world
        .propagate_hp_shared_group_with_floor("Sub", 600.0, "Hero", "ElationDamage", false)
        .unwrap();

    let boss_after = world.get_entity("Boss").unwrap();
    assert!((boss_after.current_hp - 1.0).abs() < 1e-6);
    assert!(!boss_after.vm_limbo_pending);
}

#[test]
fn test_use_skill_one_more_records_child_skill_index() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Hero", 120.0, 1000.0, false));
    world.sync_views_fast();

    let mut ctx = ExecutionContext::new("Hero".to_string(), "".to_string());
    let task = serde_json::json!({
        "$type": "RPG.GameCore.UseSkillOneMore",
        "SkillType": "ControlSkill03",
        "ChildSkillIndex": 1
    });
    world.execute_task(&task, &mut ctx).unwrap();

    let refresh = serde_json::json!({
        "$type": "RPG.GameCore.UseSkillOneMore", "SkillType": "ControlSkill01", "RefreshActionType": true
    });
    world.execute_task(&refresh, &mut ctx).unwrap();
    assert_eq!(
        world.pending_use_skill_one_more["Hero"],
        [("ControlSkill03".to_string(), Some(1), false), ("ControlSkill01".to_string(), None, true)]
    );
    assert!(world.scheduler.continuous_action_hold());
}

#[test]
fn test_on_after_skill_use_deferred_during_continuous_action_hold() {
    let mut sim = crate::simulator::TurnSimulator::default();
    sim.world
        .add_entity(Entity::new(EntityId(1), "Hero", 120.0, 1000.0, false));
    sim.world
        .add_entity(Entity::new(EntityId(2), "Boss", 100.0, 1000.0, true));
    let ab_json = r#"{
        "OnStart": [],
        "Modifiers": {
            "M_SelfClearAfterSkill": {
                "_CallbackList": [
                    {
                        "Event": "OnAfterSkillUse",
                        "CallbackConfig": [{
                            "$type": "RPG.GameCore.RemoveSelfModifier"
                        }]
                    }
                ]
            }
        }
    }"#;
    sim.world
        .bundle_mut()
        .load_ability_json("TestNoopSkill", ab_json)
        .unwrap();
    sim.world
        .grant_modifier_simple("Hero", "Hero", "M_SelfClearAfterSkill")
        .unwrap();

    sim.world.scheduler.acquire_continuous_action_hold();
    sim.execute_skill_frame(
        "Hero",
        "TestNoopSkill",
        "Skill21",
        vec!["Boss".to_string()],
        "Ultra",
        "Ultra",
        false,
    )
    .unwrap();
    assert!(sim
        .world
        .modifier_engine
        .has_modifier("Hero", "M_SelfClearAfterSkill", None));

    while sim.world.scheduler.continuous_action_hold() {
        sim.world.scheduler.release_continuous_action_hold();
    }
    sim.execute_skill_frame(
        "Hero",
        "TestNoopSkill",
        "Skill21",
        vec!["Boss".to_string()],
        "Ultra",
        "Ultra",
        false,
    )
    .unwrap();
    assert!(!sim
        .world
        .modifier_engine
        .has_modifier("Hero", "M_SelfClearAfterSkill", None));
}

#[test]
fn test_random_chance_mod_oracle_disambiguates_by_modifier_name() {
    let mut world = BattleWorld::new();
    let mut hero = Entity::new(EntityId(1), "Hero", 120.0, 1000.0, false);
    hero.avatar_id = 9001;
    world.add_entity(hero);
    world.current_av = 50.0;
    world.oracle.random_chance_oracle_enabled = true;
    world.oracle.random_chance_mod_oracle.borrow_mut().extend([
        (50.0, 9001, "M_A".to_string(), true, false),
        (50.0, 9001, "M_B".to_string(), false, false),
        (50.0, 9001, "M_C".to_string(), true, false),
    ]);

    let ab_json = r#"{
        "OnStart": [
            {
                "$type": "RPG.GameCore.PredicateTaskList",
                "Predicate": {
                    "$type": "RPG.GameCore.ByRandomChance",
                    "Chance": {"FixedValue": {"Value": 0.1}}
                },
                "SuccessTaskList": [{
                    "$type": "RPG.GameCore.AddModifier",
                    "ModifierName": {"Value": "M_A"},
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"}
                }]
            },
            {
                "$type": "RPG.GameCore.PredicateTaskList",
                "Predicate": {
                    "$type": "RPG.GameCore.ByRandomChance",
                    "Chance": {"FixedValue": {"Value": 0.9}}
                },
                "SuccessTaskList": [{
                    "$type": "RPG.GameCore.AddModifier",
                    "ModifierName": {"Value": "M_B"},
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"}
                }],
                "FailedTaskList": [{
                    "$type": "RPG.GameCore.PredicateTaskList",
                    "Predicate": {
                        "$type": "RPG.GameCore.ByRandomChance",
                        "Chance": {"FixedValue": {"Value": 0.2}}
                    },
                    "SuccessTaskList": [{
                        "$type": "RPG.GameCore.AddModifier",
                        "ModifierName": {"Value": "M_C"},
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"}
                    }]
                }]
            }
        ],
        "Modifiers": {
            "M_A": {},
            "M_B": {},
            "M_C": {}
        }
    }"#;
    world
        .bundle_mut()
        .load_ability_json("Ab_ChanceMod", ab_json)
        .unwrap();
    let ctx = ExecutionContext::new("Hero", "Ab_ChanceMod");
    world.execute_ability("Ab_ChanceMod", ctx, "OnStart").unwrap();

    assert!(world.modifier_engine.has_modifier("Hero", "M_A", None));
    assert!(!world.modifier_engine.has_modifier("Hero", "M_B", None));
    assert!(world.modifier_engine.has_modifier("Hero", "M_C", None));
}

#[test]
fn test_skill_point_entity_alias_returns_primary_skill_target() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Hero", 120.0, 1000.0, false));
    world.add_entity(Entity::new(EntityId(2), "EnemyA", 100.0, 1000.0, true));
    world.add_entity(Entity::new(EntityId(3), "EnemyB", 100.0, 1000.0, true));

    let spec = serde_json::json!({
        "$type": "RPG.GameCore.TargetAlias",
        "Alias": "SkillPointEntity"
    });
    let mut ctx = ExecutionContext::new("Hero", "Ab_Test");
    world.current_turn_skill_targets = vec!["EnemyA".to_string(), "EnemyB".to_string()];
    assert_eq!(
        resolve_target_type(&world, Some(&spec), &ctx),
        vec!["EnemyA".to_string()]
    );

    world.current_turn_skill_targets.clear();
    ctx.skill_target_ids = vec!["EnemyB".to_string(), "EnemyA".to_string()];
    assert_eq!(
        resolve_target_type(&world, Some(&spec), &ctx),
        vec!["EnemyB".to_string()]
    );
}

#[test]
fn test_target_selector_map_skill_point_entity_and_sort_by_status_count() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Hero", 120.0, 1000.0, false));
    world.add_entity(Entity::new(EntityId(2), "EnemyA", 100.0, 1000.0, true));
    world.add_entity(Entity::new(EntityId(3), "EnemyB", 100.0, 1000.0, true));
    let ab_json = serde_json::json!({
        "Modifiers": {
            "M_Debuff1": { "StatusType": "Debuff" },
            "M_Debuff2": { "StatusType": "Debuff" }
        },
        "OnStart": [
            { "$type": "RPG.GameCore.AddModifier", "TargetType": { "Alias": "EnemyA" }, "ModifierName": "M_Debuff1" },
            { "$type": "RPG.GameCore.AddModifier", "TargetType": { "Alias": "EnemyB" }, "ModifierName": "M_Debuff1" },
            { "$type": "RPG.GameCore.AddModifier", "TargetType": { "Alias": "EnemyB" }, "ModifierName": "M_Debuff2" }
        ]
    });
    world.bundle_mut().load_ability_json("Ab_Setup", &ab_json.to_string()).unwrap();
    let ctx = ExecutionContext::new("Hero", "Ab_Setup");
    world.execute_ability("Ab_Setup", ctx.clone(), "OnStart").unwrap();

    // TargetSelector chooses SuccTarget vs FailTarget based on Predicate
    let sel_spec = serde_json::json!({
        "$type": "RPG.GameCore.TargetSelector",
        "Predicate": {
            "$type": "RPG.GameCore.ByIsContainModifier",
            "TargetType": { "Alias": "EnemyB" },
            "ModifierName": "M_Debuff2"
        },
        "SuccTarget": { "$type": "RPG.GameCore.TargetAlias", "Alias": "EnemyB" },
        "FailTarget": { "$type": "RPG.GameCore.TargetAlias", "Alias": "EnemyA" }
    });
    assert_eq!(resolve_target_type(&world, Some(&sel_spec), &ctx), vec!["EnemyB".to_string()]);
    let sel_fail = serde_json::json!({
        "$type": "RPG.GameCore.TargetSelector",
        "Predicate": {
            "$type": "RPG.GameCore.ByIsContainModifier",
            "TargetType": { "Alias": "EnemyA" },
            "ModifierName": "M_Debuff2"
        },
        "SuccTarget": { "$type": "RPG.GameCore.TargetAlias", "Alias": "EnemyB" },
        "FailTarget": { "$type": "RPG.GameCore.TargetAlias", "Alias": "EnemyA" }
    });
    assert_eq!(resolve_target_type(&world, Some(&sel_fail), &ctx), vec!["EnemyA".to_string()]);

    // TargetMapSkillPointEntity maps non-empty input to primary skill target
    world.current_turn_skill_targets = vec!["EnemyB".to_string(), "EnemyA".to_string()];
    let map_spec = serde_json::json!({
        "$type": "RPG.GameCore.TargetSequence",
        "Sequence": [
            { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
            { "$type": "RPG.GameCore.TargetMapSkillPointEntity" }
        ]
    });
    assert_eq!(resolve_target_type(&world, Some(&map_spec), &ctx), vec!["EnemyB".to_string()]);

    // TargetSortByModifierStatusCount sorts HighestFirst by Debuff count
    let sort_spec = serde_json::json!({
        "$type": "RPG.GameCore.TargetSequence",
        "Sequence": [
            { "$type": "RPG.GameCore.TargetAlias", "Alias": "AllEnemy" },
            { "$type": "RPG.GameCore.TargetSortByModifierStatusCount", "BuffStatus": "Debuff", "HighestFirst": true }
        ]
    });
    assert_eq!(
        resolve_target_type(&world, Some(&sort_spec), &ctx),
        vec!["EnemyB".to_string(), "EnemyA".to_string()]
    );
}

#[test]
fn test_sort_targets_by_modifier_dynamic_float_and_max_number() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Hero", 120.0, 1000.0, false));
    world.add_entity(Entity::new(EntityId(2), "E1", 100.0, 1000.0, true));
    world.add_entity(Entity::new(EntityId(3), "E2", 100.0, 1000.0, true));
    world.add_entity(Entity::new(EntityId(4), "E3", 100.0, 1000.0, true));

    let ab_json = serde_json::json!({
        "Modifiers": {
            "M_Score": {},
            "M_Picked": {}
        },
        "OnStart": [
            {
                "$type": "RPG.GameCore.AddModifier",
                "TargetType": { "Alias": "E1" },
                "ModifierName": "M_Score",
                "DynamicValues": { "MDF_Score": { "IsDynamic": false, "FixedValue": { "Value": 10 } } }
            },
            {
                "$type": "RPG.GameCore.AddModifier",
                "TargetType": { "Alias": "E2" },
                "ModifierName": "M_Score",
                "DynamicValues": { "MDF_Score": { "IsDynamic": false, "FixedValue": { "Value": 42 } } }
            },
            {
                "$type": "RPG.GameCore.SortTargets",
                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "AllEnemy" },
                "SortConfig": {
                    "$type": "RPG.GameCore.SortByModifierDynamicFloat",
                    "ModifierName": "M_Score",
                    "DynamicFloatKey": "MDF_Score",
                    "SortRule": "MaxFirst",
                    "ResolveType": "GetMax"
                },
                "MaxNumber": { "IsDynamic": false, "FixedValue": { "Value": 1 } },
                "TaskList": [
                    {
                        "$type": "RPG.GameCore.AddModifier",
                        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity" },
                        "ModifierName": "M_Picked"
                    }
                ]
            }
        ]
    });
    world.bundle_mut().load_ability_json("Ab_Sort", &ab_json.to_string()).unwrap();
    let ctx = ExecutionContext::new("Hero", "Ab_Sort");
    // E3 intentionally lacks M_Score and must be filtered out.

    world.execute_ability("Ab_Sort", ctx, "OnStart").unwrap();
    assert!(!world.modifier_engine.has_modifier("E1", "M_Picked", None));
    assert!(world.modifier_engine.has_modifier("E2", "M_Picked", None));
    assert!(!world.modifier_engine.has_modifier("E3", "M_Picked", None));
}

#[test]
fn test_modify_special_sp_overflow_change_value_modes() {
    let mut world = BattleWorld::new();
    let mut hero = Entity::new(EntityId(1), "Hero", 120.0, 1000.0, false);
    hero.uses_special_sp = true;
    hero.energy = 8.0;
    hero.max_energy = 9.0;
    world.add_entity(hero);

    let ab_watch = serde_json::json!({
        "Modifiers": {
            "M_Watch": {
                "OnAbilityPropertyChange": [
                    {
                        "Property": "CurrentSpecialSP",
                        "Ranges": [
                            {
                                "Min": { "IsDynamic": false, "FixedValue": { "Value": 0 } },
                                "TriggerClampedChange": true,
                                "OnChange": [
                                    { "$type": "RPG.GameCore.SetDynamicValueByChangeValue", "DynamicKey": "LastClamped" },
                                    { "$type": "RPG.GameCore.SetDynamicValueByChangeValue", "DynamicKey": "LastRaw", "ValueType": "RawDelta" },
                                    { "$type": "RPG.GameCore.SetDynamicValueByChangeValue", "DynamicKey": "LastOverflow", "ValueType": "ClampedAdd" }
                                ]
                            }
                        ]
                    }
                ]
            }
        },
        "OnStart": [
            { "$type": "RPG.GameCore.AddModifier", "TargetType": { "Alias": "Caster" }, "ModifierName": "M_Watch" }
        ]
    });
    let ab_add = serde_json::json!({
        "OnStart": [
            {
                "$type": "RPG.GameCore.ModifySpecialSP",
                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                "FixedAddValue": { "IsDynamic": false, "FixedValue": { "Value": 3 } },
                "IgnoreBlock": true
            }
        ]
    });
    world.bundle_mut().load_ability_json("Ab_Watch", &ab_watch.to_string()).unwrap();
    world.bundle_mut().load_ability_json("Ab_SpecialSP", &ab_add.to_string()).unwrap();
    let ctx = ExecutionContext::new("Hero", "Ab_Watch");
    world.execute_ability("Ab_Watch", ctx, "OnStart").unwrap();
    // Seed APC watcher baseline at CurrentSpecialSP = 8.0.
    world.check_property_changes(Some("Hero")).unwrap();

    world.execute_ability("Ab_SpecialSP", ExecutionContext::new("Hero", "Ab_SpecialSP"), "OnStart").unwrap();
    let h_clamped = hsr_data::dotnet_hash("LastClamped");
    let h_raw = hsr_data::dotnet_hash("LastRaw");
    let h_overflow = hsr_data::dotnet_hash("LastOverflow");
    assert!((world.entity_dynamic_value("Hero", h_clamped) - 1.0).abs() < 1e-6);
    assert!((world.entity_dynamic_value("Hero", h_raw) - 3.0).abs() < 1e-6);
    assert!((world.entity_dynamic_value("Hero", h_overflow) - 2.0).abs() < 1e-6);

    // Pure overflow at cap: clamped=0, raw=3, overflow=3.
    world.execute_ability("Ab_SpecialSP", ExecutionContext::new("Hero", "Ab_SpecialSP"), "OnStart").unwrap();
    assert!((world.entity_dynamic_value("Hero", h_clamped) - 0.0).abs() < 1e-6);
    assert!((world.entity_dynamic_value("Hero", h_raw) - 3.0).abs() < 1e-6);
    assert!((world.entity_dynamic_value("Hero", h_overflow) - 3.0).abs() < 1e-6);
}

#[test]
fn test_dispatch_param_flag_callback_before_events() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Hero", 120.0, 1000.0, false));
    let ab_json = serde_json::json!({
        "Modifiers": {
            "M_Seen": {},
            "M_Listener": {
                "_CallbackList": [
                    {
                        "Event": "CheckParamFlagCallBack",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.PredicateTaskList",
                                "Predicate": {
                                    "$type": "RPG.GameCore.ByContainsParamFlag",
                                    "Flag": "CallBackBefore_OnListenBeforeSkillUse"
                                },
                                "SuccessTaskList": [
                                    {
                                        "$type": "RPG.GameCore.AddModifier",
                                        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                                        "ModifierName": "M_Seen"
                                    }
                                ]
                            }
                        ]
                    }
                ]
            }
        },
        "OnStart": [
            { "$type": "RPG.GameCore.AddModifier", "TargetType": { "Alias": "Caster" }, "ModifierName": "M_Listener" }
        ]
    });
    world.bundle_mut().load_ability_json("Ab_FlagCB", &ab_json.to_string()).unwrap();
    let ctx = ExecutionContext::new("Hero", "Ab_FlagCB");
    world.execute_ability("Ab_FlagCB", ctx.clone(), "OnStart").unwrap();

    world.dispatch_param_flag_callback("CallBackBefore_OnListenCharacterCreate", &ctx).unwrap();
    assert!(!world.modifier_engine.has_modifier("Hero", "M_Seen", None));

    world.dispatch_param_flag_callback("CallBackBefore_OnListenBeforeSkillUse", &ctx).unwrap();
    assert!(world.modifier_engine.has_modifier("Hero", "M_Seen", None));
}

#[test]
fn test_stance_damage_type_and_untyped_fixed_insert() {
    let make_world = |mob_weaknesses: Vec<&str>| {
        let mut world = BattleWorld::new();
        let mut hero = Entity::new(EntityId(1), "Hero", 120.0, 1000.0, false);
        hero.base_atk = 1000.0;
        hero.element = "Thunder".to_string();
        world.add_entity(hero);

        let mut mob = Entity::new(EntityId(2), "Mob", 100.0, 100000.0, true);
        mob.max_toughness = 120.0;
        mob.current_toughness = 120.0;
        mob.weaknesses = mob_weaknesses.into_iter().map(str::to_string).collect();
        world.add_entity(mob);
        world
    };

    // Case 1: Ability with no SkillConfig StanceDamageType (None) and omitted AttackData.StanceDamageType
    // reduces toughness on non-matching enemy (e.g. top-level AbilityList ExRank01).
    let mut w1 = make_world(vec!["Fire"]);
    w1.ability_stance_damage_types
        .insert("Ab_Insert".to_string(), None);
    let mut ctx1 = ExecutionContext::new("Hero", "Ab_Insert");
    ctx1.current_skill_type = "FollowUp".to_string();
    ctx1.ability_target_ids = vec!["Mob".to_string()];
    w1.execute_task(
        &serde_json::json!({
            "$type": "RPG.GameCore.DamageByAttackProperty",
            "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity" },
            "AttackProperty": {
                "$type": "RPG.GameCore.AttackData",
                "DamageType": { "DamageType": "Thunder" },
                "DamagePercentage": { "IsDynamic": false, "FixedValue": { "Value": 1.0 } },
                "StanceValue": { "IsDynamic": false, "FixedValue": { "Value": 30.0 } },
                "AttackType": "Insert"
            }
        }),
        &mut ctx1,
    )
    .unwrap();
    assert!(
        (w1.get_entity("Mob").unwrap().current_toughness - 90.0).abs() < 1e-6,
        "expected untyped ability with None skill stance to deal 30 toughness"
    );

    // Case 2: Ability with None skill stance AND explicit AttackData.StanceDamageType=Imaginary
    // deals 0 without Imaginary weakness, 30 with it (e.g. DanHengIL ExRank01, Mem Skill03_Phase02).
    let typed_task = serde_json::json!({
        "$type": "RPG.GameCore.DamageByAttackProperty",
        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity" },
        "AttackProperty": {
            "$type": "RPG.GameCore.AttackData",
            "DamageType": { "DamageType": "Thunder" },
            "DamagePercentage": { "IsDynamic": false, "FixedValue": { "Value": 1.0 } },
            "StanceValue": { "IsDynamic": false, "FixedValue": { "Value": 30.0 } },
            "StanceDamageType": { "DamageType": "Imaginary" },
            "AttackType": "Insert"
        }
    });
    let mut w2a = make_world(vec!["Thunder"]);
    w2a.ability_stance_damage_types
        .insert("Ab_InsertTyped".to_string(), None);
    let mut ctx2a = ExecutionContext::new("Hero", "Ab_InsertTyped");
    ctx2a.ability_target_ids = vec!["Mob".to_string()];
    w2a.execute_task(&typed_task, &mut ctx2a).unwrap();
    assert!(
        (w2a.get_entity("Mob").unwrap().current_toughness - 120.0).abs() < 1e-6,
        "expected explicit StanceDamageType=Imaginary to deal 0 toughness to Thunder-only weak enemy"
    );

    let mut w2b = make_world(vec!["Imaginary"]);
    w2b.ability_stance_damage_types
        .insert("Ab_InsertTyped".to_string(), None);
    let mut ctx2b = ExecutionContext::new("Hero", "Ab_InsertTyped");
    ctx2b.ability_target_ids = vec!["Mob".to_string()];
    w2b.execute_task(&typed_task, &mut ctx2b).unwrap();
    assert!(
        (w2b.get_entity("Mob").unwrap().current_toughness - 90.0).abs() < 1e-6,
        "expected explicit StanceDamageType=Imaginary to deal 30 toughness to Imaginary-weak enemy"
    );

    // Case 3: Skill backed by Excel StanceDamageType=Thunder deals 0 to non-matching enemy.
    let mut w3 = make_world(vec!["Fire"]);
    w3.ability_stance_damage_types
        .insert("Ab_Normal".to_string(), Some("Thunder".to_string()));
    let mut ctx3 = ExecutionContext::new("Hero", "Ab_Normal");
    ctx3.current_skill_type = "Normal".to_string();
    ctx3.ability_target_ids = vec!["Mob".to_string()];
    w3.execute_task(
        &serde_json::json!({
            "$type": "RPG.GameCore.DamageByAttackProperty",
            "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity" },
            "AttackProperty": {
                "$type": "RPG.GameCore.AttackData",
                "DamageType": { "DamageType": "Thunder" },
                "DamagePercentage": { "IsDynamic": false, "FixedValue": { "Value": 1.0 } },
                "StanceValue": { "IsDynamic": false, "FixedValue": { "Value": 30.0 } },
                "AttackType": "Normal"
            }
        }),
        &mut ctx3,
    )
    .unwrap();
    assert!(
        (w3.get_entity("Mob").unwrap().current_toughness - 120.0).abs() < 1e-6,
        "expected skill with Excel StanceDamageType=Thunder to deal 0 toughness to Fire-only enemy"
    );

    // Case 4: Servant/companion attack under SkillP01 with None skill stance, AttackType=Normal,
    // and dynamic StanceValue=5 deals 5 toughness even without matching weakness (e.g. Mem Skill11_Together).
    let mut w4 = make_world(vec!["Fire"]);
    w4.ability_stance_damage_types
        .insert("Ab_MemTogether".to_string(), None);
    let dyn_hash = crate::expr::dotnet_hash("Skill11_Stance");
    w4.set_equip_dynamic(
        "Hero".to_string(),
        "Ab_MemTogether".to_string(),
        dyn_hash,
        5.0,
    );
    let mut ctx4 = ExecutionContext::new("Hero", "Ab_MemTogether");
    ctx4.current_skill_type = "Normal".to_string();
    ctx4.ability_target_ids = vec!["Mob".to_string()];
    w4.execute_task(
        &serde_json::json!({
            "$type": "RPG.GameCore.DamageByAttackProperty",
            "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity" },
            "AttackProperty": {
                "$type": "RPG.GameCore.AttackData",
                "DamageType": { "DamageType": "Ice" },
                "DamagePercentage": { "IsDynamic": false, "FixedValue": { "Value": 1.0 } },
                "StanceValue": {
                    "IsDynamic": true,
                    "PostfixExpr": { "OpCodes": "AQAR", "FixedValues": [], "DynamicHashes": [dyn_hash] }
                },
                "AttackType": "Normal"
            }
        }),
        &mut ctx4,
    )
    .unwrap();
    assert!(
        (w4.get_entity("Mob").unwrap().current_toughness - 115.0).abs() < 1e-6,
        "expected dynamic untyped companion attack to deal 5 toughness to Fire-only enemy"
    );
}

#[test]
fn test_dispel_status_dispatches_on_listen_modifier_dispel_with_callback_meta() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Ally", 120.0, 1000.0, false));
    world.add_entity(Entity::new(EntityId(2), "Enemy", 100.0, 1000.0, true));

    let ab_json = serde_json::json!({
        "Modifiers": {
            "M_Debuff": {
                "StatusType": "Debuff",
                "BehaviorFlagList": ["STAT_CTRL"]
            },
            "M_Reward": {},
            "M_Listener": {
                "_CallbackList": [
                    {
                        "Event": "OnListenModifierDispel",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.PredicateTaskList",
                                "Predicate": {
                                    "$type": "RPG.GameCore.ByAnd",
                                    "PredicateList": [
                                        {
                                            "$type": "RPG.GameCore.ByTargetTeam",
                                            "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity" },
                                            "Team": "TeamLight"
                                        },
                                        {
                                            "$type": "RPG.GameCore.ByCheckModifierCallBackName",
                                            "ModifierName": { "Value": "M_Debuff" }
                                        },
                                        {
                                            "$type": "RPG.GameCore.ByCheckModifierCallBackStatusType",
                                            "TargetStatusType": "Debuff"
                                        }
                                    ]
                                },
                                "SuccessTaskList": [
                                    {
                                        "$type": "RPG.GameCore.AddModifier",
                                        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity" },
                                        "ModifierName": "M_Reward"
                                    }
                                ]
                            }
                        ]
                    }
                ]
            }
        },
        "OnStart": [
            { "$type": "RPG.GameCore.AddModifier", "TargetType": { "Alias": "Ally" }, "ModifierName": "M_Listener" },
            { "$type": "RPG.GameCore.AddModifier", "TargetType": { "Alias": "Ally" }, "ModifierName": "M_Debuff" }
        ]
    });
    world.bundle_mut().load_ability_json("Ab_DispelEv", &ab_json.to_string()).unwrap();
    world.execute_ability("Ab_DispelEv", ExecutionContext::new("Enemy", "Ab_DispelEv"), "OnStart").unwrap();
    assert!(world.modifier_engine.has_modifier("Ally", "M_Debuff", None));
    assert!(!world.modifier_engine.has_modifier("Ally", "M_Reward", None));

    let mut ctx = ExecutionContext::new("Ally", "Ab_DispelEv");
    world.execute_task(
        &serde_json::json!({
            "$type": "RPG.GameCore.DispelStatus",
            "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Ally" },
            "Numbers": { "IsDynamic": false, "FixedValue": { "Value": 1 } },
            "Order": "LastAdded"
        }),
        &mut ctx,
    ).unwrap();

    assert!(!world.modifier_engine.has_modifier("Ally", "M_Debuff", None));
    assert!(world.modifier_engine.has_modifier("Ally", "M_Reward", None));
}

#[test]
fn test_charm_action_redirects_damage_and_sets_skill_max_hit_count() {
    use crate::vm::predicates::eval_predicate;

    let mut world = BattleWorld::new();
    let mut charmed = Entity::new(EntityId(1), "Charmed", 120.0, 1000.0, false);
    charmed.element = "Fire".to_string();
    charmed.base_atk = 500.0;
    let mut ally = Entity::new(EntityId(2), "Ally", 120.0, 2000.0, false);
    ally.current_hp = 2000.0;
    let mut boss = Entity::new(EntityId(3), "Boss", 100.0, 5000.0, true);
    boss.base_atk = 400.0;
    boss.element = "Thunder".to_string();
    world.add_entity(charmed);
    world.add_entity(ally);
    world.add_entity(boss);

    let ab_json = serde_json::json!({
        "Modifiers": {
            "M_Charm": {
                "BehaviorFlagList": ["STAT_CTRL", "Charm"],
                "_CallbackList": [
                    {
                        "Event": "OnCharmAction",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.CharmUseSkill",
                                "SkillTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Ally" }
                            }
                        ]
                    },
                    {
                        "Event": "OnListenCharmMakeDamage",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.SetDynamicValueBySkillMaxHitSplitCount",
                                "DynamicKey": "MDF_SkillMaxHit",
                                "ReadTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity2" }
                            },
                            {
                                "$type": "RPG.GameCore.DamageByAttackProperty",
                                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity" },
                                "AttackProperty": {
                                    "$type": "RPG.GameCore.AttackData",
                                    "AttackType": "Pursued",
                                    "DamageType": { "DamageType": "Physical" },
                                    "InheritDamageType": true,
                                    "InheritTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity2" },
                                    "DamagePercentage": { "IsDynamic": false, "FixedValue": { "Value": 0.5 } }
                                }
                            }
                        ]
                    }
                ]
            }
        },
        "OnStart": [
            { "$type": "RPG.GameCore.AddModifier", "TargetType": { "Alias": "Charmed" }, "ModifierName": "M_Charm" }
        ]
    });
    let basic_ab = serde_json::json!({
        "OnStart": [
            {
                "$type": "RPG.GameCore.DamageByAttackProperty",
                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity" },
                "AttackProperty": {
                    "$type": "RPG.GameCore.AttackData",
                    "AttackType": "Normal",
                    "DamageType": { "DamageType": "Fire" },
                    "DamagePercentage": { "IsDynamic": false, "FixedValue": { "Value": 1.0 } }
                }
            }
        ]
    });
    world.bundle_mut().load_ability_json("Ab_Charm", &ab_json.to_string()).unwrap();
    world.bundle_mut().load_ability_json("Ab_Basic", &basic_ab.to_string()).unwrap();
    world.execute_ability("Ab_Charm", ExecutionContext::new("Boss", "Ab_Charm"), "OnStart").unwrap();

    let pred = serde_json::json!({ "$type": "RPG.GameCore.ByIsInCharmAction" });
    let mut ctx = ExecutionContext::new("Charmed", "Ab_Basic");
    assert!(!eval_predicate(&world, Some(&pred), &ctx).unwrap());

    let dis_pred = serde_json::json!({
        "$type": "RPG.GameCore.ByIsControlSkillDisable",
        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Charmed" }
    });
    let dis_inv = serde_json::json!({
        "$type": "RPG.GameCore.ByIsControlSkillDisable",
        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Charmed" },
        "Inverse": true
    });
    assert!(!eval_predicate(&world, Some(&dis_pred), &ctx).unwrap());
    assert!(eval_predicate(&world, Some(&dis_inv), &ctx).unwrap());
    world
        .direct_skill_type_disables
        .entry("Charmed".to_string())
        .or_default()
        .insert("Normal".to_string());
    assert!(eval_predicate(&world, Some(&dis_pred), &ctx).unwrap());
    assert!(!eval_predicate(&world, Some(&dis_inv), &ctx).unwrap());
    world.direct_skill_type_disables.remove("Charmed");

    world.in_charm_action = true;
    world.charm_target_override = Some("Ally".to_string());
    world.charm_skill_max_hit_count = 3.0;
    assert!(eval_predicate(&world, Some(&pred), &ctx).unwrap());

    world.dispatch_event("OnCharmAction", Some("Charmed"), &mut ctx).unwrap();
    let (owner, tgts) = world.pending_charm_skill.take().expect("CharmUseSkill should queue");
    assert_eq!(owner, "Charmed");
    assert_eq!(tgts, vec!["Ally".to_string()]);

    world.charm_active_target = Some("Ally".to_string());
    let mut hit_ctx = ExecutionContext::new("Charmed", "Ab_Basic");
    hit_ctx.ability_target_ids = vec!["Boss".to_string()];
    world.execute_ability("Ab_Basic", hit_ctx, "OnStart").unwrap();
    world.in_charm_action = false;

    assert!((world.get_entity("Boss").unwrap().current_hp - 5000.0).abs() < 1e-6);
    assert!(world.get_entity("Ally").unwrap().current_hp < 2000.0);
    let last_dmg = world.damage_log.last().expect("charm damage should be logged");
    assert_eq!(last_dmg.attacker_id, "Boss");
    assert_eq!(last_dmg.target_id, "Ally");
    assert_eq!(last_dmg.element, "Fire");
}

#[test]
fn test_cmffnnenpnl_binds_and_unbinds_assist_common_skills() {
    use crate::vm::world::CommonSkillDef;

    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Provider", 100.0, 1000.0, false));
    world.add_entity(Entity::new(EntityId(2), "Ally", 120.0, 1000.0, false));
    world.common_skill_pools.insert(
        "AssistPool_Test".to_string(),
        vec![CommonSkillDef {
            skill_id: 990052,
            skill_name: "Skill52Fake".to_string(),
            skill_type: "Assist".to_string(),
            entry_ability: "Ab_AssistFake".to_string(),
            ability_list: vec!["Ab_AssistFake".to_string()],
            target_type: "AllEnemy".to_string(),
            usable_conditions: Vec::new(),
            is_silence: false,
        }],
    );

    let mut ctx = ExecutionContext::new("Provider", "Ab_Bind");
    world
        .execute_task(
            &serde_json::json!({
                "$type": "CMFFNNENPNL",
                "HILNFHCPEAD": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Ally" },
                "KBFPDJJLDFA": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                "HDHCKOKMAGF": "AssistPool_Test",
                "OFLNJBCADMN": "Skill52Fake"
            }),
            &mut ctx,
        )
        .unwrap();
    assert!(
        world
            .common_skills
            .contains_key(&("Ally".to_string(), "Skill52Fake".to_string()))
    );
    assert_eq!(
        world.bound_assist_skills["Ally"][0].real_skill_key,
        "Skill52"
    );

    world
        .execute_task(
            &serde_json::json!({
                "$type": "CMFFNNENPNL",
                "HILNFHCPEAD": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Ally" },
                "HDHCKOKMAGF": "AssistPool_Test",
                "OFLNJBCADMN": "Skill52Fake",
                "ICADPILMFPK": true
            }),
            &mut ctx,
        )
        .unwrap();
    assert!(
        !world
            .common_skills
            .contains_key(&("Ally".to_string(), "Skill52Fake".to_string()))
    );
    assert!(!world.bound_assist_skills.contains_key("Ally"));
}

#[test]
fn test_current_skill_type_check_regard_as_skill_type_compiled_and_clear() {
    use crate::vm::ir::CompiledPredNode;
    use crate::vm::predicates::eval_compiled_pred_node;

    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Ally", 120.0, 1000.0, false));
    let mut ctx = ExecutionContext::new("Ally", "Ab_Assist");
    ctx.current_skill_type = "Assist".to_string();

    let pred_check = CompiledPredNode::from_json(Some(&serde_json::json!({
        "$type": "RPG.GameCore.ByCurrentSkillType",
        "SkillType": "Ultra",
        "CheckRegardAsSkillType": true
    })));
    let pred_no_check = CompiledPredNode::from_json(Some(&serde_json::json!({
        "$type": "RPG.GameCore.ByCurrentSkillType",
        "SkillType": "Ultra",
        "CheckRegardAsSkillType": false
    })));

    assert!(matches!(pred_check, CompiledPredNode::Leaf { .. }));
    assert!(matches!(pred_no_check, CompiledPredNode::Leaf { .. }));
    assert!(!eval_compiled_pred_node(&world, &pred_check, &ctx).unwrap());
    assert!(!eval_compiled_pred_node(&world, &pred_no_check, &ctx).unwrap());

    world
        .execute_task(
            &serde_json::json!({
                "$type": "RPG.GameCore.AddRegardAsSkillType",
                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                "OriginalSkillType": "Assist",
                "RegardSkillType": "Ultra",
                "UniqueName": "TestTag"
            }),
            &mut ctx,
        )
        .unwrap();
    assert!(eval_compiled_pred_node(&world, &pred_check, &ctx).unwrap());
    assert!(!eval_compiled_pred_node(&world, &pred_no_check, &ctx).unwrap());

    world
        .execute_task(
            &serde_json::json!({
                "$type": "RPG.GameCore.ClearRegardAsSkillType",
                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                "OriginalSkillType": "Assist",
                "UniqueName": "TestTag"
            }),
            &mut ctx,
        )
        .unwrap();
    assert!(!eval_compiled_pred_node(&world, &pred_check, &ctx).unwrap());
}

#[test]
fn test_turn_insert_action_skill_tag_dedups_by_ins_name() {
    let mut world = BattleWorld::new();
    let mut ally = Entity::new(EntityId(1), "Ally", 120.0, 1000.0, false);
    ally.skill_tags.insert("Skill52".to_string(), vec![(8, 3)]);
    world.add_entity(ally);
    world.add_entity(Entity::new(EntityId(2), "Enemy", 100.0, 1000.0, true));
    world
        .entity_skills_by_key
        .entry("Ally".to_string())
        .or_default()
        .insert(
            "Skill52".to_string(),
            ("Ab_SupportSkill02".to_string(), "Assist".to_string()),
        );

    let mut ctx = ExecutionContext::new("Ally", "Ab_Passive");
    let task = serde_json::json!({
        "$type": "RPG.GameCore.TurnInsertAction",
        "InsertActionPriority": "Character_AssistSkill",
        "SkillTag": { "EnumIndex": 8, "Value": 3 },
        "CustomTags": [{ "Value": "AssistSkill2" }],
        "AutoCast": true,
        "PreCheck": {
            "$type": "IKDAKCBKFAB",
            "GMPGDEINODK": "KBLEPJOLENC",
            "HOCMHABKLGJ": { "IsDynamic": false, "FixedValue": { "Value": 1 } }
        }
    });
    world.execute_task(&task, &mut ctx).unwrap();
    world.execute_task(&task, &mut ctx).unwrap();
    assert_eq!(world.count_pending_actions("Ally", "AssistSkill2"), 1);
}

#[test]
fn test_by_current_turn_state_self_action_executing1() {
    use crate::vm::predicates::eval_predicate;

    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Ally", 120.0, 1000.0, false));
    world.current_turn_entity = Some("Ally".to_string());
    let mut ctx = ExecutionContext::new("Ally", "Ab_Skill");
    ctx.current_skill_type = "BPSkill".to_string();

    let pred = serde_json::json!({
        "$type": "RPG.GameCore.ByCurrentTurnState",
        "TurnStates": ["SelfActionExecuting1"]
    });
    assert!(eval_predicate(&world, Some(&pred), &ctx).unwrap());

    world.in_insert_action = true;
    assert!(!eval_predicate(&world, Some(&pred), &ctx).unwrap());
    world.in_insert_action = false;

    ctx.current_skill_type = "Ultra".to_string();
    assert!(!eval_predicate(&world, Some(&pred), &ctx).unwrap());
}

#[test]
fn test_reset_action_delay_skip_turn_respects_action_frame_depth() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Ally", 120.0, 1000.0, false));
    world.current_turn_entity = Some("Ally".to_string());

    let task = serde_json::json!({
        "$type": "RPG.GameCore.ResetActionDelay",
        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
        "Ratio": { "IsDynamic": false, "FixedValue": { "Value": 0.5 } },
        "SkipTargetTurn": true
    });
    let mut ctx = ExecutionContext::new("Ally", "Ab_Assist");

    world.scheduler.action_frame_depth = 1;
    world.execute_task(&task, &mut ctx).unwrap();
    assert!(!world.get_entity("Ally").unwrap().skip_current_turn);
    assert!(world.get_entity("Ally").unwrap().skip_reset_dist_on_turn_end);

    world.get_entity_mut("Ally").unwrap().skip_reset_dist_on_turn_end = false;
    world.scheduler.action_frame_depth = 0;
    world.execute_task(&task, &mut ctx).unwrap();
    assert!(world.get_entity("Ally").unwrap().skip_current_turn);
}

#[test]
fn test_set_dynamic_value_by_skill_stance_value() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Ally", 120.0, 1000.0, false));
    let mut props = FxHashMap::default();
    props.insert("Stance_One".to_string(), 15.0);
    props.insert("Stance_All".to_string(), 30.0);
    props.insert("Stance_Spread".to_string(), 45.0);
    world
        .entity_skill_props
        .insert(("Ally".to_string(), "Skill21".to_string()), props);

    let mut ctx = ExecutionContext::new("Ally", "Ab_Skill");
    world
        .execute_task(
            &serde_json::json!({
                "$type": "RPG.GameCore.SetDynamicValueBySkillStanceValue",
                "SkillTarget": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                "SkillName": "Skill21",
                "KeyOfStanceOne": "Tmp_StanceOne",
                "KeyOfStanceAll": "Tmp_StanceAll",
                "KeyOfStanceSpread": "Tmp_StanceSpread"
            }),
            &mut ctx,
        )
        .unwrap();

    assert_eq!(world.entity_dynamics.get_str("Ally", dotnet_hash("Tmp_StanceOne")), Some(15.0));
    assert_eq!(world.entity_dynamics.get_str("Ally", dotnet_hash("Tmp_StanceAll")), Some(30.0));
    assert_eq!(world.entity_dynamics.get_str("Ally", dotnet_hash("Tmp_StanceSpread")), Some(45.0));
}

#[test]
fn test_lajikdeneoo_dispatches_on_energy_point_change_with_change_value_index() {
    use crate::vm::ir::CompiledPredNode;
    use crate::vm::predicates::{eval_compiled_pred_node, eval_predicate};

    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Ally", 120.0, 1000.0, false));

    let ab_json = serde_json::json!({
        "Modifiers": {
            "M_EnergyListener": {
                "_CallbackList": [
                    {
                        "Event": "OnEnergyPointChange",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.PredicateTaskList",
                                "Predicate": {
                                    "$type": "RPG.GameCore.ByAnd",
                                    "PredicateList": [
                                        {
                                            "$type": "RPG.GameCore.ByCompareParamString",
                                            "CompareValue": { "Value": "EnergyKey" }
                                        },
                                        {
                                            "$type": "RPG.GameCore.ByCompareChangeValue",
                                            "ChangeValueIndex": 1,
                                            "CompareType": "Less",
                                            "CompareValue": { "IsDynamic": false, "FixedValue": { "Value": 0 } }
                                        }
                                    ]
                                },
                                "SuccessTaskList": [
                                    {
                                        "$type": "RPG.GameCore.SetDynamicValue",
                                        "DynamicKey": { "Value": "ClearedFlag" },
                                        "Value": { "IsDynamic": false, "FixedValue": { "Value": 1 } }
                                    }
                                ]
                            }
                        ]
                    }
                ]
            }
        },
        "OnStart": [
            { "$type": "RPG.GameCore.AddModifier", "TargetType": { "Alias": "Ally" }, "ModifierName": "M_EnergyListener" }
        ]
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_EnergyEv", &ab_json.to_string())
        .unwrap();
    world
        .execute_ability("Ab_EnergyEv", ExecutionContext::new("Ally", "Ab_EnergyEv"), "OnStart")
        .unwrap();

    let mut ctx = ExecutionContext::new("Ally", "Ab_EnergyEv");
    world
        .execute_task(
            &serde_json::json!({
                "$type": "LAJIKDENEOO",
                "HILNFHCPEAD": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                "FHLJGDGMMHK": "EnergyKey",
                "AJHHCOHFIFA": { "IsDynamic": false, "FixedValue": { "Value": 6.0 } },
                "FKCKKFALPBK": "Set"
            }),
            &mut ctx,
        )
        .unwrap();
    assert_eq!(world.entity_dynamics.get_str("Ally", dotnet_hash("ClearedFlag")).unwrap_or(0.0), 0.0);

    world
        .execute_task(
            &serde_json::json!({
                "$type": "LAJIKDENEOO",
                "HILNFHCPEAD": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                "FHLJGDGMMHK": "EnergyKey",
                "AJHHCOHFIFA": { "IsDynamic": false, "FixedValue": { "Value": 0.0 } },
                "FKCKKFALPBK": "Set"
            }),
            &mut ctx,
        )
        .unwrap();
    assert_eq!(world.entity_dynamics.get_str("Ally", dotnet_hash("ClearedFlag")), Some(1.0));

    // Also verify ByCompareChangeValue index 0 vs 1 directly in both compiled IR and JSON fallback
    let mut ev_ctx = ExecutionContext::new("Ally", "Ab_EnergyEv");
    ev_ctx.change_value = 0.0;
    ev_ctx.change_value2 = -6.0;
    let p_idx0 = serde_json::json!({
        "$type": "RPG.GameCore.ByCompareChangeValue",
        "ChangeValueIndex": 0,
        "CompareType": "Less",
        "CompareValue": { "IsDynamic": false, "FixedValue": { "Value": 0.0 } }
    });
    let p_idx1 = serde_json::json!({
        "$type": "RPG.GameCore.ByCompareChangeValue",
        "ChangeValueIndex": 1,
        "CompareType": "Less",
        "CompareValue": { "IsDynamic": false, "FixedValue": { "Value": 0.0 } }
    });
    assert!(!eval_predicate(&world, Some(&p_idx0), &ev_ctx).unwrap());
    assert!(eval_predicate(&world, Some(&p_idx1), &ev_ctx).unwrap());
    let n0 = CompiledPredNode::from_json(Some(&p_idx0));
    let n1 = CompiledPredNode::from_json(Some(&p_idx1));
    assert!(matches!(n0, CompiledPredNode::Leaf { .. }));
    assert!(matches!(n1, CompiledPredNode::Leaf { .. }));
    assert!(!eval_compiled_pred_node(&world, &n0, &ev_ctx).unwrap());
    assert!(eval_compiled_pred_node(&world, &n1, &ev_ctx).unwrap());
}

#[test]
fn test_apc_on_change_fires_on_initial_attach_with_zero_clamped_add() {
    let mut world = BattleWorld::new();
    let ally = Entity::new(EntityId(1), "Ally", 120.0, 4200.0, false);
    world.add_entity(ally);

    let ab_json = serde_json::json!({
        "Modifiers": {
            "M_InitApc": {
                "OnAbilityPropertyChange": [
                    {
                        "Property": "MaxHP",
                        "Ranges": [
                            {
                                "Min": { "IsDynamic": false, "FixedValue": { "Value": 0 } },
                                "OnChange": [
                                    {
                                        "$type": "RPG.GameCore.SetDynamicValueByProperty",
                                        "DynamicKey": "CapturedMaxHP",
                                        "ReadTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                                        "Value": "MaxHP"
                                    },
                                    {
                                        "$type": "RPG.GameCore.SetDynamicValueByChangeValue",
                                        "DynamicKey": "CapturedClampedAdd",
                                        "ValueType": "ClampedAdd"
                                    }
                                ]
                            }
                        ]
                    }
                ]
            }
        },
        "OnStart": [
            { "$type": "RPG.GameCore.AddModifier", "TargetType": { "Alias": "Ally" }, "ModifierName": "M_InitApc" }
        ]
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_InitApc", &ab_json.to_string())
        .unwrap();
    world
        .execute_ability("Ab_InitApc", ExecutionContext::new("Ally", "Ab_InitApc"), "OnStart")
        .unwrap();

    world.check_property_changes_immediate(Some("Ally")).unwrap();

    assert_eq!(
        world.entity_dynamics.get_str("Ally", dotnet_hash("CapturedMaxHP")),
        Some(4200.0)
    );
    assert_eq!(
        world.entity_dynamics.get_str("Ally", dotnet_hash("CapturedClampedAdd")),
        Some(0.0)
    );
}

#[test]
fn test_turn_insert_action_skill_index_preserves_dynamic_values_and_strings() {
    use crate::vm::executor::ScheduledPayload;

    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "BE_Actor", 100.0, 1000.0, false));
    world.entity_skill_lists.insert(
        "BE_Actor".to_string(),
        vec![
            ("Ab_Skill0".to_string(), "Normal".to_string()),
            ("Ab_Skill1".to_string(), "Elation".to_string()),
        ],
    );

    let mut ctx = ExecutionContext::new("BE_Actor", "Ab_Entry");
    world
        .execute_task(
            &serde_json::json!({
                "$type": "RPG.GameCore.TurnInsertAction",
                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                "SkillIndex": { "IsDynamic": false, "FixedValue": { "Value": 1 } },
                "DynamicValues": {
                    "OverrideElationPoint": { "IsDynamic": false, "FixedValue": { "Value": 20.0 } }
                },
                "DynamicStrings": {
                    "CustomTag": { "Value": "TagAlpha" }
                }
            }),
            &mut ctx,
        )
        .unwrap();

    assert_eq!(world.scheduled_payloads.len(), 1);
    let payload = world.scheduled_payloads.values().next().unwrap();
    match payload {
        ScheduledPayload::InsertAction { action, .. } => {
            assert_eq!(
                action.override_ability,
                Some(("Ab_Skill1".to_string(), "Elation".to_string()))
            );
            assert_eq!(
                action.dynamic_values.get(&dotnet_hash("OverrideElationPoint")),
                Some(&20.0)
            );
            assert_eq!(
                action.custom_strings.get("CustomTag").map(String::as_str),
                Some("TagAlpha")
            );
        }
        other => panic!("expected InsertAction, got {other:?}"),
    }
}

#[test]
fn test_retarget_marker_consults_bound_followup_without_stealing_bounce_oracle() {
    let mut world = BattleWorld::new();
    world.current_av = 54.16;
    world.add_entity(Entity::new(EntityId(1), "Ally", 120.0, 1000.0, false));
    world.add_entity(Entity::new(EntityId(2), "EnemyA", 100.0, 5000.0, true));
    world.add_entity(Entity::new(EntityId(3), "EnemyB", 100.0, 5000.0, true));
    world
        .oracle
        .bound_followup_retarget_oracle
        .borrow_mut()
        .push((54.16, "Ally".to_string(), "EnemyB".to_string(), false, false));
    world
        .oracle
        .enemy_retarget_oracle
        .borrow_mut()
        .push((54.16, "Ally".to_string(), "EnemyA".to_string(), false, false));

    let ab_json = serde_json::json!({
        "Modifiers": {
            "M_Tag": {}
        },
        "OnStart": [
            {
                "$type": "RPG.GameCore.Retarget",
                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam" },
                "ByRandom": true,
                "MaxNumber": { "IsDynamic": false, "FixedValue": { "Value": 1 } },
                "TaskList": [
                    {
                        "$type": "RPG.GameCore.AddModifier",
                        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity" },
                        "ModifierName": { "Value": "M_Tag" }
                    }
                ]
            }
        ]
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_Marker", &ab_json.to_string())
        .unwrap();
    world
        .execute_ability("Ab_Marker", ExecutionContext::new("Ally", "Ab_Marker"), "OnStart")
        .unwrap();

    assert!(world.modifier_engine.has_modifier("EnemyB", "M_Tag", None));
    assert!(!world.modifier_engine.has_modifier("EnemyA", "M_Tag", None));
    assert!(world.oracle.bound_followup_retarget_oracle.borrow()[0].4);
    assert!(!world.oracle.enemy_retarget_oracle.borrow()[0].4);
}

#[test]
fn test_action_delay_link_and_near_target_init_bypass_lock() {
    let mut world = BattleWorld::new();
    let mut boss = Entity::new(EntityId(1), "Boss", 200.0, 1000.0, true);
    boss.distance_remaining = 10000.0; // 50.0 AV
    world.add_entity(boss);

    let mut part = Entity::new(EntityId(2), "Part", 100.0, 500.0, true);
    part.distance_remaining = 10000.0; // 100.0 AV
    part.action_delay_locked = true; // e.g., WhitelistChangeReason: 30 with no entity whitelist
    world.add_entity(part);
    world.sync_views_fast();

    let mut ctx = ExecutionContext::new("Boss", "Ab_Init");

    // Non-init SetActionDelayNearTarget still respects action_delay_locked.
    let near_non_init = serde_json::json!({
        "$type": "RPG.GameCore.SetActionDelayNearTarget",
        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam" },
        "NearTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
        "NearType": "After",
        "IsInit": false
    });
    world.execute_task(&near_non_init, &mut ctx).unwrap();
    assert!((world.get_entity("Part").unwrap().distance_remaining - 10000.0).abs() < 1e-6);

    // IsInit: true initializes position even when locked with no entity whitelist.
    let near_init = serde_json::json!({
        "$type": "RPG.GameCore.SetActionDelayNearTarget",
        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam" },
        "NearTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
        "NearType": "After",
        "IsInit": true
    });
    world.execute_task(&near_init, &mut ctx).unwrap();
    let part_av = world.get_entity("Part").unwrap().distance_remaining / 100.0;
    assert!((part_av - 50.0001).abs() < 1e-3, "expected ~50.0001 AV, got {part_av}");

    // ForceSyncActionDelayLink also syncs locked followers to the owner's runway.
    world.get_entity_mut("Boss").unwrap().distance_remaining = 4000.0; // 20.0 AV
    let force_sync = serde_json::json!({
        "$type": "RPG.GameCore.ForceSyncActionDelayLink",
        "LinkOwner": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
        "Follower": { "$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam" }
    });
    world.execute_task(&force_sync, &mut ctx).unwrap();
    let part_av_after = world.get_entity("Part").unwrap().distance_remaining / 100.0;
    assert!(
        (part_av_after - 20.0001).abs() < 1e-3,
        "expected ~20.0001 AV after force sync, got {part_av_after}"
    );
}

#[test]
fn test_zero_toughness_body_part_has_zero_tdr() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Boss", 150.0, 10000.0, true));
    world.summon_blueprints.insert(
        9002,
        SummonMonsterBlueprint {
            debuff_resist: FxHashMap::default(),
            effect_hit_rate: 0.0,
            monster_id: 9002,
            monster_template_id: 9002,
            name: "ZeroStancePart".to_string(),
            rank: "Elite".to_string(),
            level: 80,
            max_hp: 5000.0,
            base_atk: 100.0,
            base_def: 500.0,
            base_speed: 100.0,
            max_toughness: 0.0,
            initial_distance: 10000.0,
            initial_delay_ratio: 1.0,
            is_boss: false,
            weaknesses: Vec::new(),
            damage_res: FxHashMap::default(),
            effect_res: 0.0,
            ability_list: Vec::new(),
            passive_start_abilities: Vec::new(),
            initial_dynamics: FxHashMap::default(),
            custom_value_tag_hashes: FxHashSet::default(),
            ai_spec_json: None,
            max_phase: 1,
            phase_max_hps: vec![5000.0],
            phase_max_toughnesses: vec![0.0],
            stance_count: 1,
            summon_ids: Vec::new(),
        },
    );
    let task = serde_json::json!({
        "$type": "RPG.GameCore.ConstructBodyPart",
        "PartName": "LeftPart",
        "MonsterID": { "IsDynamic": false, "FixedValue": { "Value": 9002 } },
        "TeamLocationOffset": -1
    });
    let mut ctx = ExecutionContext::new("Boss", "Ab_Init");
    world.execute_task(&task, &mut ctx).unwrap();
    let part = world.get_entity("ZeroStancePart_1").unwrap();
    assert_eq!(part.max_toughness, 0.0);
    assert_eq!(part.toughness_dmg_reduction, 0.0);
}

#[test]
fn test_departed_lifecycle_events_dispatch_and_update_views() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Hero", 100.0, 1000.0, false));
    world.add_entity(Entity::new(EntityId(2), "Ally", 100.0, 1000.0, false));
    world.sync_views_fast();

    let ab_json = serde_json::json!({
        "Modifiers": {
            "M_Observer": {
                "_CallbackList": [
                    {
                        "Event": "OnListenDepartedStart",
                        "CallbackConfig": [{
                            "$type": "RPG.GameCore.SetDynamicValueByCharacterCount",
                            "ContextScope": "ContextModifier",
                            "DynamicKey": "_AliveCountStart",
                            "ReadTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "AllLightTeam" },
                            "AliveOnly": true
                        }]
                    },
                    {
                        "Event": "OnListenDepartedEnd",
                        "CallbackConfig": [{
                            "$type": "RPG.GameCore.SetDynamicValueByCharacterCount",
                            "ContextScope": "ContextModifier",
                            "DynamicKey": "_AliveCountEnd",
                            "ReadTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "AllLightTeam" },
                            "AliveOnly": true
                        }]
                    }
                ]
            },
            "M_Depart": {
                "_CallbackList": [
                    {
                        "Event": "OnStack",
                        "CallbackConfig": [{ "$type": "RPG.GameCore.AttachEntityDeparted" }]
                    }
                ]
            }
        }
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_Depart", &ab_json.to_string())
        .unwrap();

    let ctx = ExecutionContext::new("Hero", "Ab_Depart");
    let uid_obs = world
        .add_modifier_with_lifecycle(
            "Hero", "M_Observer", "Ab_Depart", None, None, None, false, None, false,
            FxHashMap::default(), FxHashMap::default(), false, &ctx,
        )
        .unwrap()
        .unwrap();
    let uid_dep = world
        .add_modifier_with_lifecycle(
            "Ally", "M_Depart", "Ab_Depart", None, None, None, false, None, false,
            FxHashMap::default(), FxHashMap::default(), false, &ctx,
        )
        .unwrap()
        .unwrap();
    assert!(world.get_entity("Ally").unwrap().is_departed);
    let m_obs = world.modifier_engine.get_modifier(uid_obs).unwrap();
    assert_eq!(m_obs.dynamic_values.get(&dotnet_hash("_AliveCountStart")).copied(), Some(1.0));

    world.destroy_modifier_with_lifecycle(uid_dep).unwrap();
    assert!(!world.get_entity("Ally").unwrap().is_departed);
    let m_obs = world.modifier_engine.get_modifier(uid_obs).unwrap();
    assert_eq!(m_obs.dynamic_values.get(&dotnet_hash("_AliveCountEnd")).copied(), Some(2.0));
}

#[test]
fn test_by_current_skill_target_type_is_dynamic() {
    let mut world = BattleWorld::new();
    let mut caster = Entity::new(EntityId(1), "Support", 100.0, 1000.0, false);
    caster.dynamic_target_skill_keys.insert("SkillBounce".to_string());
    world.add_entity(caster);
    world.add_entity(Entity::new(EntityId(2), "Hero", 100.0, 1000.0, false));
    world.sync_views_fast();

    let pred = serde_json::json!({
        "$type": "RPG.GameCore.ByCurrentSkillTargetType",
        "IsDynamic": "True"
    });
    let mut ctx = ExecutionContext::new("Hero", "");
    ctx.param_entity_id = Some("Support".to_string());
    ctx.skill_target_ids = vec!["Hero".to_string()];

    // Non-dynamic targeted skill with non-empty skill_target_ids must return false.
    world.current_skill_actor = "Support".to_string();
    world.current_skill_name = "Skill02".to_string();
    assert!(!eval_predicate(&world, Some(&pred), &ctx).unwrap());

    // Dynamic-target skill returns true.
    world.current_skill_name = "SkillBounce".to_string();
    assert!(eval_predicate(&world, Some(&pred), &ctx).unwrap());
}

#[test]
fn test_set_dynamic_value_by_status_resistance_reads_debuff_resist_flag() {
    let mut world = BattleWorld::new();
    let mut target = Entity::new(EntityId(1), "Target", 100.0, 1000.0, true);
    target.debuff_resist.insert("STAT_CTRL".to_string(), 1.0);
    target.debuff_resist.insert("OtherFlag".to_string(), 0.25);
    world.add_entity(target);
    world.add_entity(Entity::new(EntityId(2), "Source", 100.0, 1000.0, false));
    let mut ctx = ExecutionContext::new("Source", "Probe");
    ctx.modifier_owner_id = Some("Target".to_string());
    let task = serde_json::json!({
        "$type": "RPG.GameCore.SetDynamicValueByStatusResistance",
        "DynamicKey": "MDF_HaveCTRLResistance",
        "ReadTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
        "Flag": "STAT_CTRL"
    });
    world.execute_task(&task, &mut ctx).unwrap();
    let key = dotnet_hash("MDF_HaveCTRLResistance");
    let value = world.entity_dynamics.get(&("Source".to_string(), key)).copied().unwrap_or(-1.0);
    assert!((value - 1.0).abs() < 1e-9);

    // A flag with no resistance entry reads as zero, not as an error.
    let mut missing = task.clone();
    missing["Flag"] = serde_json::json!("STAT_FROZEN");
    world.execute_task(&missing, &mut ctx).unwrap();
    let value = world.entity_dynamics.get(&("Source".to_string(), key)).copied().unwrap_or(-1.0);
    assert!(value.abs() < 1e-9);
}

#[test]
fn test_target_to_team_center_distance_writes_presentation_ratio() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Attacker", 100.0, 1000.0, false));
    world.add_entity(Entity::new(EntityId(2), "Target", 100.0, 1000.0, true));
    let mut ctx = ExecutionContext::new("Attacker", "EnhancedBasic");
    ctx.ability_target_ids = vec!["Target".to_string()];
    let task = serde_json::json!({
        "$type": "RPG.GameCore.SetDynamicValueByTargetToTeamCenterDistance",
        "DynamicKey": "DV_PositionOffsetRatio",
        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
        "AliveOnly": false
    });
    world.execute_task(&task, &mut ctx).unwrap();
    let key = dotnet_hash("DV_PositionOffsetRatio");
    assert_eq!(world.entity_dynamics.get(&("Target".to_string(), key)).copied(), Some(0.0));
}

#[test]
fn test_set_level_by_stage_level_uses_world_stage_difficulty() {
    let mut world = BattleWorld::new();
    world.stage_level = 95;
    world.add_entity(Entity::new(EntityId(1), "Owner", 100.0, 1000.0, false));
    let mut ctx = ExecutionContext::new("Owner", "Probe");
    ctx.modifier_owner_id = Some("Owner".to_string());
    let task = serde_json::json!({
        "$type": "RPG.GameCore.SetLevel",
        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
        "ByStageLevel": true
    });
    world.execute_task(&task, &mut ctx).unwrap();
    assert_eq!(world.get_entity("Owner").unwrap().level, 95);
}

#[test]
fn test_set_dynamic_value_by_adsorption_snaps_noise_then_rounds() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Owner", 100.0, 1000.0, false));
    let mut ctx = ExecutionContext::new("Owner", "Probe");
    let key = dotnet_hash("_ExtraSP_PercentCount");
    ctx.local_dynamics.insert(key, 31.99997);
    let task = serde_json::json!({
        "$type": "RPG.GameCore.SetDynamicValueByAdsorption",
        "DynamicKey": "_ExtraSP_PercentCount",
        "RoundingType": "Floor",
        "AdsorptionConfig": {"AdsorptionThresh": {"Value": 0.0001}}
    });
    world.execute_task(&task, &mut ctx).unwrap();
    assert!((ctx.local_dynamics[&key] - 32.0).abs() < 1e-9);

    // Residue outside the threshold is not promoted, while Floor still applies.
    ctx.local_dynamics.insert(key, 31.98);
    world.execute_task(&task, &mut ctx).unwrap();
    assert!((ctx.local_dynamics[&key] - 31.0).abs() < 1e-9);

    // Without RoundingType a near-integer accumulator snaps to that integer.
    let tmp_key = dotnet_hash("_tmpTeamAddSP");
    ctx.local_dynamics.insert(tmp_key, 2.99996);
    let sp_task = serde_json::json!({
        "$type": "RPG.GameCore.SetDynamicValueByAdsorption",
        "DynamicKey": "_tmpTeamAddSP",
        "AdsorptionConfig": {"AdsorptionThresh": {"Value": 0.0001}}
    });
    world.execute_task(&sp_task, &mut ctx).unwrap();
    assert!((ctx.local_dynamics[&tmp_key] - 3.0).abs() < 1e-9);
}

#[test]
fn test_set_dynamic_value_by_adsorption_fractional_digit_uses_decimal_grid() {
    // Verified PropertyAdsorption RVA 0x1F1D0AE0: digits=2 -> grid 1/100.
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Owner", 100.0, 1000.0, false));
    let mut ctx = ExecutionContext::new("Owner", "Probe");
    let key = dotnet_hash("_VerifiedFractionalAdsorption");
    let task = serde_json::json!({
        "$type": "RPG.GameCore.SetDynamicValueByAdsorption",
        "DynamicKey": "_VerifiedFractionalAdsorption",
        "AdsorptionConfig": {
            "AdsorptionThresh": {"Value": 0.004},
            "FractionalDigit": 2
        }
    });
    // 1.234 -> fractional 0.4 in scaled space <= 0.4 -> snaps DOWN to 1.23.
    ctx.local_dynamics.insert(key, 1.234);
    world.execute_task(&task, &mut ctx).unwrap();
    assert!((ctx.local_dynamics[&key] - 1.23).abs() < 1e-9, "got {}", ctx.local_dynamics[&key]);
    // 1.236 -> fractional 0.6, distance to next grid 0.4 <= 0.4 -> snaps UP to 1.24.
    ctx.local_dynamics.insert(key, 1.236);
    world.execute_task(&task, &mut ctx).unwrap();
    assert!((ctx.local_dynamics[&key] - 1.24).abs() < 1e-9, "got {}", ctx.local_dynamics[&key]);
    // 1.2341 has fractional 0.41 > scaled tolerance 0.4 -> stays outside the 1/100 grid.
    ctx.local_dynamics.insert(key, 1.2341);
    world.execute_task(&task, &mut ctx).unwrap();
    assert!((ctx.local_dynamics[&key] - 1.2341).abs() < 1e-12);

    // DynamicFloat-shaped FractionalDigit is evaluated, not silently treated as 0.
    let dynamic_digit_task = serde_json::json!({
        "$type": "RPG.GameCore.SetDynamicValueByAdsorption",
        "DynamicKey": "_VerifiedFractionalAdsorption",
        "AdsorptionConfig": {
            "AdsorptionThresh": {"Value": 0.004},
            "FractionalDigit": {"Value": 2}
        }
    });
    ctx.local_dynamics.insert(key, 1.236);
    world.execute_task(&dynamic_digit_task, &mut ctx).unwrap();
    assert!((ctx.local_dynamics[&key] - 1.24).abs() < 1e-9);

    // Up-snap to an exact integer must not land one ULP below N before Floor.
    let floor_task = serde_json::json!({
        "$type": "RPG.GameCore.SetDynamicValueByAdsorption",
        "DynamicKey": "_VerifiedFractionalAdsorption",
        "RoundingType": "Floor",
        "AdsorptionConfig": {"AdsorptionThresh": {"Value": 0.0001}}
    });
    for value in [2.99996, 7.99993, 12.99996] {
        ctx.local_dynamics.insert(key, value);
        world.execute_task(&floor_task, &mut ctx).unwrap();
        let expected = value.round();
        assert_eq!(ctx.local_dynamics[&key], expected, "Floor after up-snap for {value}");
    }
}

#[test]
fn test_internal_trace_records_adsorption_input_snapped_rounding_and_output() {
    use crate::internal_trace::{InternalEventKind, INTERNAL_TRACE_SCHEMA};

    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Owner", 100.0, 1000.0, false));
    world.current_av = 12.5;
    world.internal_trace.enable(16);

    let mut ctx = ExecutionContext::new("Owner", "Probe");
    let key = dotnet_hash("_TraceAdsorption");
    ctx.local_dynamics.insert(key, 1.236);
    let task = serde_json::json!({
        "$type": "RPG.GameCore.SetDynamicValueByAdsorption",
        "DynamicKey": "_TraceAdsorption",
        "RoundingType": "Floor",
        "AdsorptionConfig": {
            "AdsorptionThresh": {"Value": 0.004},
            "FractionalDigit": {"Value": 2}
        }
    });
    world.execute_task(&task, &mut ctx).unwrap();
    assert_eq!(ctx.local_dynamics[&key], 1.0);

    let records = world.internal_trace.records();
    // Adsorption evaluation, local-dynamic write, then entity-dynamic write.
    assert_eq!(records.len(), 3);
    assert_eq!(records[0].schema, INTERNAL_TRACE_SCHEMA);
    assert_eq!(records[0].seq, 0);
    assert_eq!(records[0].av, 12.5);
    assert_eq!(
        records[0].event,
        InternalEventKind::Adsorption {
            site: "task.SetDynamicValueByAdsorption".to_string(),
            entity: Some("Owner".to_string()),
            key: Some("_TraceAdsorption".to_string()),
            key_hash: Some(key),
            input: 1.236,
            threshold: 0.004,
            fractional_digits: 2,
            snapped: 1.24,
            rounding: Some("Floor".to_string()),
            output: 1.0,
        }
    );
    assert_eq!(
        records[1].event,
        InternalEventKind::DynamicWrite {
            site: "world.write_dynamic_to_target.local".to_string(),
            scope: String::new(),
            entity: None,
            modifier_uid: None,
            key_hash: key,
            had_previous: true,
            before: 1.236,
            requested: 1.0,
            after: 1.0,
        }
    );
    assert_eq!(
        records[2].event,
        InternalEventKind::DynamicWrite {
            site: "world.set_entity_dynamic_and_notify".to_string(),
            scope: "entity_dynamic".to_string(),
            entity: Some("Owner".to_string()),
            modifier_uid: None,
            key_hash: key,
            had_previous: false,
            before: 0.0,
            requested: 1.0,
            after: 1.0,
        }
    );
    let jsonl = world.internal_trace.to_jsonl().unwrap();
    assert_eq!(jsonl.lines().count(), 3);
    let parsed: crate::internal_trace::InternalTraceRecord =
        serde_json::from_str(jsonl.lines().next().unwrap()).unwrap();
    assert_eq!(parsed, records[0]);
}

#[test]
fn test_internal_trace_dynamic_write_tracks_previous_slot_and_equip_targets() {
    use crate::internal_trace::InternalEventKind;

    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Owner", 100.0, 1000.0, false));
    world.current_av = 5.0;
    world.internal_trace.enable(16);
    let key = dotnet_hash("_TraceDynamicWrites");

    world.set_equip_dynamic("Owner".to_string(), "Ab_Trace".to_string(), key, 0.25);
    world.set_equip_dynamic("Owner".to_string(), "Ab_Trace".to_string(), key, 0.5);
    world
        .set_entity_dynamic_and_notify("Owner", key, 1.0)
        .unwrap();
    world
        .set_entity_dynamic_and_notify("Owner", key, 2.0)
        .unwrap();

    let records = world.internal_trace.records();
    assert_eq!(records.len(), 4);
    match &records[0].event {
        InternalEventKind::DynamicWrite {
            site,
            scope,
            entity,
            modifier_uid,
            key_hash,
            had_previous,
            before,
            requested,
            after,
        } => {
            assert_eq!(site, "world.set_equip_dynamic");
            assert_eq!(scope, "equip_dynamic");
            assert_eq!(entity.as_deref(), Some("Owner"));
            assert_eq!(*modifier_uid, None);
            assert_eq!(*key_hash, key);
            assert!(!had_previous);
            assert_eq!((*before, *requested, *after), (0.0, 0.25, 0.25));
        }
        other => panic!("expected equip dynamic write, got {other:?}"),
    }
    match &records[1].event {
        InternalEventKind::DynamicWrite {
            site,
            had_previous,
            before,
            requested,
            after,
            ..
        } => {
            assert_eq!(site, "world.set_equip_dynamic");
            assert!(had_previous);
            assert_eq!((*before, *requested, *after), (0.25, 0.5, 0.5));
        }
        other => panic!("expected equip overwrite, got {other:?}"),
    }
    match &records[2].event {
        InternalEventKind::DynamicWrite {
            site,
            scope,
            entity,
            had_previous,
            before,
            requested,
            after,
            ..
        } => {
            assert_eq!(site, "world.set_entity_dynamic_and_notify");
            assert_eq!(scope, "entity_dynamic");
            assert_eq!(entity.as_deref(), Some("Owner"));
            assert!(!had_previous);
            assert_eq!((*before, *requested, *after), (0.0, 1.0, 1.0));
        }
        other => panic!("expected entity dynamic insert, got {other:?}"),
    }
    match &records[3].event {
        InternalEventKind::DynamicWrite {
            had_previous,
            before,
            requested,
            after,
            ..
        } => {
            assert!(had_previous);
            assert_eq!((*before, *requested, *after), (1.0, 2.0, 2.0));
        }
        other => panic!("expected entity dynamic overwrite, got {other:?}"),
    }
    let parsed: Vec<crate::internal_trace::InternalTraceRecord> = world
        .internal_trace
        .to_jsonl()
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(parsed, records);

    // Template-scoped and local-fallback branches of write_dynamic_scoped.
    let task_map = serde_json::json!({"ContextScope": "ContextTaskTemplate"});
    let task_obj = task_map.as_object().unwrap();
    world.internal_trace.clear();
    let mut template_ctx = ExecutionContext::new("Owner", "Ab_Trace");
    let mut initial_template = FxHashMap::default();
    initial_template.insert(key, 1.0);
    template_ctx.template_dynamics = Some(std::sync::Arc::new(initial_template));
    world
        .write_dynamic_scoped(task_obj, &mut template_ctx, key, 2.5)
        .unwrap();
    assert_eq!(
        template_ctx.template_dynamics.as_ref().unwrap().get(&key).copied(),
        Some(2.5)
    );
    let template_records = world.internal_trace.records();
    assert_eq!(template_records.len(), 1);
    match &template_records[0].event {
        InternalEventKind::DynamicWrite {
            site,
            scope,
            entity,
            modifier_uid,
            key_hash,
            had_previous,
            before,
            requested,
            after,
        } => {
            assert_eq!(site, "world.write_dynamic_scoped.template_dynamic");
            assert_eq!(scope, "ContextTaskTemplate");
            assert_eq!(*entity, None);
            assert_eq!(*modifier_uid, None);
            assert_eq!(*key_hash, key);
            assert!(had_previous);
            assert_eq!((*before, *requested, *after), (1.0, 2.5, 2.5));
        }
        other => panic!("expected template dynamic write, got {other:?}"),
    }

    world.internal_trace.clear();
    let mut local_ctx = ExecutionContext::new("Owner", "Ab_Trace");
    world
        .write_dynamic_scoped(task_obj, &mut local_ctx, key, 3.5)
        .unwrap();
    assert_eq!(local_ctx.local_dynamics.get(&key).copied(), Some(3.5));
    let local_records = world.internal_trace.records();
    assert_eq!(local_records.len(), 1);
    match &local_records[0].event {
        InternalEventKind::DynamicWrite {
            site,
            scope,
            had_previous,
            before,
            requested,
            after,
            ..
        } => {
            assert_eq!(site, "world.write_dynamic_scoped.local");
            assert_eq!(scope, "ContextTaskTemplate");
            assert!(!had_previous);
            assert_eq!((*before, *requested, *after), (0.0, 3.5, 3.5));
        }
        other => panic!("expected local-fallback dynamic write, got {other:?}"),
    }
}

#[test]
fn test_dynamic_context_restore_and_superbreak_default_trace() {
    use crate::internal_trace::InternalEventKind;

    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Owner", 100.0, 1000.0, false));
    world.current_av = 3.0;
    world.internal_trace.enable(64);

    // Building a SuperBreak template context inserts the default -1 marker once.
    let empty_map = serde_json::json!({});
    let ctx_for_build = ExecutionContext::new("Owner", "Ab_Tpl");
    let sub = world.build_template_sub_ctx(
        empty_map.as_object().unwrap(),
        &ctx_for_build,
        "Test_SuperBreak_Template",
    );
    assert_eq!(
        sub.template_dynamics
            .as_ref()
            .and_then(|td| td.get(&-949434255).copied()),
        Some(-1.0)
    );
    let build_records = world.internal_trace.records();
    assert_eq!(build_records.len(), 1);
    match &build_records[0].event {
        InternalEventKind::DynamicWrite {
            site,
            scope,
            entity,
            modifier_uid,
            key_hash,
            had_previous,
            before,
            requested,
            after,
        } => {
            assert_eq!(site, "world.build_template_sub_ctx.superbreak_default");
            assert_eq!(scope, "ContextTaskTemplate");
            assert_eq!(*entity, None);
            assert_eq!(*modifier_uid, None);
            assert_eq!(*key_hash, -949434255);
            assert!(!had_previous);
            assert_eq!((*before, *requested, *after), (0.0, -1.0, -1.0));
        }
        other => panic!("expected superbreak default DynamicWrite, got {other:?}"),
    }

    // Caller already has local ShadowKey=5; template DynamicValues shadows it
    // with 9 for the template execution and scope exit restores 5.
    let ability = serde_json::json!({
        "TaskListTemplate": [
            {
                "Name": "Tpl_Restore",
                "TaskList": []
            }
        ],
        "OnStart": [{
            "$type": "RPG.GameCore.IncludeTaskListTemplate",
            "Name": "Tpl_Restore",
            "DynamicValues": {"ShadowKey": {"FixedValue": {"Value": 9.0}}}
        }]
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_Tpl", &ability.to_string())
        .unwrap();
    world.internal_trace.clear();
    let key = dotnet_hash("ShadowKey");
    let mut ctx = ExecutionContext::new("Owner", "Ab_Tpl");
    ctx.local_dynamics.insert(key, 5.0);
    let include = serde_json::json!({
        "$type": "RPG.GameCore.IncludeTaskListTemplate",
        "Name": "Tpl_Restore",
        "DynamicValues": {"ShadowKey": {"FixedValue": {"Value": 9.0}}}
    });
    world.execute_task(&include, &mut ctx).unwrap();
    assert_eq!(ctx.local_dynamics.get(&key).copied(), Some(5.0));
    let restores: Vec<_> = world
        .internal_trace
        .records()
        .into_iter()
        .filter_map(|r| match r.event {
            InternalEventKind::DynamicContextRestore {
                site,
                key_hash,
                before,
                restored,
            } if key_hash == key => Some((site, before, restored)),
            _ => None,
        })
        .collect();
    assert_eq!(
        restores,
        vec![
            (
                "world.exec_include_template.template_restore".to_string(),
                Some(9.0),
                None
            ),
            (
                "world.exec_include_template.local_restore".to_string(),
                Some(9.0),
                Some(5.0)
            ),
        ]
    );
    // Only the compiled call should emit a compiled restore record.
    world.internal_trace.clear();
    world.execute_ability("Ab_Tpl", ctx, "OnStart").unwrap();
    assert!(world.internal_trace.records().iter().any(|r| matches!(
        &r.event, InternalEventKind::DynamicContextRestore {
            site, key_hash, before: Some(9.0), restored: None,
        } if *key_hash == key && site == "world.exec_compiled_include_template.template_restore"
    )));
}

#[test]
fn test_internal_trace_records_modifier_onstack_property_write_and_set_value() {
    use crate::internal_trace::InternalEventKind;

    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Owner", 100.0, 1000.0, false));
    let ability = serde_json::json!({
        "OnStart": [
            {
                "$type": "RPG.GameCore.AddModifier",
                "TargetType": {"Alias": "Caster"},
                "ModifierName": "M_Trace"
            },
            {
                "$type": "RPG.GameCore.SetModifierValue",
                "ModifierName": {"Value": "M_Trace"},
                "ModifyFunction": "Add"
            }
        ],
        "Modifiers": {
            "M_Trace": {
                "Stacking": "Stack",
                "Count": {"FixedValue": {"Value": 3}},
                "MaxLayer": {"FixedValue": {"Value": 5}},
                "LifeTime": {"FixedValue": {"Value": 10}},
                "_CallbackList": [
                    {
                        "Event": "OnStack",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.StackProperty",
                                "TargetType": {
                                    "$type": "RPG.GameCore.TargetAlias",
                                    "Alias": "ModifierOwnerEntity"
                                },
                                "Property": "SpeedDelta",
                                "PropertyValue": {"FixedValue": {"Value": 4.0}}
                            }
                        ]
                    },
                    {
                        "Event": "OnBeforeHitAll",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.ModifyDamageData",
                                "Property": "AllDamageTypeAddedRatio",
                                "Value": {"FixedValue": {"Value": 0.1}}
                            }
                        ]
                    }
                ]
            }
        }
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_Trace", &ability.to_string())
        .unwrap();
    world.current_av = 7.25;
    world.internal_trace.enable(64);

    let ctx = ExecutionContext::new("Owner", "Ab_Trace");
    world.execute_ability("Ab_Trace", ctx, "OnStart").unwrap();

    let modifier = world
        .modifier_engine
        .by_uid
        .values()
        .find(|m| m.name == "M_Trace")
        .expect("trace modifier should survive Add(-1)");
    assert_eq!(modifier.layer, 2);
    assert_eq!(modifier.properties.get("SpeedDelta").copied(), Some(4.0));

    let records = world.internal_trace.records();
    assert_eq!(records[0].av, 7.25);
    assert_eq!(records.iter().map(|r| r.seq).collect::<Vec<_>>(), (0..records.len() as u64).collect::<Vec<_>>());

    let on_stack = records.iter().find_map(|r| match &r.event {
        InternalEventKind::ModifierOnStack { owner, modifier, is_new, before_layer, after_layer, before_life_time, .. } => {
            Some((owner, modifier, *is_new, *before_layer, *after_layer, *before_life_time))
        }
        _ => None,
    }).expect("on_stack event");
    assert_eq!(on_stack.0, "Owner");
    assert_eq!(on_stack.1, "M_Trace");
    assert!(on_stack.2);
    assert_eq!(on_stack.3, 3);
    assert_eq!(on_stack.4, 3);
    assert_eq!(on_stack.5, Some(10.0));

    let property = records.iter().find_map(|r| match &r.event {
        InternalEventKind::PropertyWrite { modifier, property, requested, is_refresh, is_convert, before, after, .. } => {
            (modifier == "M_Trace").then_some((property, *requested, *is_refresh, *is_convert, *before, *after))
        }
        _ => None,
    }).expect("property_write event");
    assert_eq!(property.0, "SpeedDelta");
    assert_eq!(property.1, 4.0);
    assert!(!property.2);
    assert!(!property.3);
    assert_eq!(property.4, None);
    assert_eq!(property.5, Some(4.0));

    let set_value = records.iter().find_map(|r| match &r.event {
        InternalEventKind::ModifierValueSet { modifier, value_type, modify_function, requested, before_layer, after_layer, destroy_requested, .. } => {
            (modifier == "M_Trace").then_some((value_type, modify_function, *requested, *before_layer, *after_layer, *destroy_requested))
        }
        _ => None,
    }).expect("modifier_value_set event");
    assert_eq!(set_value.0, "Count");
    assert_eq!(set_value.1, "Add");
    assert_eq!(set_value.2, -1.0);
    assert_eq!(set_value.3, 3);
    assert_eq!(set_value.4, 2);
    assert!(!set_value.5);
    assert!(
        !records.iter().any(|r| matches!(
            r.event,
            InternalEventKind::ModifierValueSetLifetimeShadow { .. }
        )),
        "implicit Count writes must not enter the explicit-LifeTime shadow"
    );

    let expected_modifier_uid = modifier.uid;
    // Read accessor emits its observed value without changing the read API's &self contract.
    world.internal_trace.clear();
    let layer = world.read_modifier_value("Owner", "M_Trace", "Layer", None);
    assert_eq!(layer, Some(2.0));
    let reads = world.internal_trace.records();
    assert_eq!(reads.len(), 1);
    match &reads[0].event {
        InternalEventKind::ModifierValueGet {
            site,
            owner,
            modifier,
            uid,
            value_type,
            value,
        } => {
            assert_eq!(site, "world.read_modifier_value");
            assert_eq!(owner.as_deref(), Some("Owner"));
            assert_eq!(modifier.as_deref(), Some("M_Trace"));
            assert_eq!(*uid, Some(expected_modifier_uid));
            assert_eq!(value_type, "Layer");
            assert_eq!(*value, 2.0);
        }
        other => panic!("expected modifier_value_get, got {other:?}"),
    }

    // A generic dispatch with a registered listener is observable on the same timeline.
    world.internal_trace.clear();
    let mut dispatch_ctx = ExecutionContext::new("Owner", "Ab_Trace");
    world
        .dispatch_event_ex("OnBeforeHitAll", Some("Owner"), None, &mut dispatch_ctx)
        .unwrap();
    assert!(
        world.internal_trace.records().iter().any(|record| {
            matches!(
                &record.event,
                InternalEventKind::EventDispatch { event_name, numeric_id, owner: Some(owner), .. }
                    if event_name == "OnBeforeHitAll" && owner == "Owner" && numeric_id.is_none()
            )
        }),
        "expected EventDispatch record for OnBeforeHitAll"
    );
}

#[test]
fn test_onstack_shadow_matches_legacy_existing_stack_layer_add_and_clamp() {
    use crate::internal_trace::InternalEventKind;

    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Owner", 100.0, 1000.0, false));
    let ability = serde_json::json!({
        "OnStart": [
            {"$type": "RPG.GameCore.AddModifier", "TargetType": {"Alias": "Caster"}, "ModifierName": "M_StackShadow"},
            {"$type": "RPG.GameCore.AddModifier", "TargetType": {"Alias": "Caster"}, "ModifierName": "M_StackShadow"},
            {"$type": "RPG.GameCore.AddModifier", "TargetType": {"Alias": "Caster"}, "ModifierName": "M_StackShadow"}
        ],
        "Modifiers": {
            "M_StackShadow": {
                "Stacking": "Stack",
                "Count": {"FixedValue": {"Value": 1}},
                "LayerAddWhenStack": {"FixedValue": {"Value": 2}},
                "MaxLayer": {"FixedValue": {"Value": 5}}
            }
        }
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_StackShadow", &ability.to_string())
        .unwrap();
    world.internal_trace.enable(64);
    let ctx = ExecutionContext::new("Owner", "Ab_StackShadow");
    world.execute_ability("Ab_StackShadow", ctx, "OnStart").unwrap();

    let modifier = world
        .modifier_engine
        .by_uid
        .values()
        .find(|m| m.name == "M_StackShadow")
        .expect("stack modifier");
    assert_eq!(modifier.layer, 5);
    assert_eq!(modifier.max_layer, 5);

    let shadows: Vec<_> = world
        .internal_trace
        .records()
        .into_iter()
        .filter_map(|r| match r.event {
            InternalEventKind::ModifierOnStackShadow {
                owner,
                modifier,
                before_layer,
                legacy_after_layer,
                modeled_after_layer,
                base_max_layer,
                layer_add_when_stack,
                matched,
                ..
            } if modifier == "M_StackShadow" => Some((
                owner,
                before_layer,
                legacy_after_layer,
                modeled_after_layer,
                base_max_layer,
                layer_add_when_stack,
                matched,
            )),
            _ => None,
        })
        .collect();
    assert_eq!(shadows.len(), 2, "only refresh calls should emit shadow");
    assert_eq!(shadows[0], ("Owner".to_string(), 1, 3, 3, 5, 2, true));
    assert_eq!(shadows[1], ("Owner".to_string(), 3, 5, 5, 5, 2, true));
}

#[test]
fn test_onstack_shadow_skips_replace_count_layer_updates() {
    use crate::internal_trace::InternalEventKind;

    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Owner", 100.0, 1000.0, false));
    let ability = serde_json::json!({
        "OnStart": [
            {"$type": "RPG.GameCore.AddModifier", "TargetType": {"Alias": "Caster"}, "ModifierName": "M_ReplaceCount"},
            {"$type": "RPG.GameCore.AddModifier", "TargetType": {"Alias": "Caster"}, "ModifierName": "M_ReplaceCount"}
        ],
        "Modifiers": {
            "M_ReplaceCount": {
                "Stacking": "Replace",
                "Count": {"FixedValue": {"Value": 3}},
                "MaxLayer": {"FixedValue": {"Value": 5}}
            }
        }
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_ReplaceCount", &ability.to_string())
        .unwrap();
    world.internal_trace.enable(64);
    let ctx = ExecutionContext::new("Owner", "Ab_ReplaceCount");
    world.execute_ability("Ab_ReplaceCount", ctx, "OnStart").unwrap();
    let modifier = world
        .modifier_engine
        .by_uid
        .values()
        .find(|m| m.name == "M_ReplaceCount")
        .expect("replace modifier");
    assert_eq!(modifier.layer, 3);
    // Replace/Count changes are not the fixed-positive Stack OnStack rule;
    // the shadow must stay silent instead of comparing incomparable paths.
    assert!(world.internal_trace.records().iter().all(|r| {
        !matches!(r.event, InternalEventKind::ModifierOnStackShadow { .. })
    }));
}

#[test]
fn test_property_adsorption_shadow_previews_write_time_snap_without_mutating_legacy_map() {
    use crate::internal_trace::InternalEventKind;

    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Owner", 100.0, 1000.0, false));
    let ability = serde_json::json!({
        "OnStart": [
            {
                "$type": "RPG.GameCore.AddModifier",
                "TargetType": {"Alias": "Caster"},
                "ModifierName": "M_Shadow"
            }
        ],
        "Modifiers": {
            "M_Shadow": {
                "Stacking": "Stack",
                "Count": {"FixedValue": {"Value": 1}},
                "_CallbackList": [
                    {
                        "Event": "OnStack",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.StackProperty",
                                "TargetType": {
                                    "$type": "RPG.GameCore.TargetAlias",
                                    "Alias": "ModifierOwnerEntity"
                                },
                                "Property": "BreakDamageAddedRatio",
                                "PropertyValue": {"FixedValue": {"Value": 1.23410000003}}
                            }
                        ]
                    }
                ]
            }
        }
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_Shadow", &ability.to_string())
        .unwrap();
    world.current_av = 3.5;
    world.internal_trace.enable(64);

    let ctx = ExecutionContext::new("Owner", "Ab_Shadow");
    world.execute_ability("Ab_Shadow", ctx, "OnStart").unwrap();

    let modifier = world
        .modifier_engine
        .by_uid
        .values()
        .find(|m| m.name == "M_Shadow")
        .expect("shadow modifier");
    let actual = modifier
        .properties
        .get("BreakDamageAddedRatio")
        .copied()
        .expect("legacy property write");
    // Shadow mode must not change the production property map: the old engine
    // still stores the raw aggregate. Only the official write-time preview snaps.
    assert_eq!(actual, 1.23410000003);

    let records = world.internal_trace.records();
    let write = records.iter().find_map(|r| match &r.event {
        InternalEventKind::PropertyWrite {
            modifier, property, after, ..
        } if modifier == "M_Shadow" && property == "BreakDamageAddedRatio" => *after,
        _ => None,
    }).expect("property_write actual after");
    assert_eq!(write, actual);

    let shadow = records.iter().find_map(|r| match &r.event {
        InternalEventKind::PropertyAdsorptionShadow {
            site,
            owner,
            modifier,
            property,
            input,
            threshold,
            fractional_digits,
            output,
            error,
            ..
        } if modifier == "M_Shadow" => Some((
            site,
            owner,
            property,
            *input,
            *threshold,
            *fractional_digits,
            *output,
            error,
        )),
        _ => None,
    }).expect("property_adsorption_shadow event");
    assert_eq!(shadow.0, "task.StackPropertyOrModifyProperty.compiled");
    assert_eq!(shadow.1.as_deref(), Some("Owner"));
    assert_eq!(shadow.2, "BreakDamageAddedRatio");
    assert_eq!(shadow.3, actual);
    assert_eq!(shadow.4, 0.00010000006);
    assert_eq!(shadow.5, 3);
    assert_eq!(shadow.6, Some(1.234));
    assert_eq!(*shadow.7, None);
    assert_eq!(world.modifier_engine.by_uid.values().find(|m| m.name == "M_Shadow").unwrap().properties.get("BreakDamageAddedRatio").copied(), Some(actual));
}

#[test]
fn test_shadow_models_break_base_plus_convert_refresh_then_plain_adsorption() {
    use crate::internal_trace::InternalEventKind;

    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Owner", 100.0, 1000.0, false));
    let ability = serde_json::json!({
        "OnStart": [
            {
                "$type": "RPG.GameCore.AddModifier",
                "TargetType": {"Alias": "Caster"},
                "ModifierName": "M_ShadowBC"
            }
        ],
        "Modifiers": {
            "M_ShadowBC": {
                "Stacking": "Stack",
                "Count": {"FixedValue": {"Value": 1}},
                "_CallbackList": [
                    {
                        "Event": "OnStack",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.StackProperty",
                                "Property": "BreakDamageAddedRatioBase",
                                "PropertyValue": {"FixedValue": {"Value": 0.5}}
                            },
                            {
                                "$type": "RPG.GameCore.StackProperty",
                                "Property": "BreakDamageAddedRatioConvert",
                                "PropertyValue": {"FixedValue": {"Value": 0.73410000003}}
                            }
                        ]
                    }
                ]
            }
        }
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_ShadowBC", &ability.to_string())
        .unwrap();
    world.internal_trace.enable(64);
    let ctx = ExecutionContext::new("Owner", "Ab_ShadowBC");
    world.execute_ability("Ab_ShadowBC", ctx, "OnStart").unwrap();

    let modifier = world
        .modifier_engine
        .by_uid
        .values()
        .find(|m| m.name == "M_ShadowBC")
        .expect("shadow Base/Convert modifier");
    // Production legacy map remains untouched: it stores only Base and Convert.
    assert_eq!(
        modifier.properties.get("BreakDamageAddedRatioBase").copied(),
        Some(0.5)
    );
    assert_eq!(
        modifier
            .properties
            .get("BreakDamageAddedRatioConvert")
            .copied(),
        Some(0.73410000003)
    );
    assert!(!modifier.properties.contains_key("BreakDamageAddedRatio"));

    let records = world.internal_trace.records();
    let second = records.iter().find_map(|r| match &r.event {
        InternalEventKind::PropertyAdsorptionShadow {
            property,
            source_property,
            base_value,
            convert_value,
            input,
            output,
            error,
            threshold,
            fractional_digits,
            ..
        } if source_property == "BreakDamageAddedRatioConvert" => Some((
            property,
            *base_value,
            *convert_value,
            *input,
            *output,
            error,
            *threshold,
            *fractional_digits,
        )),
        _ => None,
    }).expect("shadow for Convert-triggered plain refresh");
    assert_eq!(second.0, "BreakDamageAddedRatio");
    assert_eq!(second.1, Some(0.5));
    assert_eq!(second.2, Some(0.73410000003));
    assert_eq!(second.3, 0.5 + 0.73410000003);
    assert_eq!(second.4, Some(1.234));
    assert_eq!(*second.5, None);
    assert_eq!(second.6, 0.00010000006);
    assert_eq!(second.7, 3);
    // The first Base write also triggered a plain-refresh preview with Convert=0.
    let first = records.iter().find_map(|r| match &r.event {
        InternalEventKind::PropertyAdsorptionShadow {
            source_property,
            base_value,
            convert_value,
            output,
            ..
        } if source_property == "BreakDamageAddedRatioBase" => {
            Some((*base_value, *convert_value, *output))
        }
        _ => None,
    }).expect("shadow for Base-triggered plain refresh");
    assert_eq!(first, (Some(0.5), Some(0.0), Some(0.5)));

    // Stat aggregation now uses the effective official plain value
    // adsorp(Base+Convert)=1.234 instead of summing raw Base+Convert directly.
    let (flat, pct) = world.modifier_engine.get_stat_sums(
        "Owner",
        StatType::BreakEffect,
        false,
        None,
        false,
    );
    assert!((flat - 1.234).abs() < 1e-9, "expected absorbed flat sum, got {flat}");
    assert_eq!(pct, 0.0);
    // Convert-bearing modifiers still drop out of EXCLUDE_FROM_STAT_TRANSFERS reads.
    let (flat_transfer_excluded, _) = world.modifier_engine.get_stat_sums(
        "Owner",
        StatType::BreakEffect,
        true,
        None,
        false,
    );
    assert_eq!(flat_transfer_excluded, 0.0);
    // The raw legacy map remains unchanged for direct readers.
    let modifier_after = world
        .modifier_engine
        .by_uid
        .values()
        .find(|m| m.name == "M_ShadowBC")
        .unwrap();
    assert_eq!(
        modifier_after
            .properties
            .get("BreakDamageAddedRatioConvert")
            .copied(),
        Some(0.73410000003)
    );
    assert!(!modifier_after.properties.contains_key("BreakDamageAddedRatio"));

    // The production stat read path records the effective VM aggregate and
    // final gameplay-facing value so official probes can compare real reads.
    world.internal_trace.clear();
    let final_mut = world.calculate_entity_stat("Owner", StatType::BreakEffect, false, None);
    assert!((final_mut - 1.234).abs() < 1e-9);
    let stat_records = world.internal_trace.records();
    assert_eq!(stat_records.len(), 1);
    match &stat_records[0].event {
        InternalEventKind::EffectiveStat {
            site,
            owner,
            stat_type,
            exclude_transfers,
            category,
            base_value,
            vm_flat,
            vm_percent,
            final_value,
        } => {
            assert_eq!(site, "world.calculate_entity_stat");
            assert_eq!(owner, "Owner");
            assert_eq!(stat_type, "BreakEffect");
            assert!(!exclude_transfers);
            assert_eq!(*category, None);
            assert_eq!(*base_value, 0.0);
            assert!((*vm_flat - 1.23410000003).abs() < 1e-12);
            assert_eq!(*vm_percent, 0.0);
            assert!((*final_value - 1.234).abs() < 1e-9);
        }
        other => panic!("expected effective_stat, got {other:?}"),
    }

    world.internal_trace.clear();
    let final_ref = world.calculate_entity_stat_ref("Owner", StatType::BreakEffect, false, None);
    assert!((final_ref - 1.234).abs() < 1e-9);
    let stat_records_ref = world.internal_trace.records();
    assert_eq!(stat_records_ref.len(), 1);
    match &stat_records_ref[0].event {
        InternalEventKind::EffectiveStat {
            site,
            stat_type,
            vm_flat,
            final_value,
            ..
        } => {
            assert_eq!(site, "world.calculate_entity_stat_ref");
            assert_eq!(stat_type, "BreakEffect");
            assert!((*vm_flat - 1.23410000003).abs() < 1e-12);
            assert!((*final_value - 1.234).abs() < 1e-9);
        }
        other => panic!("expected effective_stat from ref read, got {other:?}"),
    }
}

#[test]
fn test_production_elation_base_convert_adsorption_flows_to_effective_stat_trace() {
    use crate::internal_trace::InternalEventKind;

    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Owner", 100.0, 1000.0, false));
    let ability = serde_json::json!({
        "OnStart": [
            {"$type": "RPG.GameCore.AddModifier", "TargetType": {"Alias": "Caster"}, "ModifierName": "M_ElationShadow"}
        ],
        "Modifiers": {
            "M_ElationShadow": {
                "Stacking": "Stack",
                "Count": {"FixedValue": {"Value": 1}},
                "_CallbackList": [
                    {
                        "Event": "OnStack",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.StackProperty",
                                "Property": "ElationDamageAddedRatioBase",
                                "PropertyValue": {"FixedValue": {"Value": 0.5}}
                            },
                            {
                                "$type": "RPG.GameCore.StackProperty",
                                "Property": "ElationDamageAddedRatioConvert",
                                "PropertyValue": {"FixedValue": {"Value": 0.73410000003}}
                            }
                        ]
                    }
                ]
            }
        }
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_ElationShadow", &ability.to_string())
        .unwrap();
    let ctx = ExecutionContext::new("Owner", "Ab_ElationShadow");
    world.execute_ability("Ab_ElationShadow", ctx, "OnStart").unwrap();

    let (flat, pct) = world.modifier_engine.get_stat_sums(
        "Owner",
        StatType::Elation,
        false,
        None,
        false,
    );
    assert!((flat - 1.234).abs() < 1e-9, "expected adsorbed Elation flat, got {flat}");
    assert_eq!(pct, 0.0);
    // BreakEffect must not be polluted by Elation family writes.
    assert_eq!(
        world.modifier_engine.get_stat_sums(
            "Owner",
            StatType::BreakEffect,
            false,
            None,
            false,
        ),
        (0.0, 0.0)
    );

    world.internal_trace.enable(64);
    let final_value = world.calculate_entity_stat("Owner", StatType::Elation, false, None);
    assert!((final_value - 1.234).abs() < 1e-9);
    let records = world.internal_trace.records();
    assert_eq!(records.len(), 1);
    match &records[0].event {
        InternalEventKind::EffectiveStat {
            site,
            owner,
            stat_type,
            exclude_transfers,
            category,
            base_value,
            vm_flat,
            vm_percent,
            final_value,
        } => {
            assert_eq!(site, "world.calculate_entity_stat");
            assert_eq!(owner, "Owner");
            assert_eq!(stat_type, "Elation");
            assert!(!exclude_transfers);
            assert_eq!(*category, None);
            assert_eq!(*base_value, 0.0);
            assert!((*vm_flat - 1.23410000003).abs() < 1e-12);
            assert_eq!(*vm_percent, 0.0);
            assert!((*final_value - 1.234).abs() < 1e-9);
        }
        other => panic!("expected effective_stat Elation, got {other:?}"),
    }
    // Raw legacy map remains untouched by stat aggregation.
    let modifier = world
        .modifier_engine
        .by_uid
        .values()
        .find(|m| m.name == "M_ElationShadow")
        .unwrap();
    assert_eq!(modifier.properties.get("ElationDamageAddedRatioBase").copied(), Some(0.5));
    assert_eq!(modifier.properties.get("ElationDamageAddedRatioConvert").copied(), Some(0.73410000003));
    assert!(!modifier.properties.contains_key("ElationDamageAddedRatio"));
}

#[test]
fn test_production_family_total_first_multi_modifier_counterexample_and_trace() {
    use crate::internal_trace::InternalEventKind;

    // 1) Counterexample: two modifiers each write BreakDamageAddedRatioConvert = 0.00006.
    // Total-first sums raw contributions to 0.00012 (> 0.00010000006 threshold) before
    // applying plain adsorption once, so production returns 0.00012.
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Owner", 100.0, 1000.0, false));
    let ability = serde_json::json!({
        "OnStart": [
            {"$type": "RPG.GameCore.AddModifier", "TargetType": {"Alias": "Caster"}, "ModifierName": "M_BreakTinyA"},
            {"$type": "RPG.GameCore.AddModifier", "TargetType": {"Alias": "Caster"}, "ModifierName": "M_BreakTinyB"}
        ],
        "Modifiers": {
            "M_BreakTinyA": {
                "Stacking": "Stack",
                "Count": {"FixedValue": {"Value": 1}},
                "_CallbackList": [
                    {
                        "Event": "OnStack",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.StackProperty",
                                "Property": "BreakDamageAddedRatioConvert",
                                "PropertyValue": {"FixedValue": {"Value": 0.00006}}
                            }
                        ]
                    }
                ]
            },
            "M_BreakTinyB": {
                "Stacking": "Stack",
                "Count": {"FixedValue": {"Value": 1}},
                "_CallbackList": [
                    {
                        "Event": "OnStack",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.StackProperty",
                                "Property": "BreakDamageAddedRatioConvert",
                                "PropertyValue": {"FixedValue": {"Value": 0.00006}}
                            }
                        ]
                    }
                ]
            }
        }
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_BreakTotalFirst", &ability.to_string())
        .unwrap();
    let ctx = ExecutionContext::new("Owner", "Ab_BreakTotalFirst");
    world.execute_ability("Ab_BreakTotalFirst", ctx, "OnStart").unwrap();

    // Trace disabled by default: production returns 0.00012 and emits no events.
    assert!(!world.internal_trace.is_enabled());
    assert!((world.calculate_entity_stat("Owner", StatType::BreakEffect, false, None) - 0.00012).abs() <= 1e-12);
    assert!((world.calculate_entity_stat_ref("Owner", StatType::BreakEffect, false, None) - 0.00012).abs() <= 1e-12);
    assert!(world.internal_trace.is_empty());
    assert_eq!(world.internal_trace.dropped(), 0);

    // Trace enabled: mut and ref read paths each emit one EffectiveStat with 0.00012.
    world.internal_trace.enable(64);
    let prod_mut = world.calculate_entity_stat("Owner", StatType::BreakEffect, false, None);
    assert!((prod_mut - 0.00012).abs() <= 1e-12);
    let prod_ref = world.calculate_entity_stat_ref("Owner", StatType::BreakEffect, false, None);
    assert!((prod_ref - 0.00012).abs() <= 1e-12);
    let records = world.internal_trace.records();
    assert_eq!(records.len(), 2);
    match &records[0].event {
        InternalEventKind::EffectiveStat {
            site,
            owner,
            stat_type,
            exclude_transfers,
            category,
            vm_flat,
            final_value,
            ..
        } => {
            assert_eq!(site, "world.calculate_entity_stat");
            assert_eq!(owner, "Owner");
            assert_eq!(stat_type, "BreakEffect");
            assert!(!exclude_transfers);
            assert_eq!(*category, None);
            assert!((*vm_flat - 0.00012).abs() <= 1e-12);
            assert!((*final_value - 0.00012).abs() <= 1e-12);
        }
        other => panic!("expected effective_stat, got {other:?}"),
    }
    match &records[1].event {
        InternalEventKind::EffectiveStat {
            site,
            vm_flat,
            final_value,
            ..
        } => {
            assert_eq!(site, "world.calculate_entity_stat_ref");
            assert!((*vm_flat - 0.00012).abs() <= 1e-12);
            assert!((*final_value - 0.00012).abs() <= 1e-12);
        }
        other => panic!("expected effective_stat from ref, got {other:?}"),
    }

    // Filtered read (exclude_transfers = true) excludes both Convert-bearing modifiers.
    world.internal_trace.clear();
    let prod_excl = world.calculate_entity_stat("Owner", StatType::BreakEffect, true, None);
    assert_eq!(prod_excl, 0.0);
    let records_excl = world.internal_trace.records();
    assert_eq!(records_excl.len(), 1);
    match &records_excl[0].event {
        InternalEventKind::EffectiveStat {
            exclude_transfers,
            category,
            vm_flat,
            final_value,
            ..
        } => {
            assert!(*exclude_transfers);
            assert_eq!(*category, None);
            assert_eq!(*vm_flat, 0.0);
            assert_eq!(*final_value, 0.0);
        }
        other => panic!("expected filtered effective_stat, got {other:?}"),
    }

    // 2) Multi-modifier Base + Convert sample: 0.2 + 0.35 + 0.15 = 0.7.
    let mut matched_world = BattleWorld::new();
    matched_world.add_entity(Entity::new(EntityId(2), "OwnerMatched", 100.0, 1000.0, false));
    let matched_ability = serde_json::json!({
        "OnStart": [
            {"$type": "RPG.GameCore.AddModifier", "TargetType": {"Alias": "Caster"}, "ModifierName": "M_BreakExactA"},
            {"$type": "RPG.GameCore.AddModifier", "TargetType": {"Alias": "Caster"}, "ModifierName": "M_BreakExactB"}
        ],
        "Modifiers": {
            "M_BreakExactA": {
                "Stacking": "Stack",
                "Count": {"FixedValue": {"Value": 1}},
                "_CallbackList": [
                    {
                        "Event": "OnStack",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.StackProperty",
                                "Property": "BreakDamageAddedRatioBase",
                                "PropertyValue": {"FixedValue": {"Value": 0.2}}
                            }
                        ]
                    }
                ]
            },
            "M_BreakExactB": {
                "Stacking": "Stack",
                "Count": {"FixedValue": {"Value": 1}},
                "_CallbackList": [
                    {
                        "Event": "OnStack",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.StackProperty",
                                "Property": "BreakDamageAddedRatioBase",
                                "PropertyValue": {"FixedValue": {"Value": 0.35}}
                            },
                            {
                                "$type": "RPG.GameCore.StackProperty",
                                "Property": "BreakDamageAddedRatioConvert",
                                "PropertyValue": {"FixedValue": {"Value": 0.15}}
                            }
                        ]
                    }
                ]
            }
        }
    });
    matched_world
        .bundle_mut()
        .load_ability_json("Ab_BreakMatched", &matched_ability.to_string())
        .unwrap();
    let mctx = ExecutionContext::new("OwnerMatched", "Ab_BreakMatched");
    matched_world
        .execute_ability("Ab_BreakMatched", mctx, "OnStart")
        .unwrap();

    matched_world.internal_trace.enable(64);
    let matched_val = matched_world.calculate_entity_stat(
        "OwnerMatched",
        StatType::BreakEffect,
        false,
        None,
    );
    assert!((matched_val - 0.7).abs() < 1e-9);
    let matched_records = matched_world.internal_trace.records();
    assert_eq!(matched_records.len(), 1);
    match &matched_records[0].event {
        InternalEventKind::EffectiveStat {
            site,
            owner,
            stat_type,
            vm_flat,
            final_value,
            ..
        } => {
            assert_eq!(site, "world.calculate_entity_stat");
            assert_eq!(owner, "OwnerMatched");
            assert_eq!(stat_type, "BreakEffect");
            assert!((*vm_flat - 0.7).abs() < 1e-9);
            assert!((*final_value - 0.7).abs() < 1e-9);
        }
        other => panic!("expected effective_stat, got {other:?}"),
    }
}

#[test]
fn test_unified_family_ledger_combines_panel_base_status_and_vm_before_single_adsorption() {
    use crate::internal_trace::InternalEventKind;
    use crate::status::{
        DurationTiming, ModifierOp, StackPolicy, StatModifier, StatusCategory, StatusInstance,
        StatusTagMask,
    };

    // 1) Cross-boundary panel base + VM (BreakEffect):
    // base 0.50004 + VM 0.73402 = 1.23406 (within 0.00010000006 of 1.234) -> 1.234.
    let mut world = BattleWorld::new();
    let mut e1 = Entity::new(EntityId(1), "CrossSnap", 100.0, 1000.0, false);
    e1.base_break_effect = 0.50004;
    world.add_entity(e1);

    // 2) Anti-double-adsorption counterexample (BreakEffect):
    // base 0.50006 + VM 0.73406 = 1.23412 (> 0.00010000006 from 1.234) -> stays 1.23412.
    // A split ledger that snapped VM first (0.73406 -> 0.734) and then snapped again
    // (0.50006 + 0.734 = 1.23406 -> 1.234) would wrongly collapse this to 1.234.
    let mut e2 = Entity::new(EntityId(2), "NoDoubleSnap", 100.0, 1000.0, false);
    e2.base_break_effect = 0.50006;
    world.add_entity(e2);

    // 3) Panel + StatusManager + VM three-way unified sum (BreakEffect):
    // base 0.50004 + StatusManager 0.00004 + VM 0.73404 = 1.23412 -> stays 1.23412.
    let mut e3 = Entity::new(EntityId(3), "ThreeWay", 100.0, 1000.0, false);
    e3.base_break_effect = 0.50004;
    world.add_entity(e3);

    // 4) Elation unified ledger parity:
    // Cross-boundary 0.50004 + 0.73402 -> 1.234; anti-double-snap 0.50006 + 0.73406 -> 1.23412.
    let mut e4 = Entity::new(EntityId(4), "ElationSnap", 100.0, 1000.0, false);
    e4.base_elation = 0.50004;
    world.add_entity(e4);
    let mut e5 = Entity::new(EntityId(5), "ElationNoDouble", 100.0, 1000.0, false);
    e5.base_elation = 0.50006;
    world.add_entity(e5);

    let apply = |world: &mut BattleWorld, owner: &str, mod_name: &str, prop: &str, val: f64| {
        let ab_name = format!("Ab_Unified_{owner}");
        let ab = serde_json::json!({
            "OnStart": [{
                "$type": "RPG.GameCore.AddModifier",
                "TargetType": {"Alias": "Caster"},
                "ModifierName": mod_name
            }],
            "Modifiers": {
                mod_name: {
                    "Stacking": "Stack",
                    "Count": {"FixedValue": {"Value": 1}},
                    "_CallbackList": [{
                        "Event": "OnStack",
                        "CallbackConfig": [{
                            "$type": "RPG.GameCore.StackProperty",
                            "Property": prop,
                            "PropertyValue": {"FixedValue": {"Value": val}}
                        }]
                    }]
                }
            }
        });
        world
            .bundle_mut()
            .load_ability_json(&ab_name, &ab.to_string())
            .unwrap();
        let ctx = ExecutionContext::new(owner, &ab_name);
        world.execute_ability(&ab_name, ctx, "OnStart").unwrap();
    };
    apply(&mut world, "CrossSnap", "M_BreakBase", "BreakDamageAddedRatioBase", 0.73402);
    apply(&mut world, "NoDoubleSnap", "M_BreakConv", "BreakDamageAddedRatioConvert", 0.73406);
    apply(&mut world, "ThreeWay", "M_BreakThreeWay", "BreakDamageAddedRatioBase", 0.73404);
    apply(&mut world, "ElationSnap", "M_ElationBase", "ElationDamageAddedRatioBase", 0.73402);
    apply(&mut world, "ElationNoDouble", "M_ElationConv", "ElationDamageAddedRatioConvert", 0.73406);

    world
        .status_mgr
        .add_status(StatusInstance {
            uid: 0,
            id: "ThreeWayBreakBuff".to_string(),
            name: "ThreeWayBreakBuff".to_string(),
            source_name: "ThreeWay".to_string(),
            target_name: "ThreeWay".to_string(),
            duration: None,
            timing: DurationTiming::TargetTurnEnd,
            modifiers: vec![StatModifier {
                stat: StatType::BreakEffect,
                op: ModifierOp::Add,
                value: 0.00004,
            }],
            stacks: 1,
            max_stacks: 1,
            stack_policy: StackPolicy::Replace,
            skip_current_clock: false,
            category: StatusCategory::Buff,
            tags: StatusTagMask::NONE,
            parent_key: None,
            parent_target_name: None,
        })
        .unwrap();

    // Verify CrossSnap (0.50004 + 0.73402 = 1.23406 -> 1.234) on mut, ref, and trace.
    world.internal_trace.enable(64);
    let cross_mut = world.calculate_entity_stat("CrossSnap", StatType::BreakEffect, false, None);
    let cross_ref = world.calculate_entity_stat_ref("CrossSnap", StatType::BreakEffect, false, None);
    assert!((cross_mut - 1.234).abs() <= 1e-12, "got {cross_mut}");
    assert!((cross_ref - 1.234).abs() <= 1e-12, "got {cross_ref}");
    let recs = world.internal_trace.records();
    assert_eq!(recs.len(), 2);
    match &recs[0].event {
        InternalEventKind::EffectiveStat {
            base_value,
            vm_flat,
            final_value,
            ..
        } => {
            assert!((*base_value - 0.50004).abs() <= 1e-12);
            assert!((*vm_flat - 0.73402).abs() <= 1e-12);
            assert!((*final_value - 1.234).abs() <= 1e-12);
        }
        other => panic!("expected effective_stat, got {other:?}"),
    }

    // exclude_transfers=true reads BreakDamageAddedRatioBase (unadsorbed raw 1.23406).
    let cross_base = world.calculate_entity_stat("CrossSnap", StatType::BreakEffect, true, None);
    assert!((cross_base - 1.23406).abs() <= 1e-12, "got {cross_base}");

    // Verify NoDoubleSnap (0.50006 + 0.73406 = 1.23412 -> stays 1.23412).
    let nodouble_mut = world.calculate_entity_stat("NoDoubleSnap", StatType::BreakEffect, false, None);
    let nodouble_ref = world.calculate_entity_stat_ref("NoDoubleSnap", StatType::BreakEffect, false, None);
    assert!((nodouble_mut - 1.23412).abs() <= 1e-12, "got {nodouble_mut}");
    assert!((nodouble_ref - 1.23412).abs() <= 1e-12, "got {nodouble_ref}");
    // exclude_transfers=true drops the Convert modifier and returns unadsorbed panel base 0.50006.
    let nodouble_excl = world.calculate_entity_stat("NoDoubleSnap", StatType::BreakEffect, true, None);
    assert!((nodouble_excl - 0.50006).abs() <= 1e-12, "got {nodouble_excl}");

    // Verify ThreeWay (0.50004 + 0.00004 + 0.73404 = 1.23412 -> stays 1.23412).
    let three_mut = world.calculate_entity_stat("ThreeWay", StatType::BreakEffect, false, None);
    let three_ref = world.calculate_entity_stat_ref("ThreeWay", StatType::BreakEffect, false, None);
    assert!((three_mut - 1.23412).abs() <= 1e-12, "got {three_mut}");
    assert!((three_ref - 1.23412).abs() <= 1e-12, "got {three_ref}");

    // Verify Elation parity: cross-boundary snap and anti-double-snap.
    let el_snap = world.calculate_entity_stat("ElationSnap", StatType::Elation, false, None);
    assert!((el_snap - 1.234).abs() <= 1e-12, "got {el_snap}");
    let el_base = world.calculate_entity_stat("ElationSnap", StatType::Elation, true, None);
    assert!((el_base - 1.23406).abs() <= 1e-12, "got {el_base}");
    let el_nodouble = world.calculate_entity_stat("ElationNoDouble", StatType::Elation, false, None);
    assert!((el_nodouble - 1.23412).abs() <= 1e-12, "got {el_nodouble}");
    let el_nodouble_excl = world.calculate_entity_stat("ElationNoDouble", StatType::Elation, true, None);
    assert!((el_nodouble_excl - 0.50006).abs() <= 1e-12, "got {el_nodouble_excl}");
}

#[test]
fn test_weakness_break_bh_delta_memo_master_bidirectional_exclusion() {
    let run_memo_break =
        |memo_base: f64, master_base: f64, memo_on_bh_add: f64, master_on_bh_add: f64| -> f64 {
            let mut world = BattleWorld::new();
            let mut master = Entity::new(EntityId(1), "Master", 100.0, 1000.0, false);
            master.level = 80;
            master.base_break_effect = master_base;
            let mut memo = Entity::new(EntityId(2), "Memo", 100.0, 1000.0, false);
            memo.level = 80;
            memo.is_memosprite = true;
            memo.master_name = Some("Master".to_string());
            memo.base_break_effect = memo_base;
            let mut mob = Entity::new(EntityId(3), "Mob", 100.0, 100000.0, true);
            mob.level = 80;
            mob.max_toughness = 60.0;
            mob.current_toughness = 10.0;
            mob.weaknesses = vec!["Fire".to_string()];
            world.add_entity(master);
            world.add_entity(memo);
            world.add_entity(mob);
            world.sync_views_fast();

            let hook_ab = serde_json::json!({
                "Modifiers": {
                    "M_MemoBuff": {
                        "Stacking": "Stack",
                        "Count": {"FixedValue": {"Value": 1}},
                        "_CallbackList": [{
                            "Event": "OnStack",
                            "CallbackConfig": [{
                                "$type": "RPG.GameCore.StackProperty",
                                "Property": "BreakDamageAddedRatioBase",
                                "PropertyValue": {"FixedValue": {"Value": memo_on_bh_add}}
                            }]
                        }]
                    },
                    "M_MasterBuff": {
                        "Stacking": "Stack",
                        "Count": {"FixedValue": {"Value": 1}},
                        "_CallbackList": [{
                            "Event": "OnStack",
                            "CallbackConfig": [{
                                "$type": "RPG.GameCore.StackProperty",
                                "Property": "BreakDamageAddedRatioBase",
                                "PropertyValue": {"FixedValue": {"Value": master_on_bh_add}}
                            }]
                        }]
                    },
                    "M_MemoHook": {
                        "_CallbackList": [{
                            "Event": "OnBeforeHit",
                            "CallbackConfig": [{
                                "$type": "RPG.GameCore.AddModifier",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                                "ModifierName": "M_MemoBuff"
                            }]
                        }]
                    },
                    "M_MasterHook": {
                        "_CallbackList": [{
                            "Event": "OnListenBeforeHit",
                            "CallbackConfig": [{
                                "$type": "RPG.GameCore.AddModifier",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                                "ModifierName": "M_MasterBuff"
                            }]
                        }]
                    }
                }
            });
            let atk_ab = serde_json::json!({
                "OnStart": [{
                    "$type": "RPG.GameCore.DamageByAttackProperty",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                    "AttackProperty": {
                        "AttackType": "Normal",
                        "DamageType": {"DamageType": "Fire"},
                        "DamagePercentage": {"IsDynamic": false, "FixedValue": {"Value": 0.0}},
                        "StanceValue": {"IsDynamic": false, "FixedValue": {"Value": 30.0}}
                    }
                }]
            });
            world
                .bundle_mut()
                .load_ability_json("Ab_MemoHook", &hook_ab.to_string())
                .unwrap();
            world
                .bundle_mut()
                .load_ability_json("Ab_MemoAtk", &atk_ab.to_string())
                .unwrap();
            if memo_on_bh_add > 0.0 {
                let b = std::sync::Arc::clone(&world.bundle);
                world
                    .modifier_engine
                    .add_modifier(
                        &b,
                        crate::vm::modifier_engine::AddModifierParams {
                            owner_id: "Memo",
                            caster_id: "Memo",
                            mod_name: "M_MemoHook",
                            ability_name: "Ab_MemoHook",
                            ..Default::default()
                        },
                        |_| 0.0,
                    )
                    .unwrap();
            }
            if master_on_bh_add > 0.0 {
                let b = std::sync::Arc::clone(&world.bundle);
                world
                    .modifier_engine
                    .add_modifier(
                        &b,
                        crate::vm::modifier_engine::AddModifierParams {
                            owner_id: "Master",
                            caster_id: "Master",
                            mod_name: "M_MasterHook",
                            ability_name: "Ab_MemoHook",
                            ..Default::default()
                        },
                        |_| 0.0,
                    )
                    .unwrap();
            }

            let mut ctx = ExecutionContext::new("Memo", "Ab_MemoAtk");
            ctx.ability_target_ids = vec!["Mob".to_string()];
            world.execute_ability("Ab_MemoAtk", ctx, "OnStart").unwrap();
            let mob_after = world.get_entity("Mob").unwrap();
            assert!(mob_after.is_broken);
            100000.0 - mob_after.current_hp
        };

    // Case A1: Memo (0.50) gains +0.30 in OnBeforeHit -> 0.80; Master (1.00) unchanged.
    // Must use Master's 1.00, NOT wrongly subtract Memo's 0.30 from Master (1.00 - 0.30 = 0.70).
    let baseline_100 = run_memo_break(0.50, 1.00, 0.0, 0.0);
    let baseline_070 = run_memo_break(0.50, 0.70, 0.0, 0.0);
    assert!(baseline_100 > baseline_070 + 1.0);
    let case_a1 = run_memo_break(0.50, 1.00, 0.30, 0.0);
    assert!(
        (case_a1 - baseline_100).abs() <= 1e-6,
        "expected master 1.00 break dmg {baseline_100}, got {case_a1}"
    );

    // Case A2: Memo (0.90) unchanged; Master (0.80) gains +0.40 in OnListenBeforeHit -> 1.20.
    // Per native OuterOrchestrator (0xD36E737/0xD36E73E), PushModifierDelayedAdd (+0x280)
    // only applies to attacker (Memo) and defender (Mob), NOT to Master. Master's +0.40
    // activates immediately and yields max(0.90, 1.20) = 1.20.
    let baseline_090 = run_memo_break(0.90, 0.80, 0.0, 0.0);
    let baseline_120 = run_memo_break(0.90, 1.20, 0.0, 0.0);
    assert!(baseline_120 > baseline_090 + 1.0);
    let case_a2 = run_memo_break(0.90, 0.80, 0.0, 0.40);
    assert!(
        (case_a2 - baseline_120).abs() <= 1e-6,
        "expected max(0.90, 1.20)=1.20 break dmg {baseline_120}, got {case_a2}"
    );

    // Case A3: Prepare-phase OnBeforeHitAll (+0.30 on attacker) occurs BEFORE native
    // 0xD36E737 PushModifierDelayedAdd, so it MUST NOT be excluded by bh_delta.
    let run_prepare_case = |add_in_prepare: bool| -> f64 {
        let mut world = BattleWorld::new();
        let mut hero = Entity::new(EntityId(1), "Hero", 100.0, 1000.0, false);
        hero.level = 80;
        hero.base_break_effect = 0.50;
        let mut mob = Entity::new(EntityId(2), "Mob", 100.0, 100000.0, true);
        mob.level = 80;
        mob.max_toughness = 60.0;
        mob.current_toughness = 10.0;
        mob.weaknesses = vec!["Fire".to_string()];
        world.add_entity(hero);
        world.add_entity(mob);
        world.sync_views_fast();

        let ab = serde_json::json!({
            "OnStart": [{
                "$type": "RPG.GameCore.DamageByAttackProperty",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                "AttackProperty": {
                    "AttackType": "Normal",
                    "DamageType": {"DamageType": "Fire"},
                    "DamagePercentage": {"IsDynamic": false, "FixedValue": {"Value": 0.0}},
                    "StanceValue": {"IsDynamic": false, "FixedValue": {"Value": 30.0}}
                }
            }],
            "Modifiers": {
                "M_PrepBuff": {
                    "Stacking": "Stack",
                    "Count": {"FixedValue": {"Value": 1}},
                    "_CallbackList": [{
                        "Event": "OnStack",
                        "CallbackConfig": [{
                            "$type": "RPG.GameCore.StackProperty",
                            "Property": "BreakDamageAddedRatioBase",
                            "PropertyValue": {"FixedValue": {"Value": 0.30}}
                        }]
                    }]
                },
                "M_PrepHook": {
                    "_CallbackList": [{
                        "Event": "OnBeforeHitAll",
                        "CallbackConfig": [{
                            "$type": "RPG.GameCore.AddModifier",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                            "ModifierName": "M_PrepBuff"
                        }]
                    }]
                }
            }
        });
        world
            .bundle_mut()
            .load_ability_json("Ab_PrepBh", &ab.to_string())
            .unwrap();
        if add_in_prepare {
            let b = std::sync::Arc::clone(&world.bundle);
            world
                .modifier_engine
                .add_modifier(
                    &b,
                    crate::vm::modifier_engine::AddModifierParams {
                        owner_id: "Hero",
                        caster_id: "Hero",
                        mod_name: "M_PrepHook",
                        ability_name: "Ab_PrepBh",
                        ..Default::default()
                    },
                    |_| 0.0,
                )
                .unwrap();
        }
        let mut ctx = ExecutionContext::new("Hero", "Ab_PrepBh");
        ctx.ability_target_ids = vec!["Mob".to_string()];
        world.execute_ability("Ab_PrepBh", ctx, "OnStart").unwrap();
        100000.0 - world.get_entity("Mob").unwrap().current_hp
    };
    let dmg_no_prep = run_prepare_case(false);
    let dmg_with_prep = run_prepare_case(true);
    assert!(
        (dmg_with_prep / dmg_no_prep - (1.80 / 1.50)).abs() <= 1e-6,
        "Prepare-phase OnBeforeHitAll BE (+0.30) must NOT be excluded: no_prep={dmg_no_prep}, with_prep={dmg_with_prep}"
    );
}

#[test]
fn test_weakness_break_bh_delta_covers_existing_modifier_stack_refresh_and_preserves_bbb() {
    use crate::internal_trace::InternalEventKind;

    let run_stack_case = |stack_in_bh: bool, bbb_add: f64| -> (f64, Vec<crate::internal_trace::InternalTraceRecord>) {
        let mut world = BattleWorld::new();
        let mut hero = Entity::new(EntityId(1), "Hero", 100.0, 1000.0, false);
        hero.level = 80;
        let mut mob = Entity::new(EntityId(2), "Mob", 100.0, 100000.0, true);
        mob.level = 80;
        mob.max_toughness = 60.0;
        mob.current_toughness = 10.0;
        mob.weaknesses = vec!["Fire".to_string()];
        world.add_entity(hero);
        world.add_entity(mob);
        world.sync_views_fast();

        let ab = serde_json::json!({
            "OnStart": [{
                "$type": "RPG.GameCore.AddModifier",
                "TargetType": {"Alias": "Caster"},
                "ModifierName": "M_PreBreak"
            }],
            "Modifiers": {
                "M_PreBreak": {
                    "Stacking": "Stack",
                    "Count": {"FixedValue": {"Value": 1}},
                    "MaxCount": {"FixedValue": {"Value": 5}},
                    "_CallbackList": [{
                        "Event": "OnStack",
                        "CallbackConfig": [{
                            "$type": "RPG.GameCore.StackProperty",
                            "Property": "BreakDamageAddedRatioBase",
                            "PropertyValue": {"FixedValue": {"Value": 0.20}}
                        }]
                    }]
                },
                "M_BhStacker": {
                    "_CallbackList": [{
                        "Event": "OnBeforeHit",
                        "CallbackConfig": [{
                            "$type": "RPG.GameCore.AddModifier",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                            "ModifierName": "M_PreBreak"
                        }]
                    }]
                },
                "M_BbbBonus": {
                    "Stacking": "Stack",
                    "Count": {"FixedValue": {"Value": 1}},
                    "_CallbackList": [{
                        "Event": "OnStack",
                        "CallbackConfig": [{
                            "$type": "RPG.GameCore.StackProperty",
                            "Property": "BreakDamageAddedRatioBase",
                            "PropertyValue": {"FixedValue": {"Value": bbb_add}}
                        }]
                    }]
                },
                "M_MobBbbHook": {
                    "_CallbackList": [{
                        "Event": "OnBeforeBeingBreak",
                        "CallbackConfig": [{
                            "$type": "RPG.GameCore.AddModifier",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                            "ModifierName": "M_BbbBonus"
                        }]
                    }]
                }
            }
        });
        let atk_ab = serde_json::json!({
            "OnStart": [{
                "$type": "RPG.GameCore.DamageByAttackProperty",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                "AttackProperty": {
                    "AttackType": "Normal",
                    "DamageType": {"DamageType": "Fire"},
                    "DamagePercentage": {"IsDynamic": false, "FixedValue": {"Value": 0.0}},
                    "StanceValue": {"IsDynamic": false, "FixedValue": {"Value": 30.0}}
                }
            }]
        });
        world
            .bundle_mut()
            .load_ability_json("Ab_StackBh", &ab.to_string())
            .unwrap();
        world
            .bundle_mut()
            .load_ability_json("Ab_StackAtk", &atk_ab.to_string())
            .unwrap();

        // Pre-apply 1 stack of M_PreBreak (spawn_order < bh_lo, BreakEffect = 0.20).
        world
            .execute_ability("Ab_StackBh", ExecutionContext::new("Hero", "Ab_StackBh"), "OnStart")
            .unwrap();
        let b = std::sync::Arc::clone(&world.bundle);
        if stack_in_bh {
            world
                .modifier_engine
                .add_modifier(
                    &b,
                    crate::vm::modifier_engine::AddModifierParams {
                        owner_id: "Hero",
                        caster_id: "Hero",
                        mod_name: "M_BhStacker",
                        ability_name: "Ab_StackBh",
                        ..Default::default()
                    },
                    |_| 0.0,
                )
                .unwrap();
        }
        if bbb_add > 0.0 {
            world
                .modifier_engine
                .add_modifier(
                    &b,
                    crate::vm::modifier_engine::AddModifierParams {
                        owner_id: "Mob",
                        caster_id: "Mob",
                        mod_name: "M_MobBbbHook",
                        ability_name: "Ab_StackBh",
                        ..Default::default()
                    },
                    |_| 0.0,
                )
                .unwrap();
        }

        world.internal_trace.enable(64);
        let mut ctx = ExecutionContext::new("Hero", "Ab_StackAtk");
        ctx.ability_target_ids = vec!["Mob".to_string()];
        world.execute_ability("Ab_StackAtk", ctx, "OnStart").unwrap();
        let mob_after = world.get_entity("Mob").unwrap();
        assert!(mob_after.is_broken);
        (100000.0 - mob_after.current_hp, world.internal_trace.records())
    };

    let (dmg_base, _) = run_stack_case(false, 0.0);
    let (dmg_stack_in_bh, stack_recs) = run_stack_case(true, 0.0);
    assert!(
        (dmg_stack_in_bh - dmg_base).abs() <= 1e-6,
        "in-place Stack in OnBeforeHit must be excluded: expected {dmg_base}, got {dmg_stack_in_bh}"
    );
    // Trace must record EffectiveStat with final_value = 0.20 (no spurious bh_lo/bh_hi reads,
    // and no residual combat.weakness_break.break_effect Adsorption event).
    let eff_stats: Vec<f64> = stack_recs
        .iter()
        .filter_map(|r| match &r.event {
            InternalEventKind::EffectiveStat {
                owner,
                stat_type,
                final_value,
                ..
            } if owner == "Hero" && stat_type == "BreakEffect" => Some(*final_value),
            _ => None,
        })
        .collect();
    assert!(!eff_stats.is_empty());
    assert!(
        eff_stats.iter().any(|&v| (v - 0.20).abs() <= 1e-12),
        "expected EffectiveStat final_value=0.20, got {eff_stats:?}"
    );
    assert!(
        !stack_recs.iter().any(|r| matches!(
            &r.event,
            InternalEventKind::Adsorption { site, .. } if site == "combat.weakness_break.break_effect"
        )),
        "residual read-time combat.weakness_break.break_effect snap should be removed"
    );

    // OnBeforeBeingBreak (+0.25) must NOT be swallowed by bh_delta exclusion.
    let (dmg_base_bbb, _) = run_stack_case(false, 0.25);
    let (dmg_stack_bbb, _) = run_stack_case(true, 0.25);
    assert!(dmg_base_bbb > dmg_base + 1.0);
    assert!(
        (dmg_stack_bbb - dmg_base_bbb).abs() <= 1e-6,
        "OnBeforeBeingBreak bonus must be preserved alongside Stack bh_delta: expected {dmg_base_bbb}, got {dmg_stack_bbb}"
    );
}

#[test]
fn test_weakness_break_bh_delta_raw_adsorption_boundary_nested_hits_and_trace() {
    use crate::vm::ops::combat::BreakEffectBeforeHitDelta;

    // 1) Raw-space bh_delta + single plain adsorption on 0.00006/0.00012 boundary
    // (with trace disabled -> 0 events).
    let mut world = BattleWorld::new();
    let mut o1 = Entity::new(EntityId(1), "Owner1", 100.0, 1000.0, false);
    o1.level = 80;
    let mut o2 = Entity::new(EntityId(2), "Owner2", 100.0, 1000.0, false);
    o2.level = 80;
    let mut m1 = Entity::new(EntityId(3), "Mob1", 100.0, 100000.0, true);
    m1.level = 80;
    m1.max_toughness = 60.0;
    m1.current_toughness = 10.0;
    let mut m2 = Entity::new(EntityId(4), "Mob2", 100.0, 100000.0, true);
    m2.level = 80;
    m2.max_toughness = 60.0;
    m2.current_toughness = 10.0;
    world.add_entity(o1);
    world.add_entity(o2);
    world.add_entity(m1);
    world.add_entity(m2);
    world.sync_views_fast();

    let tiny_ab = serde_json::json!({
        "Modifiers": {"M_Tiny1": {}, "M_Tiny2": {}, "M_Tiny3": {}}
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_TinySpan", &tiny_ab.to_string())
        .unwrap();
    let b = std::sync::Arc::clone(&world.bundle);
    let add_tiny = |world: &mut BattleWorld, owner: &str, name: &str| {
        let uid = world
            .modifier_engine
            .add_modifier(
                &b,
                crate::vm::modifier_engine::AddModifierParams {
                    owner_id: owner,
                    caster_id: owner,
                    mod_name: name,
                    ability_name: "Ab_TinySpan",
                    ..Default::default()
                },
                |_| 0.0,
            )
            .unwrap()
            .uid;
        world
            .modifier_engine
            .stack_property(uid, "BreakDamageAddedRatioConvert", 0.00006, false, true);
    };
    // Owner1: 0.00006 pre + 0.00006 in-span -> adjusted raw 0.00006 -> adsorb -> 0.0.
    add_tiny(&mut world, "Owner1", "M_Tiny1");
    add_tiny(&mut world, "Owner1", "M_Tiny2");
    // Owner2: 0.00012 pre + 0.00006 in-span -> adjusted raw 0.00012 -> adsorb -> 0.00012.
    add_tiny(&mut world, "Owner2", "M_Tiny1");
    add_tiny(&mut world, "Owner2", "M_Tiny2");
    add_tiny(&mut world, "Owner2", "M_Tiny3");

    assert!(!world.internal_trace.is_enabled());
    assert_eq!(
        world.calculate_break_effect_excluding_bh_delta("Owner1", 0.00006),
        0.0
    );
    assert!(
        (world.calculate_break_effect_excluding_bh_delta("Owner2", 0.00006) - 0.00012).abs()
            <= 1e-12
    );
    let d1 = world
        .apply_toughness_reduction(
            "Owner1",
            "Mob1",
            "Fire",
            30.0,
            "TestTiny",
            Some(BreakEffectBeforeHitDelta {
                attacker_raw_delta: 0.00006,
            }),
        )
        .unwrap();
    let d2 = world
        .apply_toughness_reduction(
            "Owner2",
            "Mob2",
            "Fire",
            30.0,
            "TestTiny",
            Some(BreakEffectBeforeHitDelta {
                attacker_raw_delta: 0.00006,
            }),
        )
        .unwrap();
    assert!(d2 > d1, "0.00012 adjusted BreakEffect must survive into break dmg: d1={d1}, d2={d2}");
    assert!(world.internal_trace.is_empty());
    assert_eq!(world.internal_trace.dropped(), 0);

    // 2) Nested hit isolation: outer OnBeforeHit adds +0.30 and triggers a nested hit
    // that breaks MobInner (which should see 0.50 + 0.30 = 0.80), while outer hit breaks
    // MobOuter (which must exclude outer's +0.30 delta and see 0.50).
    let mut nworld = BattleWorld::new();
    let mut hero = Entity::new(EntityId(10), "Hero", 100.0, 1000.0, false);
    hero.level = 80;
    hero.base_break_effect = 0.50;
    let mut mob_inner = Entity::new(EntityId(11), "MobInner", 100.0, 100000.0, true);
    mob_inner.level = 80;
    mob_inner.max_toughness = 60.0;
    mob_inner.current_toughness = 10.0;
    mob_inner.weaknesses = vec!["Fire".to_string()];
    let mut mob_outer = Entity::new(EntityId(12), "MobOuter", 100.0, 100000.0, true);
    mob_outer.level = 80;
    mob_outer.max_toughness = 60.0;
    mob_outer.current_toughness = 10.0;
    mob_outer.weaknesses = vec!["Fire".to_string()];
    nworld.add_entity(hero);
    nworld.add_entity(mob_inner);
    nworld.add_entity(mob_outer);
    nworld.sync_views_fast();

    let nested_ab = serde_json::json!({
        "OnStart": [{
            "$type": "RPG.GameCore.DamageByAttackProperty",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
            "AttackProperty": {
                "AttackType": "Normal",
                "DamageType": {"DamageType": "Fire"},
                "DamagePercentage": {"IsDynamic": false, "FixedValue": {"Value": 0.0}},
                "StanceValue": {"IsDynamic": false, "FixedValue": {"Value": 30.0}}
            }
        }],
        "Modifiers": {
            "M_OuterPlus": {
                "Stacking": "Stack",
                "Count": {"FixedValue": {"Value": 1}},
                "_CallbackList": [{
                    "Event": "OnStack",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.StackProperty",
                        "Property": "BreakDamageAddedRatioBase",
                        "PropertyValue": {"FixedValue": {"Value": 0.30}}
                    }]
                }]
            },
            "M_OuterBhNested": {
                "_CallbackList": [{
                    "Event": "OnBeforeHit",
                    "CallbackConfig": [
                        {
                            "$type": "RPG.GameCore.RemoveModifier",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                            "ModifierName": "M_OuterBhNested"
                        },
                        {
                            "$type": "RPG.GameCore.AddModifier",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                            "ModifierName": "M_OuterPlus"
                        },
                        {
                            "$type": "RPG.GameCore.DamageByAttackProperty",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllEnemy"},
                            "AttackProperty": {
                                "AttackType": "Insert",
                                "DamageType": {"DamageType": "Fire"},
                                "DamagePercentage": {"IsDynamic": false, "FixedValue": {"Value": 0.0}},
                                "StanceValue": {"IsDynamic": false, "FixedValue": {"Value": 30.0}}
                            }
                        }
                    ]
                }]
            }
        }
    });
    nworld
        .bundle_mut()
        .load_ability_json("Ab_NestedBh", &nested_ab.to_string())
        .unwrap();
    let nb = std::sync::Arc::clone(&nworld.bundle);
    nworld
        .modifier_engine
        .add_modifier(
            &nb,
            crate::vm::modifier_engine::AddModifierParams {
                owner_id: "Hero",
                caster_id: "Hero",
                mod_name: "M_OuterBhNested",
                ability_name: "Ab_NestedBh",
                ..Default::default()
            },
            |_| 0.0,
        )
        .unwrap();
    // Keep MobOuter unbroken during the nested AllEnemy hit by giving it 35 toughness
    // (30 from nested hit leaves 5, then outer hit's 30 breaks MobOuter!).
    nworld.get_entity_mut("MobOuter").unwrap().current_toughness = 35.0;
    let mut nctx = ExecutionContext::new("Hero", "Ab_NestedBh");
    nctx.ability_target_ids = vec!["MobOuter".to_string()];
    nworld.execute_ability("Ab_NestedBh", nctx, "OnStart").unwrap();

    let inner_dmg = 100000.0 - nworld.get_entity("MobInner").unwrap().current_hp;
    let outer_dmg = 100000.0 - nworld.get_entity("MobOuter").unwrap().current_hp;
    assert!(nworld.get_entity("MobInner").unwrap().is_broken);
    assert!(nworld.get_entity("MobOuter").unwrap().is_broken);
    // MobInner broke inside nested hit with Hero BE = 0.80; MobOuter broke on outer hit
    // with Hero BE = 0.50 (outer +0.30 excluded). Exact ratio = (1 + 0.80) / (1 + 0.50) = 1.2.
    assert!(
        ((inner_dmg / outer_dmg) - 1.2).abs() <= 1e-6,
        "expected nested/outer break dmg ratio 1.2 (0.80 vs 0.50), got inner={inner_dmg}, outer={outer_dmg}"
    );
}

#[test]
fn test_weakness_break_bh_delta_refresh_remove_aoe_and_edge_deltas() {
    use crate::internal_trace::InternalEventKind;

    // 1) Existing modifier Refresh (+0.20 via OnStack, keeping old spawn_order < bh_lo)
    //    and RemoveModifier (-0.30 negative raw_delta) during OnBeforeHit.
    let run_mut_case = |mode: &str| -> f64 {
        let mut world = BattleWorld::new();
        let mut hero = Entity::new(EntityId(1), "Hero", 100.0, 1000.0, false);
        hero.level = 80;
        hero.base_break_effect = 0.50;
        let mut mob = Entity::new(EntityId(2), "Mob", 100.0, 100000.0, true);
        mob.level = 80;
        mob.max_toughness = 60.0;
        mob.current_toughness = 10.0;
        mob.weaknesses = vec!["Fire".to_string()];
        world.add_entity(hero);
        world.add_entity(mob);
        world.sync_views_fast();

        let ab = serde_json::json!({
            "Modifiers": {
                "M_Refreshable": {
                    "Stacking": "Refresh",
                    "Count": {"FixedValue": {"Value": 1}},
                    "_CallbackList": [{
                        "Event": "OnStack",
                        "CallbackConfig": [{
                            "$type": "RPG.GameCore.StackProperty",
                            "Property": "BreakDamageAddedRatioBase",
                            "PropertyValue": {"FixedValue": {"Value": 0.20}}
                        }]
                    }]
                },
                "M_Removable": {
                    "Stacking": "Unique",
                    "Count": {"FixedValue": {"Value": 1}},
                    "_CallbackList": [{
                        "Event": "OnStack",
                        "CallbackConfig": [{
                            "$type": "RPG.GameCore.StackProperty",
                            "Property": "BreakDamageAddedRatioBase",
                            "PropertyValue": {"FixedValue": {"Value": 0.30}}
                        }]
                    }]
                },
                "M_BhRefresh": {
                    "_CallbackList": [{
                        "Event": "OnBeforeHit",
                        "CallbackConfig": [{
                            "$type": "RPG.GameCore.AddModifier",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                            "ModifierName": "M_Refreshable"
                        }]
                    }]
                },
                "M_BhRemove": {
                    "_CallbackList": [{
                        "Event": "OnBeforeHit",
                        "CallbackConfig": [{
                            "$type": "RPG.GameCore.RemoveModifier",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                            "ModifierName": "M_Removable"
                        }]
                    }]
                }
            }
        });
        let atk_ab = serde_json::json!({
            "OnStart": [{
                "$type": "RPG.GameCore.DamageByAttackProperty",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                "AttackProperty": {
                    "AttackType": "Normal",
                    "DamageType": {"DamageType": "Fire"},
                    "DamagePercentage": {"IsDynamic": false, "FixedValue": {"Value": 0.0}},
                    "StanceValue": {"IsDynamic": false, "FixedValue": {"Value": 30.0}}
                }
            }]
        });
        world
            .bundle_mut()
            .load_ability_json("Ab_MutBh", &ab.to_string())
            .unwrap();
        world
            .bundle_mut()
            .load_ability_json("Ab_MutAtk", &atk_ab.to_string())
            .unwrap();

        let b = std::sync::Arc::clone(&world.bundle);
        let add_mod = |world: &mut BattleWorld, mod_name: &str| {
            let uid = world
                .modifier_engine
                .add_modifier(
                    &b,
                    crate::vm::modifier_engine::AddModifierParams {
                        owner_id: "Hero",
                        caster_id: "Hero",
                        mod_name,
                        ability_name: "Ab_MutBh",
                        ..Default::default()
                    },
                    |_| 0.0,
                )
                .unwrap()
                .uid;
            uid
        };

        match mode {
            "refresh_base" => {
                let uid = add_mod(&mut world, "M_Refreshable");
                world
                    .modifier_engine
                    .stack_property(uid, "BreakDamageAddedRatioBase", 0.20, false, false);
            }
            "refresh_in_bh" => {
                let uid = add_mod(&mut world, "M_Refreshable");
                world
                    .modifier_engine
                    .stack_property(uid, "BreakDamageAddedRatioBase", 0.20, false, false);
                add_mod(&mut world, "M_BhRefresh");
            }
            "remove_base" => {
                let uid = add_mod(&mut world, "M_Removable");
                world
                    .modifier_engine
                    .stack_property(uid, "BreakDamageAddedRatioBase", 0.30, false, false);
            }
            "remove_in_bh" => {
                let uid = add_mod(&mut world, "M_Removable");
                world
                    .modifier_engine
                    .stack_property(uid, "BreakDamageAddedRatioBase", 0.30, false, false);
                add_mod(&mut world, "M_BhRemove");
            }
            _ => unreachable!(),
        }

        let mut ctx = ExecutionContext::new("Hero", "Ab_MutAtk");
        ctx.ability_target_ids = vec!["Mob".to_string()];
        world.execute_ability("Ab_MutAtk", ctx, "OnStart").unwrap();
        let mob_after = world.get_entity("Mob").unwrap();
        assert!(mob_after.is_broken);
        100000.0 - mob_after.current_hp
    };

    let dmg_refresh_base = run_mut_case("refresh_base");
    let dmg_refresh_bh = run_mut_case("refresh_in_bh");
    assert!(
        (dmg_refresh_bh - dmg_refresh_base).abs() <= 1e-6,
        "in-place Refresh in OnBeforeHit must be excluded: expected {dmg_refresh_base}, got {dmg_refresh_bh}"
    );

    let dmg_remove_base = run_mut_case("remove_base");
    let dmg_remove_bh = run_mut_case("remove_in_bh");
    assert!(
        (dmg_remove_bh - dmg_remove_base).abs() <= 1e-6,
        "RemoveModifier (negative raw_delta) in OnBeforeHit must preserve pre-hit BE: expected {dmg_remove_base}, got {dmg_remove_bh}"
    );

    // 2) Multi-target AoE hit: each target gets its own per-target pre-hit bh_delta.
    let mut aoe_world = BattleWorld::new();
    let mut hero = Entity::new(EntityId(10), "Hero", 100.0, 1000.0, false);
    hero.level = 80;
    hero.base_break_effect = 0.50;
    let mut mob_a = Entity::new(EntityId(11), "MobA", 100.0, 100000.0, true);
    mob_a.level = 80;
    mob_a.max_toughness = 60.0;
    mob_a.current_toughness = 10.0;
    mob_a.weaknesses = vec!["Fire".to_string()];
    let mut mob_b = Entity::new(EntityId(12), "MobB", 100.0, 100000.0, true);
    mob_b.level = 80;
    mob_b.max_toughness = 60.0;
    mob_b.current_toughness = 10.0;
    mob_b.weaknesses = vec!["Fire".to_string()];
    aoe_world.add_entity(hero);
    aoe_world.add_entity(mob_a);
    aoe_world.add_entity(mob_b);
    aoe_world.sync_views_fast();

    let aoe_ab = serde_json::json!({
        "OnStart": [{
            "$type": "RPG.GameCore.DamageByAttackProperty",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
            "AttackProperty": {
                "AttackType": "Normal",
                "DamageType": {"DamageType": "Fire"},
                "DamagePercentage": {"IsDynamic": false, "FixedValue": {"Value": 0.0}},
                "StanceValue": {"IsDynamic": false, "FixedValue": {"Value": 30.0}}
            }
        }],
        "Modifiers": {
            "M_Step30": {
                "Stacking": "Stack",
                "Count": {"FixedValue": {"Value": 1}},
                "MaxCount": {"FixedValue": {"Value": 5}},
                "_CallbackList": [{
                    "Event": "OnStack",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.StackProperty",
                        "Property": "BreakDamageAddedRatioBase",
                        "PropertyValue": {"FixedValue": {"Value": 0.30}}
                    }]
                }]
            },
            "M_BhStep": {
                "_CallbackList": [{
                    "Event": "OnBeforeHit",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.AddModifier",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                        "ModifierName": "M_Step30"
                    }]
                }]
            }
        }
    });
    aoe_world
        .bundle_mut()
        .load_ability_json("Ab_AoeBh", &aoe_ab.to_string())
        .unwrap();
    let ab_ref = std::sync::Arc::clone(&aoe_world.bundle);
    aoe_world
        .modifier_engine
        .add_modifier(
            &ab_ref,
            crate::vm::modifier_engine::AddModifierParams {
                owner_id: "Hero",
                caster_id: "Hero",
                mod_name: "M_BhStep",
                ability_name: "Ab_AoeBh",
                ..Default::default()
            },
            |_| 0.0,
        )
        .unwrap();
    let mut aoe_ctx = ExecutionContext::new("Hero", "Ab_AoeBh");
    aoe_ctx.ability_target_ids = vec!["MobA".to_string(), "MobB".to_string()];
    aoe_world.execute_ability("Ab_AoeBh", aoe_ctx, "OnStart").unwrap();
    let dmg_a = 100000.0 - aoe_world.get_entity("MobA").unwrap().current_hp;
    let dmg_b = 100000.0 - aoe_world.get_entity("MobB").unwrap().current_hp;
    assert!(aoe_world.get_entity("MobA").unwrap().is_broken);
    assert!(aoe_world.get_entity("MobB").unwrap().is_broken);
    // Target 1 sees 0.50 (0.50 -> 0.80 excluded); Target 2 sees 0.80 (0.80 -> 1.10 excluded).
    assert!(
        ((dmg_b / dmg_a) - 1.2).abs() <= 1e-6,
        "expected AoE per-target break ratio 1.2 (0.80 vs 0.50), got dmg_a={dmg_a}, dmg_b={dmg_b}"
    );

    // 3) Direct edge deltas: 0.0, tiny 1e-13, NaN, Inf, negative delta, and missing entity.
    let mut eworld = BattleWorld::new();
    let mut owner = Entity::new(EntityId(20), "EdgeOwner", 100.0, 1000.0, false);
    owner.base_break_effect = 1.23405;
    eworld.add_entity(owner);
    eworld.sync_views_fast();
    eworld.internal_trace.enable(32);

    assert_eq!(
        eworld.calculate_break_effect_excluding_bh_delta("NoSuchEntity", 0.25),
        0.0
    );
    assert!(
        eworld.internal_trace.is_empty(),
        "missing entity must not emit EffectiveStat trace"
    );

    for noop_delta in [0.0, 1e-13, -1e-13, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let v = eworld.calculate_break_effect_excluding_bh_delta("EdgeOwner", noop_delta);
        assert!(
            (v - 1.234).abs() <= 1e-12,
            "noop/non-finite delta {noop_delta} must delegate to unified calculate_entity_stat -> 1.234, got {v}"
        );
    }
    let neg_v = eworld.calculate_break_effect_excluding_bh_delta("EdgeOwner", -0.30);
    assert!(
        (neg_v - 1.534).abs() <= 1e-12,
        "negative delta -0.30 on 1.23405 -> 1.53405 -> adsorb 1.534, got {neg_v}"
    );
    let recs = eworld.internal_trace.records();
    assert_eq!(recs.len(), 7);
    assert!(matches!(
        recs.last().unwrap().event,
        InternalEventKind::EffectiveStat { ref owner, final_value, .. }
            if owner == "EdgeOwner" && (final_value - 1.534).abs() <= 1e-12
    ));
}

#[test]
fn test_unified_family_ledger_filters_category_deferred_zero_props_and_isolates_other_stats() {
    use crate::status::{
        DurationTiming, ModifierOp, StackPolicy, StatModifier, StatType, StatusCategory,
        StatusInstance, StatusTagMask,
    };

    let mut world = BattleWorld::new();
    let mut hero = Entity::new(EntityId(1), "Hero", 100.0, 1000.0, false);
    hero.base_break_effect = 0.50004;
    hero.base_speed = 100.0;
    hero.base_white_speed = 100.0;
    hero.base_atk = 1000.0;
    hero.base_white_atk = 1000.0;
    hero.base_def = 500.0;
    hero.base_white_def = 500.0;
    hero.base_crit_rate = 0.05;
    hero.base_crit_dmg = 0.50;
    hero.base_dmg_boost = 0.0;
    world.add_entity(hero);
    world.sync_views_fast();

    // StatusManager: Buff (+0.00002), Debuff (-0.10), Transfer-excluded Buff (+0.20).
    let mk_status = |id: &str, cat: StatusCategory, tags: StatusTagMask, val: f64| StatusInstance {
        uid: 0,
        id: id.to_string(),
        name: id.to_string(),
        source_name: "Hero".to_string(),
        target_name: "Hero".to_string(),
        duration: None,
        timing: DurationTiming::TargetTurnEnd,
        modifiers: vec![StatModifier {
            stat: StatType::BreakEffect,
            op: ModifierOp::Add,
            value: val,
        }],
        stacks: 1,
        max_stacks: 1,
        stack_policy: StackPolicy::Replace,
        skip_current_clock: false,
        category: cat,
        tags,
        parent_key: None,
        parent_target_name: None,
    };
    world
        .status_mgr
        .add_status(mk_status("S_Buff", StatusCategory::Buff, StatusTagMask::NONE, 0.00002))
        .unwrap();
    world
        .status_mgr
        .add_status(mk_status("S_Debuff", StatusCategory::Debuff, StatusTagMask::NONE, -0.10))
        .unwrap();
    world
        .status_mgr
        .add_status(mk_status(
            "S_Transfer",
            StatusCategory::Buff,
            StatusTagMask(StatusTagMask::EXCLUDE_FROM_STAT_TRANSFERS),
            0.20,
        ))
        .unwrap();

    // VM modifiers: Buff Base (+0.73400), Buff Convert (+0.00006), Deferred/detached (+1.00),
    // and unrelated stats inside the 10^-3 adsorption window.
    let ab = serde_json::json!({
        "Modifiers": {
            "M_VmBase": { "BehaviorFlagList": [] },
            "M_VmConv": { "BehaviorFlagList": [] },
            "M_VmDetached": { "BehaviorFlagList": [] },
            "M_OtherStats": { "BehaviorFlagList": [] }
        }
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_LedgerFilter", &ab.to_string())
        .unwrap();
    let b = std::sync::Arc::clone(&world.bundle);
    let add_vm = |world: &mut BattleWorld, name: &str| {
        world
            .modifier_engine
            .add_modifier(
                &b,
                crate::vm::modifier_engine::AddModifierParams {
                    owner_id: "Hero",
                    caster_id: "Hero",
                    mod_name: name,
                    ability_name: "Ab_LedgerFilter",
                    ..Default::default()
                },
                |_| 0.0,
            )
            .unwrap()
            .uid
    };
    let u_base = add_vm(&mut world, "M_VmBase");
    world
        .modifier_engine
        .stack_property(u_base, "BreakDamageAddedRatioBase", 0.73400, false, false);
    let u_conv = add_vm(&mut world, "M_VmConv");
    world
        .modifier_engine
        .stack_property(u_conv, "BreakDamageAddedRatioConvert", 0.00006, true, false);
    let u_det = add_vm(&mut world, "M_VmDetached");
    world
        .modifier_engine
        .stack_property(u_det, "BreakDamageAddedRatioBase", 1.00, false, false);
    if let Some(m) = world.modifier_engine.by_uid.get_mut(&u_det) {
        m.stats_detached = true;
    }
    let u_other = add_vm(&mut world, "M_OtherStats");
    world
        .modifier_engine
        .stack_property(u_other, "SpeedDelta", 1.23405, false, false);
    world
        .modifier_engine
        .stack_property(u_other, "AttackAddedRatio", 0.23405, false, false);
    world
        .modifier_engine
        .stack_property(u_other, "CriticalChanceBase", 0.13405, false, false);
    world
        .modifier_engine
        .stack_property(u_other, "CriticalDamageBase", 0.23405, false, false);
    world
        .modifier_engine
        .stack_property(u_other, "AllDamageTypeAddedRatio", 0.23405, false, false);
    world
        .modifier_engine
        .stack_property(u_other, "DefenceAddedRatio", 0.23405, false, false);

    // 1) All categories, plain: 0.50004 + 0.00002 - 0.10 + 0.20 + 0.73400 + 0.00006 = 1.33412
    //    (detached +1.00 excluded; 1.33412 outside 1e-4 window -> stays 1.33412).
    let plain_all = world.calculate_entity_stat("Hero", StatType::BreakEffect, false, None);
    let plain_all_ref = world.calculate_entity_stat_ref("Hero", StatType::BreakEffect, false, None);
    assert!((plain_all - 1.33412).abs() <= 1e-12, "got {plain_all}");
    assert!((plain_all_ref - 1.33412).abs() <= 1e-12, "got {plain_all_ref}");

    // 2) exclude_transfers=true (*Base): excludes S_Transfer (+0.20) and M_VmConv (+0.00006),
    //    sum = 0.50004 + 0.00002 - 0.10 + 0.73400 = 1.13406 (NOT adsorbed because *Base).
    let base_excl = world.calculate_entity_stat("Hero", StatType::BreakEffect, true, None);
    assert!((base_excl - 1.13406).abs() <= 1e-12, "got {base_excl}");

    // 3) Category = Debuff only: 0.50004 - 0.10 = 0.40004 -> plain adsorbs to 0.400.
    let debuff_only =
        world.calculate_entity_stat("Hero", StatType::BreakEffect, false, Some(StatusCategory::Debuff));
    assert!((debuff_only - 0.400).abs() <= 1e-12, "got {debuff_only}");

    // 4) set_reinit_zero_prop zeroing Convert drops +0.00006 -> 1.33406 -> adsorbs to 1.334.
    world
        .modifier_engine
        .set_reinit_zero_prop("Hero", "BreakDamageAddedRatioConvert", true);
    let after_zero = world.calculate_entity_stat("Hero", StatType::BreakEffect, false, None);
    assert!((after_zero - 1.334).abs() <= 1e-12, "got {after_zero}");
    world
        .modifier_engine
        .set_reinit_zero_prop("Hero", "BreakDamageAddedRatioConvert", false);

    // 5) Non-family StatTypes remain completely untouched and emit 0 EffectiveStat traces.
    world.internal_trace.enable(32);
    assert!((world.calculate_entity_stat("Hero", StatType::Speed, false, None) - 101.23405).abs() <= 1e-12);
    assert!((world.calculate_entity_stat("Hero", StatType::AtkPercent, false, None) - 1234.05).abs() <= 1e-9);
    assert!((world.calculate_entity_stat("Hero", StatType::CritRate, false, None) - 0.18405).abs() <= 1e-12);
    assert!((world.calculate_entity_stat("Hero", StatType::CritDmg, false, None) - 0.73405).abs() <= 1e-12);
    assert!((world.calculate_entity_stat("Hero", StatType::DmgBoost, false, None) - 0.23405).abs() <= 1e-12);
    assert!((world.calculate_entity_stat("Hero", StatType::DefPercent, false, None) - 617.025).abs() <= 1e-9);
    assert!(
        world.internal_trace.is_empty(),
        "non-family StatType reads must not emit BreakEffect/Elation EffectiveStat traces"
    );
}


#[test]
fn test_alive_state_bit_alive_excludes_deathrattle_until_mask_allows_limbo() {
    let mut world = BattleWorld::new();
    let mut lotus = Entity::new(EntityId(1), "Lotus", 100.0, 1000.0, true);
    lotus.current_hp = 0.0;
    lotus.in_deathrattle_limbo = true;
    world.add_entity(lotus);
    world.add_entity(Entity::new(EntityId(2), "Living", 100.0, 1000.0, true));
    world.sync_views_fast();
    let mut ctx = ExecutionContext::new("Hero", "Ab_Test");
    let pred = |mask: &str| {
        serde_json::json!({
            "$type": "RPG.GameCore.ByTargetAliveState",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
            "AliveStateMask": mask
        })
    };
    ctx.param_entity_id = Some("Lotus".to_string());
    assert!(!eval_predicate(&world, Some(&pred("Bit_Alive")), &ctx).unwrap());
    assert!(eval_predicate(&world, Some(&pred("Alive|Limbo")), &ctx).unwrap());
    ctx.param_entity_id = Some("Living".to_string());
    assert!(eval_predicate(&world, Some(&pred("Bit_Alive")), &ctx).unwrap());
}

#[test]
fn test_setup_action_delay_link_persists_on_set_action_delay() {
    let mut world = BattleWorld::new();
    let mut owner = Entity::new(EntityId(1), "Owner", 100.0, 1000.0, true);
    owner.distance_remaining = 8000.0;
    let mut follower = Entity::new(EntityId(2), "Follower", 100.0, 1000.0, true);
    follower.distance_remaining = 9500.0;
    world.add_entity(owner);
    world.add_entity(follower);
    world.sync_views_fast();

    let mut ctx = ExecutionContext::new("Owner", "Ab_Init");
    let link_task = serde_json::json!({
        "$type": "RPG.GameCore.SetupActionDelayLink",
        "LinkOwner": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Owner" },
        "Follower": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Follower" },
        "OrderInLink": 1
    });
    world.execute_task(&link_task, &mut ctx).unwrap();

    let set_task = serde_json::json!({
        "$type": "RPG.GameCore.SetActionDelay",
        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Owner" },
        "Value": { "IsDynamic": false, "FixedValue": { "Value": 0.0 } }
    });
    world.execute_task(&set_task, &mut ctx).unwrap();

    assert_eq!(world.get_entity("Owner").unwrap().distance_remaining, 0.0);
    assert_eq!(world.get_entity("Follower").unwrap().distance_remaining, 0.0);
    assert_eq!(world.ready_queue, vec!["Owner".to_string(), "Follower".to_string()]);
}

#[test]
fn test_lock_action_delay_whitelist_redirect_decrease() {
    let mut world = BattleWorld::new();
    let hero = Entity::new(EntityId(1), "Hero", 100.0, 1000.0, false);
    let mut be = Entity::new(EntityId(2), "BE_Next", 100.0, 1000.0, false);
    be.is_battle_event = true;
    be.distance_remaining = 8000.0;
    let enemy = Entity::new(EntityId(3), "Enemy", 100.0, 1000.0, true);
    world.add_entity(hero);
    world.add_entity(be);
    world.add_entity(enemy);
    world.action_delay_redirects.insert("Hero".to_string(), "BE_Next".to_string());
    world.sync_views_fast();

    let lock_task = serde_json::json!({
        "$type": "RPG.GameCore.LockActionDelayChange",
        "LockTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "BE_Next" },
        "WhitelistRedirectChangeType": "Bit_Decrease"
    });
    let mut ctx = ExecutionContext::new("Enemy", "Ab_Lock");
    world.execute_task(&lock_task, &mut ctx).unwrap();

    // Direct decrease from non-whitelisted caster is blocked.
    let direct_dec = serde_json::json!({
        "$type": "RPG.GameCore.ModifyActionDelay",
        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "BE_Next" },
        "AddNormalizedValue": { "IsDynamic": false, "FixedValue": { "Value": -0.5 } }
    });
    world.execute_task(&direct_dec, &mut ctx).unwrap();
    assert_eq!(world.get_entity("BE_Next").unwrap().distance_remaining, 8000.0);

    // Redirected increase is blocked.
    let redir_inc = serde_json::json!({
        "$type": "RPG.GameCore.ModifyActionDelay",
        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Hero" },
        "AddNormalizedValue": { "IsDynamic": false, "FixedValue": { "Value": 0.2 } }
    });
    world.execute_task(&redir_inc, &mut ctx).unwrap();
    assert_eq!(world.get_entity("BE_Next").unwrap().distance_remaining, 8000.0);

    // Redirected decrease is allowed.
    let redir_dec = serde_json::json!({
        "$type": "RPG.GameCore.ModifyActionDelay",
        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Hero" },
        "AddNormalizedValue": { "IsDynamic": false, "FixedValue": { "Value": -0.5 } }
    });
    world.execute_task(&redir_dec, &mut ctx).unwrap();
    assert!((world.get_entity("BE_Next").unwrap().distance_remaining - 3000.0).abs() < 1e-6);
}

#[test]
fn test_on_listen_battle_event_die_updates_redirect() {
    let mut world = BattleWorld::new();
    let hero = Entity::new(EntityId(1), "Hero", 100.0, 1000.0, false);
    let mut be1 = Entity::new(EntityId(2), "BattleEvent_77", 100.0, 100.0, false);
    be1.is_battle_event = true;
    be1.is_countdown = true;
    let mut be2 = Entity::new(EntityId(3), "BattleEvent_77_2", 100.0, 100.0, false);
    be2.is_battle_event = true;
    be2.is_countdown = true;
    world.add_entity(hero);
    world.add_entity(be1);
    world.add_entity(be2);
    world.named_targets_map.insert(
        "BattleEventEntityList".to_string(),
        vec!["BattleEvent_77".to_string(), "BattleEvent_77_2".to_string()],
    );
    world.named_targets_map.insert("BE_Slot1".to_string(), vec!["BattleEvent_77".to_string()]);
    world.sync_views_fast();

    let ab_json = serde_json::json!({
        "Modifiers": {
            "M_Tag": {},
            "M_Watch": {
                "_CallbackList": [
                    {
                        "Event": "OnListenBattleEventDie",
                        "CallbackConfig": [{
                            "$type": "RPG.GameCore.PredicateTaskList",
                            "Predicate": {
                                "$type": "RPG.GameCore.ByIsContainModifier",
                                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity" },
                                "ModifierName": { "Value": "M_Tag" }
                            },
                            "SuccessTaskList": [{
                                "$type": "RPG.GameCore.SetDynamicValueByCharacterCount",
                                "ContextScope": "ContextModifier",
                                "DynamicKey": "_AliveBE",
                                "ReadTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "BattleEventEntityList" },
                                "AliveOnly": true
                            }]
                        }]
                    }
                ]
            }
        }
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_BE_Watch", &ab_json.to_string())
        .unwrap();
    let mut ctx = ExecutionContext::new("Hero", "Ab_BE_Watch");
    world
        .add_modifier_with_lifecycle(
            "BattleEvent_77", "M_Tag", "Ab_BE_Watch", None, None, None, false, None, false,
            FxHashMap::default(), FxHashMap::default(), false, &ctx,
        )
        .unwrap();
    let watch_uid = world
        .add_modifier_with_lifecycle(
            "Hero", "M_Watch", "Ab_BE_Watch", None, None, None, false, None, false,
            FxHashMap::default(), FxHashMap::default(), false, &ctx,
        )
        .unwrap()
        .unwrap();

    let destroy = serde_json::json!({
        "$type": "RPG.GameCore.DestroyBattleCharacter",
        "CharacterUniqueName": "BE_Slot1"
    });
    world.execute_task(&destroy, &mut ctx).unwrap();

    // ParamEntity still carried M_Tag during OnListenBattleEventDie, and current_hp was already 0.0.
    let alive_after = world
        .modifier_engine
        .get_modifier(watch_uid)
        .and_then(|m| m.dynamic_values.get(&dotnet_hash("_AliveBE")).copied());
    assert_eq!(alive_after, Some(1.0));
    assert_eq!(
        world.named_targets_map.get("BattleEventEntityList").cloned().unwrap_or_default(),
        vec!["BattleEvent_77_2".to_string()]
    );
}

#[test]
fn test_attach_entity_departed_mute_entity_action_adds_disable_action() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Hero", 100.0, 1000.0, false));
    world.add_entity(Entity::new(EntityId(2), "Ally1", 100.0, 1000.0, false));
    world.add_entity(Entity::new(EntityId(3), "Ally2", 100.0, 1000.0, false));
    world.sync_views_fast();

    let ab_json = serde_json::json!({
        "Modifiers": {
            "M_Mute": {
                "_CallbackList": [{
                    "Event": "OnStack",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.AttachEntityDeparted",
                        "ConfigGroupName": "MuteEntityAction"
                    }]
                }]
            },
            "M_Plain": {
                "_CallbackList": [{
                    "Event": "OnStack",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.AttachEntityDeparted"
                    }]
                }]
            }
        }
    });
    world.bundle_mut().load_ability_json("Ab_MuteDepart", &ab_json.to_string()).unwrap();
    let ctx = ExecutionContext::new("Hero", "Ab_MuteDepart");
    world.add_modifier_with_lifecycle(
        "Ally1", "M_Mute", "Ab_MuteDepart", None, None, None, false, None, false,
        FxHashMap::default(), FxHashMap::default(), false, &ctx,
    ).unwrap();
    world.add_modifier_with_lifecycle(
        "Ally2", "M_Plain", "Ab_MuteDepart", None, None, None, false, None, false,
        FxHashMap::default(), FxHashMap::default(), false, &ctx,
    ).unwrap();

    assert!(world.modifier_engine.has_behavior_flag("Ally1", "DisableAction", None));
    assert!(!world.modifier_engine.has_behavior_flag("Ally2", "DisableAction", None));
}

#[test]
fn test_on_hp_overflow_dispatches_negative_change_value_on_lock_hp() {
    let mut world = BattleWorld::new();
    let mut be = Entity::new(EntityId(1), "BE_Attacker", 100.0, 1000.0, false);
    be.is_battle_event = true;
    be.level = 80;
    let mut part = Entity::new(EntityId(2), "Part", 100.0, 1000.0, true);
    part.current_hp = 50.0;
    part.locked_hp_thresholds.insert("M_Lock".to_string(), 1.0);
    world.add_entity(be);
    world.add_entity(part);
    world.sync_views_fast();

    let ab_json = serde_json::json!({
        "Modifiers": {
            "M_Overflow": {
                "_CallbackList": [{
                    "Event": "OnHPOverflow",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.SetDynamicValueByChangeValue",
                        "ContextScope": "ContextModifier",
                        "DynamicKey": "_Overflow"
                    }]
                }]
            }
        }
    });
    world.bundle_mut().load_ability_json("Ab_Ov", &ab_json.to_string()).unwrap();
    let mut ctx = ExecutionContext::new("BE_Attacker", "Ab_Ov");
    let ov_uid = world.add_modifier_with_lifecycle(
        "Part", "M_Overflow", "Ab_Ov", None, None, None, false, None, false,
        FxHashMap::default(), FxHashMap::default(), false, &ctx,
    ).unwrap().unwrap();

    // ByBaseDamage fastpath: 200 dmg against 50 HP locked at 1.0 => actual_loss=49, overflow=-151.
    let dmg_base = serde_json::json!({
        "$type": "RPG.GameCore.DamageByAttackProperty",
        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Part" },
        "AttackProperty": {
            "$type": "RPG.GameCore.AttackData",
            "DamageType": { "DamageType": "Ice" },
            "DamageValue": { "IsDynamic": false, "FixedValue": { "Value": 200.0 } },
            "FinalFormulaType": "ByBaseDamage",
            "AttackType": "Ultra"
        }
    });
    world.execute_task(&dmg_base, &mut ctx).unwrap();
    let ov1 = world
        .modifier_engine
        .get_modifier(ov_uid)
        .and_then(|m| m.dynamic_values.get(&dotnet_hash("_Overflow")).copied())
        .unwrap_or(0.0);
    assert!((ov1 - (-151.0)).abs() < 1e-6, "expected -151.0, got {ov1}");
    assert!((world.get_entity("Part").unwrap().current_hp - 1.0).abs() < 1e-6);

    // Normal damage path against locked part already at 1.0 HP: full damage overflows negatively.
    let mut hero = Entity::new(EntityId(3), "Hero", 100.0, 1000.0, false);
    hero.base_atk = 100.0;
    hero.level = 80;
    world.add_entity(hero);
    world.sync_views_fast();
    let mut ctx2 = ExecutionContext::new("Hero", "Ab_Ov");
    let dmg_norm = serde_json::json!({
        "$type": "RPG.GameCore.DamageByAttackProperty",
        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Part" },
        "AttackProperty": {
            "$type": "RPG.GameCore.AttackData",
            "DamageType": { "DamageType": "Physical" },
            "DamagePercentage": { "IsDynamic": false, "FixedValue": { "Value": 1.0 } },
            "AttackType": "Normal"
        }
    });
    world.execute_task(&dmg_norm, &mut ctx2).unwrap();
    let ov2 = world
        .modifier_engine
        .get_modifier(ov_uid)
        .and_then(|m| m.dynamic_values.get(&dotnet_hash("_Overflow")).copied())
        .unwrap_or(0.0);
    assert!(ov2 < -10.0, "expected negative overflow on normal path, got {ov2}");
}

#[test]
fn test_retarget_damage_prefers_acting_caster_over_modifier_owner() {
    let mut world = BattleWorld::new();
    world.current_av = 54.16;
    world.add_entity(Entity::new(EntityId(1), "Carry", 120.0, 1000.0, false));
    world.add_entity(Entity::new(EntityId(2), "Support", 120.0, 1000.0, false));
    world.add_entity(Entity::new(EntityId(3), "EnemyA", 100.0, 5000.0, true));
    world.add_entity(Entity::new(EntityId(4), "EnemyB", 100.0, 5000.0, true));
    world.sync_views_fast();

    world
        .oracle
        .enemy_retarget_oracle
        .borrow_mut()
        .push((54.16, "Carry".to_string(), "EnemyB".to_string(), false, false));
    world
        .oracle
        .enemy_retarget_oracle
        .borrow_mut()
        .push((54.16, "Support".to_string(), "EnemyA".to_string(), false, false));

    let retarget_dmg = serde_json::json!({
        "$type": "RPG.GameCore.Retarget",
        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam" },
        "ByRandom": true,
        "MaxNumber": { "IsDynamic": false, "FixedValue": { "Value": 1 } },
        "TaskList": [
            {
                "$type": "RPG.GameCore.DamageByAttackProperty",
                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity" },
                "AttackProperty": {
                    "$type": "RPG.GameCore.AttackData",
                    "AttackType": "Pursued",
                    "DamageType": { "DamageType": "Wind" },
                    "DamagePercentage": { "IsDynamic": false, "FixedValue": { "Value": 0.5 } }
                }
            }
        ]
    });

    let mut ctx = ExecutionContext::new("Support", "Ab_Pursued");
    ctx.modifier_owner_id = Some("Carry".to_string());
    world.execute_task(&retarget_dmg, &mut ctx).unwrap();

    let entries = world.oracle.enemy_retarget_oracle.borrow();
    assert!(!entries[0].4, "Carry's retarget entry must remain unconsumed");
    assert!(entries[1].4, "Support's retarget entry must be consumed");
}

#[test]
fn test_create_battle_event_assist_without_skills_is_countdown_and_stacks_base_speed() {
    let mut world = BattleWorld::new();
    let caster = Entity::new(EntityId(1), "Caster", 100.0, 1000.0, false);
    world.add_entity(caster);

    let ab_json = serde_json::json!({
        "Name": "Ab_AssistCountdown",
        "Modifiers": {
            "M_BaseSpeed": {
                "_CallbackList": [
                    {
                        "Event": "OnStack",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.StackProperty",
                                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity" },
                                "Property": "BaseSpeed",
                                "PropertyValue": { "IsDynamic": false, "FixedValue": { "Value": 70.0 } }
                            }
                        ]
                    }
                ]
            }
        },
        "OnAdd": [
            {
                "$type": "RPG.GameCore.AddModifier",
                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                "ModifierName": { "Value": "M_BaseSpeed" }
            }
        ]
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_AssistCountdown", &ab_json.to_string())
        .unwrap();

    world.battle_event_blueprints.insert(
        99903,
        BattleEventBlueprint {
            is_player_controlled: false,
            event_id: 99903,
            event_sub_type: "AssistEvent".to_string(),
            team: "TeamLight".to_string(),
            level: 80,
            base_speed: 140.0,
            base_atk: 100.0,
            max_hp: 1000.0,
            max_sp: 0.0,
            element: String::new(),
            have_action_delay: true,
            ability_list: vec!["Ab_AssistCountdown".to_string()],
            passive_start_abilities: Vec::new(),
            initial_dynamics: FxHashMap::default(),
            skills: FxHashMap::default(),
            default_skill_key: String::new(),
            elation_skills: Vec::new(),
            skill_list: Vec::new(),
            skill_tags: FxHashMap::default(),
        },
    );

    let create = serde_json::json!({
        "$type": "RPG.GameCore.CreateBattleEvent",
        "EventID": { "IsDynamic": false, "FixedValue": { "Value": 99903 } },
        "Team": "TeamLight"
    });
    let mut ctx = ExecutionContext::new("Caster", "Ab_Spawn");
    world.execute_task(&create, &mut ctx).unwrap();

    let ent = world.get_entity("BattleEvent_99903").expect("spawned battle event");
    assert!(ent.is_countdown, "skill-less AssistEvent must remain a countdown");
    assert!(
        (ent.base_speed - 70.0).abs() < 1e-6,
        "expected stacked base_speed=70.0, got {}",
        ent.base_speed
    );

    // AssistEvent with skills and max_sp > 0.0 but HaveActionDelay == true and non-Ultra skill stays a countdown.
    let mut skills_nonempty = FxHashMap::default();
    skills_nonempty.insert(
        "Skill04".to_string(),
        BattleEventSkillMeta {
            use_type: String::new(),
            target_info: None,
            skill_id: 9990401,
            entry_ability: "Ab_AssistCountdown".to_string(),
            skill_type: "Elation".to_string(),
            attack_type: "Elation".to_string(),
            always_auto_lock: false,
            sp_need: 0.0,
        },
    );
    world.battle_event_blueprints.insert(
        99904,
        BattleEventBlueprint {
            is_player_controlled: false,
            event_id: 99904,
            event_sub_type: "AssistEvent".to_string(),
            team: "TeamLight".to_string(),
            level: 80,
            base_speed: 100.0,
            base_atk: 100.0,
            max_hp: 1000.0,
            max_sp: 100.0,
            element: String::new(),
            have_action_delay: true,
            ability_list: Vec::new(),
            passive_start_abilities: Vec::new(),
            initial_dynamics: FxHashMap::default(),
            skills: skills_nonempty,
            default_skill_key: "Skill04".to_string(),
            elation_skills: Vec::new(),
            skill_list: Vec::new(),
            skill_tags: FxHashMap::default(),
        },
    );
    let create_zero_sp = serde_json::json!({
        "$type": "RPG.GameCore.CreateBattleEvent",
        "EventID": { "IsDynamic": false, "FixedValue": { "Value": 99904 } },
        "Team": "TeamLight"
    });
    world.execute_task(&create_zero_sp, &mut ctx).unwrap();
    let ent_zero_sp = world
        .get_entity("BattleEvent_99904")
        .expect("spawned countdown AssistEvent");
    assert!(
        ent_zero_sp.is_countdown,
        "AssistEvent with have_action_delay == true and non-Ultra skill must remain a countdown"
    );

    // AssistEvent with have_action_delay == false, max_sp > 0.0, and Ultra skill is a castable Assist Ultimate.
    let mut skills_ultra = FxHashMap::default();
    skills_ultra.insert(
        "Skill03".to_string(),
        BattleEventSkillMeta {
            use_type: String::new(),
            target_info: None,
            skill_id: 9990501,
            entry_ability: "Ab_AssistCountdown".to_string(),
            skill_type: "Ultra".to_string(),
            attack_type: "Ultra".to_string(),
            always_auto_lock: false,
            sp_need: 8.0,
        },
    );
    world.battle_event_blueprints.insert(
        99905,
        BattleEventBlueprint {
            is_player_controlled: false,
            event_id: 99905,
            event_sub_type: "AssistEvent".to_string(),
            team: "TeamLight".to_string(),
            level: 80,
            base_speed: 100.0,
            base_atk: 100.0,
            max_hp: 1000.0,
            max_sp: 8.0,
            element: String::new(),
            have_action_delay: false,
            ability_list: Vec::new(),
            passive_start_abilities: Vec::new(),
            initial_dynamics: FxHashMap::default(),
            skills: skills_ultra,
            default_skill_key: "Skill03".to_string(),
            elation_skills: Vec::new(),
            skill_list: Vec::new(),
            skill_tags: FxHashMap::default(),
        },
    );
    let create_ult = serde_json::json!({
        "$type": "RPG.GameCore.CreateBattleEvent",
        "EventID": { "IsDynamic": false, "FixedValue": { "Value": 99905 } },
        "Team": "TeamLight"
    });
    world.execute_task(&create_ult, &mut ctx).unwrap();
    let ent_ult = world
        .get_entity("BattleEvent_99905")
        .expect("spawned SP-charged AssistEvent");
    assert!(
        !ent_ult.is_countdown,
        "SP-charged AssistEvent with have_action_delay == false and Ultra skill must not be a countdown"
    );
}

#[test]
fn test_set_dynamic_value_by_random_uses_oracle_and_clamps() {
    let mut world = BattleWorld::new();
    let mut hero = Entity::new(EntityId(1), "Hero", 100.0, 1000.0, false);
    hero.avatar_id = 9010;
    world.add_entity(hero);
    world.current_av = 162.54;
    world
        .oracle
        .random_value_oracle
        .borrow_mut()
        .push((162.54, 9010, "MDF_Coin".to_string(), 9.0, false));

    let task = serde_json::json!({
        "$type": "RPG.GameCore.SetDynamicValueByRandom",
        "ContextScope": "ContextAbility",
        "DynamicKey": "MDF_Coin",
        "IsInt": true,
        "Min": { "IsDynamic": false, "FixedValue": { "Value": 1 } },
        "Max": { "IsDynamic": false, "FixedValue": { "Value": 8 } }
    });
    let mut ctx = ExecutionContext::new("Hero", "Ab_Rand");
    let kh = crate::expr::dotnet_hash("MDF_Coin");

    world.execute_task(&task, &mut ctx).unwrap();
    assert_eq!(ctx.local_dynamics.get(&kh).copied(), Some(7.0));
    assert!(world.oracle.random_value_oracle.borrow()[0].4);

    // Without another unconsumed oracle entry, IsInt falls back to Min (lo).
    world.execute_task(&task, &mut ctx).unwrap();
    assert_eq!(ctx.local_dynamics.get(&kh).copied(), Some(1.0));
}

#[test]
fn test_modifier_owner_skill_targets_and_all_enemy_aliases() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Ally", 100.0, 1000.0, false));
    world.add_entity(Entity::new(EntityId(2), "Enemy1", 100.0, 1000.0, true));
    world.add_entity(Entity::new(EntityId(3), "Enemy2", 100.0, 1000.0, true));
    world.sync_views_fast();

    let mut ctx = ExecutionContext::new("Enemy1", "Ab_Test");
    ctx.modifier_owner_id = Some("Ally".to_string());
    ctx.skill_target_ids = vec!["Enemy2".to_string()];

    let skill_tgts = serde_json::json!({
        "$type": "RPG.GameCore.TargetAlias",
        "Alias": "ModifierOwnerSkillTargetEntityList"
    });
    let owner_enemies = serde_json::json!({
        "$type": "RPG.GameCore.TargetAlias",
        "Alias": "ModifierOwnerAllEnemy"
    });

    assert_eq!(
        crate::vm::target_alias::resolve_target_type(&world, Some(&skill_tgts), &ctx),
        vec!["Enemy2".to_string()]
    );
    assert_eq!(
        crate::vm::target_alias::resolve_target_type(&world, Some(&owner_enemies), &ctx),
        vec!["Enemy1".to_string(), "Enemy2".to_string()]
    );

    let mut ctx2 = ExecutionContext::new("Ally", "Ab_Test");
    ctx2.modifier_owner_id = Some("Enemy1".to_string());
    assert_eq!(
        crate::vm::target_alias::resolve_target_type(&world, Some(&owner_enemies), &ctx2),
        vec!["Ally".to_string()]
    );
}

#[test]
fn test_modify_skill_property_by_type() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Hero", 100.0, 1000.0, false));
    world.sync_views_fast();
    let sk_map = world
        .entity_skills_by_key
        .entry("Hero".to_string())
        .or_default();
    sk_map.insert(
        "Skill01".to_string(),
        ("Ab_Basic".to_string(), "Normal".to_string()),
    );
    sk_map.insert(
        "Skill02".to_string(),
        ("Ab_Skill".to_string(), "BPSkill".to_string()),
    );

    let set_task = serde_json::json!({
        "$type": "RPG.GameCore.ModifySkillPropertyByType",
        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
        "SkillTypes": ["Skill"],
        "Properties": [
            {
                "PropertyType": "BPNeed",
                "Value": { "IsDynamic": false, "FixedValue": { "Value": 0.0 } }
            }
        ]
    });
    let mut ctx = ExecutionContext::new("Hero", "Ab_Test");
    world.execute_task(&set_task, &mut ctx).unwrap();

    let ovs = world
        .skill_property_overrides
        .get("Hero")
        .expect("overrides created");
    assert_eq!(ovs.len(), 1);
    assert_eq!(ovs[0].skill_name, "Skill02");
    assert_eq!(ovs[0].property_type, "BPNeed");
    assert!((ovs[0].value - 0.0).abs() < 1e-6);
    assert!(!ovs[0].persistent);

    let unset_task = serde_json::json!({
        "$type": "RPG.GameCore.ModifySkillPropertyByType",
        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
        "SkillTypes": ["Skill"],
        "Properties": [
            {
                "PropertyType": "BPNeed",
                "OperatorType": "Unset"
            }
        ]
    });
    world.execute_task(&unset_task, &mut ctx).unwrap();
    assert!(world
        .skill_property_overrides
        .get("Hero")
        .is_some_and(|v| v.is_empty()));
}

#[test]
fn test_add_modifier_layer_add_zero_falls_back_to_def_layer_add_when_stack() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Caster", 100.0, 1000.0, false));
    world.add_entity(Entity::new(EntityId(2), "Target", 100.0, 1000.0, false));
    world.sync_views_fast();

    let ab_json = serde_json::json!({
        "Name": "Ab_LayerFallback",
        "Modifiers": {
            "M_WindfuryLike": {
                "Stacking": "ReplaceByCaster",
                "LayerAddWhenStack": { "IsDynamic": false, "FixedValue": { "Value": 1 } }
            }
        }
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_LayerFallback", &ab_json.to_string())
        .unwrap();

    let mut ctx = ExecutionContext::new("Caster", "Ab_LayerFallback");
    ctx.ability_target_ids = vec!["Target".to_string()];
    let add_task = serde_json::json!({
        "$type": "RPG.GameCore.AddModifier",
        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity" },
        "ModifierName": { "Value": "M_WindfuryLike" },
        "LayerAddWhenStack": { "IsDynamic": false, "FixedValue": { "Value": 0 } }
    });
    world.execute_task(&add_task, &mut ctx).unwrap();

    let uids = world
        .modifier_engine
        .get_owner_modifier_uids("Target", Some("M_WindfuryLike"));
    assert_eq!(uids.len(), 1);
    let inst = world.modifier_engine.get_modifier(uids[0]).unwrap();
    assert_eq!(inst.layer, 1);
}

#[test]
fn test_set_dynamic_value_by_variate_type_current_action_skill_index() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Hero", 100.0, 1000.0, false));
    world.entity_skill_lists.insert(
        "Hero".to_string(),
        vec![
            ("Ab_Skill0".to_string(), "Normal".to_string()),
            ("Ab_Skill1".to_string(), "BPSkill".to_string()),
            ("Ab_Skill2".to_string(), "BPSkill".to_string()),
        ],
    );
    world.current_skill_name = "Ab_Skill2".to_string();
    world.sync_views_fast();

    let task = serde_json::json!({
        "$type": "RPG.GameCore.SetDynamicValueByVariateType",
        "DynamicKey": "_CurIdx",
        "VariateType": "CurrentActionSkillIndex"
    });
    let mut ctx = ExecutionContext::new("Hero", "Ab_Test");
    world.execute_task(&task, &mut ctx).unwrap();

    let val = world
        .entity_dynamics
        .get(&("Hero".to_string(), dotnet_hash("_CurIdx")))
        .copied()
        .unwrap_or(-1.0);
    assert!((val - 2.0).abs() < 1e-6, "expected index 2.0, got {val}");
}

#[test]
fn test_on_before_energy_point_change_jbelcfcekan_cancels_consumption() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Hero", 100.0, 1000.0, false));
    world.sync_views_fast();
    let h_energy = dotnet_hash("Skill22_Energy");
    world
        .entity_dynamics
        .insert(("Hero".to_string(), h_energy), 4.0);

    let ab_json = serde_json::json!({
        "Name": "Ab_CancelEnergyConsume",
        "Modifiers": {
            "M_Cancel": {
                "_CallbackList": [
                    {
                        "Event": "OnBeforeEnergyPointChange",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.PredicateTaskList",
                                "Predicate": {
                                    "$type": "RPG.GameCore.ByCompareChangeValue",
                                    "ChangeValueIndex": 1,
                                    "CompareType": "Less",
                                    "CompareValue": { "IsDynamic": false, "FixedValue": { "Value": 0.0 } }
                                },
                                "SuccessTaskList": [
                                    {
                                        "$type": "JBELCFCEKAN",
                                        "GHHGMAGFHLG": { "IsDynamic": false, "FixedValue": { "Value": 0.0 } }
                                    }
                                ]
                            }
                        ]
                    }
                ]
            }
        }
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_CancelEnergyConsume", &ab_json.to_string())
        .unwrap();

    let mut ctx = ExecutionContext::new("Hero", "Ab_CancelEnergyConsume");
    let add_mod = serde_json::json!({
        "$type": "RPG.GameCore.AddModifier",
        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
        "ModifierName": { "Value": "M_Cancel" }
    });
    world.execute_task(&add_mod, &mut ctx).unwrap();

    let consume = serde_json::json!({
        "$type": "LAJIKDENEOO",
        "HILNFHCPEAD": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
        "FHLJGDGMMHK": "Skill22_Energy",
        "AJHHCOHFIFA": { "IsDynamic": false, "FixedValue": { "Value": -4.0 } }
    });
    world.execute_task(&consume, &mut ctx).unwrap();
    let after_consume = world
        .entity_dynamics
        .get(&("Hero".to_string(), h_energy))
        .copied()
        .unwrap_or(-1.0);
    assert!(
        (after_consume - 4.0).abs() < 1e-6,
        "expected Skill22_Energy=4.0 after cancelled consumption, got {after_consume}"
    );

    let gain = serde_json::json!({
        "$type": "LAJIKDENEOO",
        "HILNFHCPEAD": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
        "FHLJGDGMMHK": "Skill22_Energy",
        "AJHHCOHFIFA": { "IsDynamic": false, "FixedValue": { "Value": 2.0 } }
    });
    world.execute_task(&gain, &mut ctx).unwrap();
    let after_gain = world
        .entity_dynamics
        .get(&("Hero".to_string(), h_energy))
        .copied()
        .unwrap_or(-1.0);
    assert!(
        (after_gain - 6.0).abs() < 1e-6,
        "expected Skill22_Energy=6.0 after positive gain, got {after_gain}"
    );
}

#[test]
fn test_explicit_zero_dynamic_stance_not_fabricated_and_zero_hp_can_break() {
    let mut world = BattleWorld::new();
    world.crit_mode = CritMode::Never;

    let mut hero = Entity::new(EntityId(1), "Hero", 120.0, 2000.0, false);
    hero.element = "Wind".to_string();
    hero.base_atk = 5000.0;
    world.add_entity(hero);

    let mut boss = Entity::new(EntityId(2), "Boss", 100.0, 1000.0, true);
    boss.current_hp = 500.0;
    boss.max_toughness = 180.0;
    boss.current_toughness = 45.0;
    boss.weaknesses = vec!["Wind".to_string()];
    world.add_entity(boss);

    let mut dead_add = Entity::new(EntityId(3), "DeadAdd", 100.0, 1000.0, true);
    dead_add.current_hp = 0.0;
    dead_add.max_toughness = 180.0;
    dead_add.current_toughness = 45.0;
    dead_add.weaknesses = vec!["Wind".to_string()];
    dead_add.in_deathrattle_limbo = true;
    world.add_entity(dead_add);

    // Explicit dynamic StanceValue evaluating to 0.0 on a Skill03 / Ultra hit must NOT fabricate 60.0
    let zero_stance_task = serde_json::json!({
        "$type": "RPG.GameCore.DamageByAttackProperty",
        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity" },
        "AttackProperty": {
            "$type": "RPG.GameCore.AttackData",
            "AttackType": "Ultra",
            "DamageType": { "DamageType": "Wind" },
            "DamagePercentage": { "IsDynamic": false, "FixedValue": { "Value": 0.1 } },
            "StanceValue": {
                "IsDynamic": true,
                "PostfixExpr": {
                    "DynamicHashes": [1659254037],
                    "FixedValues": [],
                    "OpCodes": "AQAR"
                }
            }
        }
    });
    let mut ctx_zero = ExecutionContext::new("Hero", "Avatar_Test_00_Skill03_Finish_Phase02");
    ctx_zero.ability_target_ids = vec!["Boss".to_string()];
    ctx_zero.local_dynamics.insert(1659254037, 0.0);
    world.execute_task(&zero_stance_task, &mut ctx_zero).unwrap();
    let b = world.get_entity("Boss").unwrap();
    assert!((b.current_toughness - 45.0).abs() < 1e-6);
    assert!(!b.is_broken);

    // Positive StanceValue on an already-0.0 HP target still reduces toughness and breaks
    // (matches multi-hit TriggerStanceCountDown_Test GT in Archer/Sparxie).
    let pos_stance_task = serde_json::json!({
        "$type": "RPG.GameCore.DamageByAttackProperty",
        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity" },
        "AttackProperty": {
            "$type": "RPG.GameCore.AttackData",
            "AttackType": "Ultra",
            "DamageType": { "DamageType": "Wind" },
            "DamagePercentage": { "IsDynamic": false, "FixedValue": { "Value": 1.0 } },
            "StanceValue": { "IsDynamic": false, "FixedValue": { "Value": 60.0 } }
        }
    });
    let mut ctx_dead = ExecutionContext::new("Hero", "MultiHit");
    ctx_dead.ability_target_ids = vec!["DeadAdd".to_string()];
    world.execute_task(&pos_stance_task, &mut ctx_dead).unwrap();
    let da = world.get_entity("DeadAdd").unwrap();
    assert!((da.current_toughness - 0.0).abs() < 1e-6);
    assert!(da.is_broken);
}

#[test]
fn test_init_spawned_monster_with_create_false_skips_duplicate_create_event() {
    let mut world = BattleWorld::new();
    let hero = Entity::new(EntityId(1), "Hero", 100.0, 1000.0, false);
    let mob = Entity::new(EntityId(2), "Mob", 100.0, 1000.0, true);
    world.add_entity(hero);
    world.add_entity(mob);
    world.sync_views_fast();

    let watch_ab = serde_json::json!({
        "Modifiers": {
            "M_WatchCreate": {
                "_CallbackList": [{
                    "Event": "OnListenCharacterCreate",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                        "Key": { "Value": "CreateCnt" },
                        "AddValue": { "IsDynamic": false, "FixedValue": { "Value": 1.0 } }
                    }]
                }]
            }
        }
    });
    let mob_ab = serde_json::json!({
        "OnAdd": [{
            "$type": "RPG.GameCore.SetDynamicValueByAddValue",
            "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
            "Key": { "Value": "AddCnt" },
            "AddValue": { "IsDynamic": false, "FixedValue": { "Value": 1.0 } }
        }]
    });
    let b = std::sync::Arc::make_mut(&mut world.bundle);
    b.load_ability_json("WatchAb", &watch_ab.to_string()).unwrap();
    b.load_ability_json("MobOnAdd", &mob_ab.to_string()).unwrap();
    world.modifier_engine.add_modifier(
        &world.bundle,
        crate::vm::modifier_engine::AddModifierParams {
            owner_id: "Hero",
            caster_id: "Hero",
            mod_name: "M_WatchCreate",
            ability_name: "WatchAb",
            ..Default::default()
        },
        |_| 0.0,
    );

    let bp = SummonMonsterBlueprint {
        debuff_resist: FxHashMap::default(),
        effect_hit_rate: 0.0,
        name: "Mob".to_string(),
        monster_id: 1,
        monster_template_id: 1,
        rank: "Minion".to_string(),
        level: 80,
        max_hp: 1000.0,
        base_atk: 100.0,
        base_def: 100.0,
        base_speed: 100.0,
        effect_res: 0.0,
        max_toughness: 30.0,
        stance_count: 1,
        initial_distance: 10000.0,
        initial_delay_ratio: 1.0,
        is_boss: false,
        weaknesses: Vec::new(),
        damage_res: FxHashMap::default(),
        summon_ids: Vec::new(),
        ai_spec_json: None,
        ability_list: vec!["MobOnAdd".to_string()],
        passive_start_abilities: Vec::new(),
        initial_dynamics: FxHashMap::default(),
        custom_value_tag_hashes: FxHashSet::default(),
        max_phase: 1,
        phase_max_hps: vec![1000.0],
        phase_max_toughnesses: vec![30.0],
    };

    world.init_spawned_monster_with_create("Mob", &bp, false).unwrap();
    assert_eq!(world.entity_dynamics.get_str("Hero", dotnet_hash("CreateCnt")), None);
    assert_eq!(world.entity_dynamics.get_str("Mob", dotnet_hash("AddCnt")), Some(1.0));

    let mob2 = Entity::new(EntityId(3), "Mob2", 100.0, 1000.0, true);
    world.add_entity(mob2);
    world.sync_views_fast();
    world.init_spawned_monster_with_create("Mob2", &bp, true).unwrap();
    assert_eq!(world.entity_dynamics.get_str("Hero", dotnet_hash("CreateCnt")), Some(1.0));
    assert_eq!(world.entity_dynamics.get_str("Mob2", dotnet_hash("AddCnt")), Some(1.0));
}

#[test]
fn test_exo_toughness_reduces_and_breaks_on_zero_hp_target() {
    let mut world = BattleWorld::new();
    let hero = Entity::new(EntityId(1), "Hero", 100.0, 1000.0, false);
    let mut mob = Entity::new(EntityId(2), "Mob", 100.0, 1000.0, true);
    mob.current_hp = 0.0;
    mob.max_toughness = 180.0;
    mob.current_toughness = 0.0;
    mob.is_broken = true;
    mob.red_stance_active = true;
    mob.red_stance_count = 1;
    mob.max_red_stance = 72.0;
    mob.current_red_stance = 12.0;
    world.add_entity(hero);
    world.add_entity(mob);
    world.sync_views_fast();

    world
        .apply_toughness_reduction("Hero", "Mob", "Fire", 60.0, "TestSkill", None)
        .unwrap();

    let mob = world.get_entity("Mob").unwrap();
    assert!((mob.current_red_stance - 0.0).abs() < 1e-6);
    assert!(!mob.red_stance_active);
    assert_eq!(mob.red_stance_count, 0);

    // Target killed by main Weakness Break still enters Exo-Toughness and receives overflow.
    let mut mob2 = Entity::new(EntityId(3), "Mob2", 100.0, 1000.0, true);
    mob2.current_hp = 1.0;
    mob2.max_toughness = 180.0;
    mob2.current_toughness = 3.0;
    mob2.is_broken = false;
    mob2.red_stance_active = false;
    mob2.red_stance_count = 1;
    mob2.max_red_stance = 72.0;
    mob2.current_red_stance = 0.0;
    world.add_entity(mob2);
    world.sync_views_fast();

    world
        .apply_toughness_reduction("Hero", "Mob2", "Fire", 13.5, "TestSkill", None)
        .unwrap();

    let mob2 = world.get_entity("Mob2").unwrap();
    assert_eq!(mob2.current_hp, 0.0);
    assert!(mob2.is_broken);
    assert!(mob2.red_stance_active);
    assert!((mob2.current_red_stance - 61.5).abs() < 1e-6);
}

#[test]
fn test_on_before_attack_atk_offset_only_defers_added_atk() {
    let run_case = |remove_mode: bool| -> f64 {
        let mut world = BattleWorld::new();
        let mut hero = Entity::new(EntityId(1), "Hero", 100.0, 1000.0, false);
        hero.level = 80;
        hero.base_atk = 1000.0;
        hero.base_white_atk = 1000.0;
        hero.base_crit_rate = 0.0;
        hero.base_crit_dmg = 0.5;
        let mut mob = Entity::new(EntityId(2), "Mob", 100.0, 100000.0, true);
        mob.level = 80;
        mob.base_def = 1000.0;
        mob.max_toughness = 0.0;
        mob.current_toughness = 0.0;
        mob.toughness_dmg_reduction = 0.0;
        mob.damage_res.insert("Quantum".to_string(), 0.0);
        world.add_entity(hero);
        world.add_entity(mob);
        world.sync_views_fast();

        let hook_ab = if remove_mode {
            serde_json::json!({
                "Modifiers": {
                    "M_AtkBuff": {
                        "Properties": [{
                            "Property": "AttackAddedRatio",
                            "Value": { "IsDynamic": false, "FixedValue": { "Value": 0.5 } }
                        }]
                    },
                    "M_Hook": {
                        "_CallbackList": [{
                            "Event": "OnBeforeAttack",
                            "CallbackConfig": [{
                                "$type": "RPG.GameCore.RemoveModifier",
                                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity" },
                                "ModifierName": "M_AtkBuff"
                            }]
                        }]
                    }
                }
            })
        } else {
            serde_json::json!({
                "Modifiers": {
                    "M_AtkBuff": {
                        "Properties": [{
                            "Property": "AttackAddedRatio",
                            "Value": { "IsDynamic": false, "FixedValue": { "Value": 0.5 } }
                        }]
                    },
                    "M_Hook": {
                        "_CallbackList": [{
                            "Event": "OnBeforeAttack",
                            "CallbackConfig": [{
                                "$type": "RPG.GameCore.AddModifier",
                                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity" },
                                "ModifierName": "M_AtkBuff"
                            }]
                        }]
                    }
                }
            })
        };
        let atk_ab = serde_json::json!({
            "OnStart": [{
                "$type": "RPG.GameCore.DamageByAttackProperty",
                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity" },
                "AttackProperty": {
                    "AttackType": "Insert",
                    "DamageType": { "DamageType": "Quantum" },
                    "DamagePercentage": { "IsDynamic": false, "FixedValue": { "Value": 1.0 } }
                }
            }]
        });
        let b = std::sync::Arc::make_mut(&mut world.bundle);
        b.load_ability_json("HookAb", &hook_ab.to_string()).unwrap();
        b.load_ability_json("AtkAb", &atk_ab.to_string()).unwrap();
        world.modifier_engine.add_modifier(
            &world.bundle,
            crate::vm::modifier_engine::AddModifierParams {
                owner_id: "Hero",
                caster_id: "Hero",
                mod_name: "M_Hook",
                ability_name: "HookAb",
                ..Default::default()
            },
            |_| 0.0,
        );
        if remove_mode {
            world.modifier_engine.add_modifier(
                &world.bundle,
                crate::vm::modifier_engine::AddModifierParams {
                    owner_id: "Hero",
                    caster_id: "Hero",
                    mod_name: "M_AtkBuff",
                    ability_name: "HookAb",
                    ..Default::default()
                },
                |_| 0.0,
            );
        }

        let mut ctx = ExecutionContext::new("Hero", "AtkAb");
        ctx.ability_target_ids = vec!["Mob".to_string()];
        world.execute_ability("AtkAb", ctx, "OnStart").unwrap();
        100000.0 - world.get_entity("Mob").unwrap().current_hp
    };

    let dmg_after_remove = run_case(true);
    let dmg_after_add = run_case(false);
    // Both hit 1 damages must reflect base ATK 1000 (500 after Lv80/Def1000 0.5 def mult):
    // - removing +50% ATK in OnBeforeAttack takes effect on hit 1 (not restored by offset)
    // - adding +50% ATK in OnBeforeAttack is deferred off hit 1
    assert!(
        (dmg_after_remove - 500.0).abs() < 1e-3,
        "expected removed ATK buff not to apply on hit 1 (~500.0), got {dmg_after_remove}"
    );
    assert!(
        (dmg_after_add - 500.0).abs() < 1e-3,
        "expected newly added ATK buff to be deferred off hit 1 (~500.0), got {dmg_after_add}"
    );
}

#[test]
fn test_is_silence_skips_lifecycle_events_but_executes_entry_ability() {
    use crate::simulator::{ActorSkillSet, TurnSimulator};
    use crate::vm::world::CommonSkillDef;

    let mut sim = TurnSimulator::new();
    let mut hero = Entity::new(EntityId(1), "Hero", 100.0, 1000.0, false);
    hero.base_white_atk = 1000.0;
    sim.world.add_entity(hero);
    sim.world
        .add_entity(Entity::new(EntityId(2), "Mob", 90.0, 10000.0, true));

    let observer_ab = serde_json::json!({
        "Name": "ObsAb",
        "Modifiers": {
            "M_Obs": {
                "_CallbackList": [
                    {
                        "Event": "OnBeforeSkillUse",
                        "CallbackConfig": [{
                            "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                            "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity" },
                            "Key": { "Value": "CntBeforeSkill" },
                            "AddValue": { "IsDynamic": false, "FixedValue": { "Value": 1 } }
                        }]
                    },
                    {
                        "Event": "OnAfterSkillUse",
                        "CallbackConfig": [{
                            "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                            "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity" },
                            "Key": { "Value": "CntAfterSkill" },
                            "AddValue": { "IsDynamic": false, "FixedValue": { "Value": 1 } }
                        }]
                    },
                    {
                        "Event": "OnActionEnd",
                        "CallbackConfig": [{
                            "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                            "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity" },
                            "Key": { "Value": "CntActionEnd" },
                            "AddValue": { "IsDynamic": false, "FixedValue": { "Value": 1 } }
                        }]
                    },
                    {
                        "Event": "OnAfterAction",
                        "CallbackConfig": [{
                            "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                            "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity" },
                            "Key": { "Value": "CntAfterAction" },
                            "AddValue": { "IsDynamic": false, "FixedValue": { "Value": 1 } }
                        }]
                    }
                ]
            }
        }
    });
    let entry_ab = serde_json::json!({
        "Name": "EntryAb",
        "OnStart": [{
            "$type": "RPG.GameCore.SetDynamicValueByAddValue",
            "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
            "Key": { "Value": "CntEntry" },
            "AddValue": { "IsDynamic": false, "FixedValue": { "Value": 1 } }
        }]
    });
    let b = std::sync::Arc::make_mut(&mut sim.world.bundle);
    b.load_ability_json("ObsAb", &observer_ab.to_string()).unwrap();
    b.load_ability_json("EntryAb", &entry_ab.to_string()).unwrap();
    sim.world.modifier_engine.add_modifier(
        &sim.world.bundle,
        crate::vm::modifier_engine::AddModifierParams {
            owner_id: "Hero",
            caster_id: "Hero",
            mod_name: "M_Obs",
            ability_name: "ObsAb",
            ..Default::default()
        },
        |_| 0.0,
    );

    let mut ss = ActorSkillSet::ally("EntryAb", "EntryAb", "EntryAb");
    ss.silent_skill_keys.insert("SkillSilent".to_string());
    sim.skill_sets.insert("Hero".to_string(), ss);

    sim.world.common_skills.insert(
        ("Hero".to_string(), "CommonSilent".to_string()),
        CommonSkillDef {
            skill_id: 700001,
            skill_name: "CommonSilent".to_string(),
            skill_type: "Ultra".to_string(),
            entry_ability: "EntryAb".to_string(),
            ability_list: vec!["EntryAb".to_string()],
            target_type: "AllTeamMember".to_string(),
            usable_conditions: Vec::new(),
            is_silence: true,
        },
    );

    // 1) Silent ActorSkillSet skill: Entry runs, lifecycle suppressed.
    sim.execute_skill_frame(
        "Hero",
        "EntryAb",
        "SkillSilent",
        vec!["Mob".to_string()],
        "BPSkill",
        "BPSkill",
        false,
    )
    .unwrap();
    // 2) Silent CommonSkillDef skill: Entry runs, lifecycle suppressed.
    sim.execute_skill_frame(
        "Hero",
        "EntryAb",
        "CommonSilent",
        vec!["Hero".to_string()],
        "Ultra",
        "Ultra",
        false,
    )
    .unwrap();

    assert_eq!(sim.world.entity_dynamics.get_str("Hero", dotnet_hash("CntEntry")).unwrap_or(0.0), 2.0);
    assert_eq!(sim.world.entity_dynamics.get_str("Hero", dotnet_hash("CntBeforeSkill")).unwrap_or(0.0), 0.0);
    assert_eq!(sim.world.entity_dynamics.get_str("Hero", dotnet_hash("CntAfterSkill")).unwrap_or(0.0), 0.0);
    assert_eq!(sim.world.entity_dynamics.get_str("Hero", dotnet_hash("CntActionEnd")).unwrap_or(0.0), 0.0);
    assert_eq!(sim.world.entity_dynamics.get_str("Hero", dotnet_hash("CntAfterAction")).unwrap_or(0.0), 0.0);

    // 3) Normal (non-silent) skill: Entry runs AND all lifecycle events fire.
    sim.execute_skill_frame(
        "Hero",
        "EntryAb",
        "SkillNormal",
        vec!["Mob".to_string()],
        "BPSkill",
        "BPSkill",
        false,
    )
    .unwrap();

    assert_eq!(sim.world.entity_dynamics.get_str("Hero", dotnet_hash("CntEntry")).unwrap_or(0.0), 3.0);
    assert_eq!(sim.world.entity_dynamics.get_str("Hero", dotnet_hash("CntBeforeSkill")).unwrap_or(0.0), 1.0);
    assert_eq!(sim.world.entity_dynamics.get_str("Hero", dotnet_hash("CntAfterSkill")).unwrap_or(0.0), 1.0);
    assert_eq!(sim.world.entity_dynamics.get_str("Hero", dotnet_hash("CntActionEnd")).unwrap_or(0.0), 1.0);
    assert_eq!(sim.world.entity_dynamics.get_str("Hero", dotnet_hash("CntAfterAction")).unwrap_or(0.0), 1.0);
}

#[test]
fn test_dirty_hp_ratio_clamps_ally_above_50_percent_without_killing() {
    let mut world = BattleWorld::new();
    let mut ally = Entity::new(EntityId(1), "Ally", 100.0, 5000.0, false);
    ally.base_max_hp = 5000.0;
    ally.current_hp = 5000.0;
    world.add_entity(ally);

    let ab = serde_json::json!({
        "Name": "DirtyAb",
        "Modifiers": {
            "M_Dirty60": {
                "Properties": {
                    "DirtyHPRatio": { "IsDynamic": false, "FixedValue": { "Value": 0.60 } }
                }
            },
            "M_Dirty100": {
                "Properties": {
                    "DirtyHPRatio": { "IsDynamic": false, "FixedValue": { "Value": 1.0 } }
                }
            }
        }
    });
    let b = std::sync::Arc::make_mut(&mut world.bundle);
    b.load_ability_json("DirtyAb", &ab.to_string()).unwrap();

    world.modifier_engine.add_modifier(
        &world.bundle,
        crate::vm::modifier_engine::AddModifierParams {
            owner_id: "Ally",
            caster_id: "Ally",
            mod_name: "M_Dirty60",
            ability_name: "DirtyAb",
            ..Default::default()
        },
        |_| 0.0,
    );
    world.recompute_dirty_hp_ratio("Ally").unwrap();
    let hp_after_60 = world.get_entity("Ally").unwrap().current_hp;
    assert!(
        (hp_after_60 - 2000.0).abs() < 1e-3,
        "expected ally HP clamped to 40% (2000.0) at DirtyHPRatio=0.60, got {hp_after_60}"
    );

    world.modifier_engine.add_modifier(
        &world.bundle,
        crate::vm::modifier_engine::AddModifierParams {
            owner_id: "Ally",
            caster_id: "Ally",
            mod_name: "M_Dirty100",
            ability_name: "DirtyAb",
            ..Default::default()
        },
        |_| 0.0,
    );
    world.recompute_dirty_hp_ratio("Ally").unwrap();
    let hp_after_100 = world.get_entity("Ally").unwrap().current_hp;
    assert!(
        (hp_after_100 - 1.0).abs() < 1e-3,
        "expected ally HP clamped to minimum 1.0 at DirtyHPRatio>=1.0, got {hp_after_100}"
    );
}

#[test]
fn test_normalize_explicit_skill_targets_rejects_enemy_on_ally_only_skill() {
    use crate::simulator::{ActorSkillSet, TurnSimulator};

    let mut sim = TurnSimulator::new();
    sim.world
        .add_entity(Entity::new(EntityId(1), "AllyA", 100.0, 1000.0, false));
    sim.world
        .add_entity(Entity::new(EntityId(2), "AllyB", 100.0, 1000.0, false));
    sim.world
        .add_entity(Entity::new(EntityId(3), "Boss", 90.0, 5000.0, true));

    let mut ss = ActorSkillSet::ally("BasicAb", "SkillAb", "UltAb");
    ss.skill_target_infos.insert(
        "Skill02".to_string(),
        serde_json::json!({ "TargetType": "AllTeamMember" }),
    );
    sim.skill_sets.insert("AllyA".to_string(), ss);

    let normalized =
        sim.normalize_explicit_skill_targets("AllyA", "Skill02", vec!["Boss".to_string()]);
    assert_eq!(normalized, vec!["AllyA".to_string(), "AllyB".to_string()]);
}

#[test]
fn test_remove_backup_servant_retains_active_memosprite() {
    use crate::vm::target_alias::resolve_target_alias;

    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Ally", 100.0, 1000.0, false));
    let mut active_sv = Entity::new(EntityId(2), "ActiveSv", 100.0, 500.0, false);
    active_sv.is_memosprite = true;
    active_sv.is_backup = false;
    world.add_entity(active_sv);
    let mut backup_sv = Entity::new(EntityId(3), "BackupSv", 100.0, 500.0, false);
    backup_sv.is_memosprite = true;
    backup_sv.is_backup = true;
    world.add_entity(backup_sv);

    let ctx = ExecutionContext::new("Ally", "TestAb");
    let keep_active = resolve_target_alias(&world, "AllLightTeam.RemoveBackupServant", &ctx);
    assert_eq!(keep_active, vec!["Ally".to_string(), "ActiveSv".to_string()]);

    let no_sv = resolve_target_alias(&world, "AllLightTeam.RemoveServant", &ctx);
    assert_eq!(no_sv, vec!["Ally".to_string()]);
}

#[test]
fn test_internal_trace_shadow_explicit_lifetime_add_and_default_set_permanent() {
    use crate::internal_trace::InternalEventKind;

    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Owner", 100.0, 1000.0, false));
    let ability = serde_json::json!({
        "OnStart": [
            {
                "$type": "RPG.GameCore.AddModifier",
                "TargetType": {"Alias": "Caster"},
                "ModifierName": "M_LifeTrace"
            },
            {
                "$type": "RPG.GameCore.SetModifierValue",
                "ModifierName": {"Value": "M_LifeTrace"},
                "ValueType": "LifeTime",
                "ModifyFunction": "Add",
                "Value": {"FixedValue": {"Value": 1.0}}
            },
            {
                "$type": "RPG.GameCore.SetModifierValue",
                "ModifierName": {"Value": "M_LifeTrace"},
                "ValueType": "LifeTime",
                "Value": {"FixedValue": {"Value": -1.0}}
            }
        ],
        "Modifiers": {
            "M_LifeTrace": {
                "LifeTime": {"FixedValue": {"Value": 2}}
            }
        }
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_LifeTrace", &ability.to_string())
        .unwrap();
    world.current_av = 3.5;
    world.internal_trace.enable(64);

    let ctx = ExecutionContext::new("Owner", "Ab_LifeTrace");
    world.execute_ability("Ab_LifeTrace", ctx, "OnStart").unwrap();

    let modifier = world
        .modifier_engine
        .by_uid
        .values()
        .find(|m| m.name == "M_LifeTrace")
        .expect("permanent modifier should remain present");
    assert_eq!(modifier.life_time, None);
    assert_eq!(modifier.layer, 1);

    let records = world.internal_trace.records();
    let sets: Vec<_> = records
        .iter()
        .filter_map(|r| match &r.event {
            InternalEventKind::ModifierValueSet {
                modifier,
                value_type,
                modify_function,
                requested,
                before_life_time,
                after_life_time,
                destroy_requested,
                config_value_type_present,
                config_modify_function_present,
                config_value_present,
                ..
            } if modifier == "M_LifeTrace" => Some((
                value_type.clone(),
                modify_function.clone(),
                *requested,
                *before_life_time,
                *after_life_time,
                *destroy_requested,
                *config_value_type_present,
                *config_modify_function_present,
                *config_value_present,
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        sets,
        vec![
            (
                "LifeTime".to_string(),
                "Add".to_string(),
                1.0,
                Some(2.0),
                Some(3.0),
                false,
                true,
                true,
                true,
            ),
            (
                "LifeTime".to_string(),
                "Set".to_string(),
                -1.0,
                Some(3.0),
                None,
                false,
                true,
                false,
                true,
            ),
        ]
    );

    #[derive(Debug, PartialEq)]
    struct ShadowObs {
        modify_function: String,
        modify_function_present: bool,
        requested: f64,
        before_life_time: Option<f64>,
        legacy_after_life_time: Option<f64>,
        legacy_destroy_requested: bool,
        modeled_before_current_life: i32,
        modeled_before_init_life_time: i32,
        modeled_operand: i32,
        modeled_after_current_life: i32,
        modeled_after_init_life_time: i32,
        modeled_after_life_time: Option<f64>,
        modeled_value_change_notifications: Vec<i32>,
        modeled_remove_requests: Vec<i32>,
        value_matched: bool,
        destroy_matched: bool,
        matched: bool,
    }
    let shadows: Vec<ShadowObs> = records
        .iter()
        .filter_map(|r| match &r.event {
            InternalEventKind::ModifierValueSetLifetimeShadow {
                modifier,
                modify_function,
                modify_function_present,
                requested,
                before_life_time,
                legacy_after_life_time,
                legacy_destroy_requested,
                modeled_before_current_life,
                modeled_before_init_life_time,
                modeled_operand,
                modeled_after_current_life,
                modeled_after_init_life_time,
                modeled_after_life_time,
                modeled_value_change_notifications,
                modeled_remove_requests,
                value_matched,
                destroy_matched,
                matched,
                ..
            } if modifier == "M_LifeTrace" => Some(ShadowObs {
                modify_function: modify_function.clone(),
                modify_function_present: *modify_function_present,
                requested: *requested,
                before_life_time: *before_life_time,
                legacy_after_life_time: *legacy_after_life_time,
                legacy_destroy_requested: *legacy_destroy_requested,
                modeled_before_current_life: *modeled_before_current_life,
                modeled_before_init_life_time: *modeled_before_init_life_time,
                modeled_operand: *modeled_operand,
                modeled_after_current_life: *modeled_after_current_life,
                modeled_after_init_life_time: *modeled_after_init_life_time,
                modeled_after_life_time: *modeled_after_life_time,
                modeled_value_change_notifications: modeled_value_change_notifications.clone(),
                modeled_remove_requests: modeled_remove_requests.clone(),
                value_matched: *value_matched,
                destroy_matched: *destroy_matched,
                matched: *matched,
            }),
            _ => None,
        })
        .collect();
    assert_eq!(
        shadows,
        vec![
            ShadowObs {
                modify_function: "Add".to_string(),
                modify_function_present: true,
                requested: 1.0,
                before_life_time: Some(2.0),
                legacy_after_life_time: Some(3.0),
                legacy_destroy_requested: false,
                modeled_before_current_life: 2,
                modeled_before_init_life_time: 2,
                modeled_operand: 1,
                modeled_after_current_life: 3,
                modeled_after_init_life_time: 2,
                modeled_after_life_time: Some(3.0),
                modeled_value_change_notifications: vec![3],
                modeled_remove_requests: vec![],
                value_matched: true,
                destroy_matched: true,
                matched: true,
            },
            ShadowObs {
                modify_function: "Set".to_string(),
                modify_function_present: false,
                requested: -1.0,
                before_life_time: Some(3.0),
                legacy_after_life_time: None,
                legacy_destroy_requested: false,
                modeled_before_current_life: 3,
                modeled_before_init_life_time: 3,
                modeled_operand: -1,
                modeled_after_current_life: -1,
                modeled_after_init_life_time: -1,
                modeled_after_life_time: None,
                modeled_value_change_notifications: vec![3],
                modeled_remove_requests: vec![],
                value_matched: true,
                destroy_matched: true,
                matched: true,
            },
        ]
    );
    assert!(
        records
            .iter()
            .any(|r| matches!(r.event, InternalEventKind::ModifierOnStack { .. })),
        "shadow is additive trace and must not suppress legacy OnStack observation"
    );
}

#[test]
fn test_internal_trace_lifetime_shadow_flags_divergence_and_skips_uncomparable() {
    use crate::internal_trace::InternalEventKind;

    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Owner", 100.0, 1000.0, false));
    let set_life = |name: &str, mfunc: serde_json::Value, value: f64| {
        let mut task = serde_json::json!({
            "$type": "RPG.GameCore.SetModifierValue",
            "ModifierName": {"Value": name},
            "ValueType": "LifeTime",
            "Value": {"FixedValue": {"Value": value}}
        });
        if !mfunc.is_null() {
            task["ModifyFunction"] = mfunc;
        }
        task
    };
    // A JSON null sentinel here means "do not insert ModifyFunction" only when
    // explicitly removed below; the non-string case uses Value::Null directly.
    let mut null_mfunc = set_life("M_NullFn", serde_json::Value::Null, 2.0);
    null_mfunc.as_object_mut().unwrap().insert(
        "ModifyFunction".to_string(),
        serde_json::Value::Null,
    );
    let ability = serde_json::json!({
        "OnStart": [
            {"$type": "RPG.GameCore.AddModifier", "TargetType": {"Alias": "Caster"}, "ModifierName": "M_NoneTrace"},
            {"$type": "RPG.GameCore.AddModifier", "TargetType": {"Alias": "Caster"}, "ModifierName": "M_SetZero"},
            {"$type": "RPG.GameCore.AddModifier", "TargetType": {"Alias": "Caster"}, "ModifierName": "M_AddNeg"},
            {"$type": "RPG.GameCore.AddModifier", "TargetType": {"Alias": "Caster"}, "ModifierName": "M_NullFn"},
            {"$type": "RPG.GameCore.AddModifier", "TargetType": {"Alias": "Caster"}, "ModifierName": "M_Mul"},
            set_life("M_NoneTrace", serde_json::Value::Null, -1.0),
            set_life("M_NoneTrace", serde_json::json!("Add"), 1.0),
            set_life("M_SetZero", serde_json::json!("Set"), 0.0),
            set_life("M_AddNeg", serde_json::json!("Add"), -3.0),
            null_mfunc,
            set_life("M_Mul", serde_json::json!("Mul"), 2.0)
        ],
        "Modifiers": {
            "M_NoneTrace": {"LifeTime": {"FixedValue": {"Value": 2}}},
            "M_SetZero": {"LifeTime": {"FixedValue": {"Value": 2}}},
            "M_AddNeg": {"LifeTime": {"FixedValue": {"Value": 2}}},
            "M_NullFn": {"LifeTime": {"FixedValue": {"Value": 2}}},
            "M_Mul": {"LifeTime": {"FixedValue": {"Value": 2}}}
        }
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_LifeShadowEdge", &ability.to_string())
        .unwrap();
    world.current_av = 4.0;
    world.internal_trace.enable(64);
    let ctx = ExecutionContext::new("Owner", "Ab_LifeShadowEdge");
    world.execute_ability("Ab_LifeShadowEdge", ctx, "OnStart").unwrap();

    let find_mod = |name: &str| {
        world
            .modifier_engine
            .by_uid
            .values()
            .find(|m| m.name == name)
    };
    assert_eq!(find_mod("M_NoneTrace").unwrap().life_time, None, "permanent None ignores Add");
    assert!(find_mod("M_SetZero").is_none(), "LifeTime Set(0) destroys modifier");
    assert!(find_mod("M_AddNeg").is_none(), "LifeTime Add(-3) <= 0 destroys modifier");
    assert_eq!(find_mod("M_NullFn").unwrap().life_time, Some(2.0), "present null still falls back to Set");
    assert_eq!(find_mod("M_Mul").unwrap().life_time, Some(4.0), "LifeTime Mul(2) multiplies 2 -> 4");

    let records = world.internal_trace.records();
    let lifetime_value_sets = records
        .iter()
        .filter(|r| {
            matches!(
                &r.event,
                InternalEventKind::ModifierValueSet { value_type, .. } if value_type == "LifeTime"
            )
        })
        .count();
    assert_eq!(lifetime_value_sets, 6);
    let shadows: Vec<_> = records
        .iter()
        .filter_map(|r| match &r.event {
            InternalEventKind::ModifierValueSetLifetimeShadow {
                modifier,
                modify_function,
                modify_function_present,
                modeled_after_life_time,
                modeled_value_change_notifications,
                modeled_remove_requests,
                value_matched,
                destroy_matched,
                matched,
                ..
            } => Some((
                modifier.clone(),
                modify_function.clone(),
                *modify_function_present,
                *modeled_after_life_time,
                modeled_value_change_notifications.clone(),
                modeled_remove_requests.clone(),
                *value_matched,
                *destroy_matched,
                *matched,
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        shadows,
        vec![
            (
                "M_NoneTrace".to_string(),
                "Set".to_string(),
                false,
                None,
                vec![3],
                vec![],
                true,
                true,
                true,
            ),
            (
                "M_SetZero".to_string(),
                "Set".to_string(),
                true,
                Some(0.0),
                vec![3],
                vec![2],
                true,
                true,
                true,
            ),
            (
                "M_AddNeg".to_string(),
                "Add".to_string(),
                true,
                Some(-1.0),
                vec![3],
                vec![2],
                true,
                true,
                true,
            ),
            (
                "M_Mul".to_string(),
                "Mul".to_string(),
                true,
                Some(4.0),
                vec![3],
                vec![],
                true,
                true,
                true,
            ),
        ]
    );
    // M_NoneTrace's second Add sees before=None (permanent/indefinite blind
    // spot); M_NullFn has a present non-string ModifyFunction. Neither may emit.
    assert_eq!(shadows.iter().filter(|s| s.0 == "M_NoneTrace").count(), 1);
    assert!(!shadows.iter().any(|s| s.0 == "M_NullFn"));
}

#[test]
fn test_elation_points_for_query_honors_override_outside_elation_time() {
    let mut world = BattleWorld::new();
    let mut actor = Entity::new(EntityId(1), "Actor", 100.0, 3000.0, false);
    actor.base_atk = 1000.0;
    world.add_entity(actor);

    world.in_elation_time = false;
    world.elation_points = 5.0;
    world.elation_time_override_points = 20.0;
    assert_eq!(world.elation_points_for_query("Actor", None), 20.0);

    world.elation_time_override_points = 0.0;
    assert_eq!(world.elation_points_for_query("Actor", None), 5.0);
}

#[test]
fn test_turn_insert_action_ticks_turn_end_only_for_off_bar_memosprite() {
    use crate::priority_table::{ActionKind, ActionScheduleCategory};
    use crate::simulator::{ActorSkillSet, TurnSimulator};
    use crate::vm::world::PendingInsertAction;

    let mut sim = TurnSimulator::new();

    let mut master = Entity::new(EntityId(1), "Avatar", 120.0, 3000.0, false);
    master.level = 80;
    master.base_atk = 1000.0;
    sim.add_entity(master, ActorSkillSet::ally("Ab_Noop", "Ab_Noop", ""));

    let mut off_bar_memo = Entity::new(EntityId(2), "OffBarMemo", 0.0, 2000.0, false);
    off_bar_memo.level = 80;
    off_bar_memo.is_memosprite = true;
    off_bar_memo.have_action_delay = false;
    off_bar_memo.master_name = Some("Avatar".to_string());
    sim.add_entity(off_bar_memo, ActorSkillSet::ally("Ab_Noop", "Ab_Noop", ""));

    let mut on_bar_memo = Entity::new(EntityId(3), "OnBarMemo", 100.0, 2000.0, false);
    on_bar_memo.level = 80;
    on_bar_memo.is_memosprite = true;
    on_bar_memo.have_action_delay = true;
    on_bar_memo.master_name = Some("Avatar".to_string());
    sim.add_entity(on_bar_memo, ActorSkillSet::ally("Ab_Noop", "Ab_Noop", ""));

    let mut enemy = Entity::new(EntityId(4), "Enemy", 90.0, 50000.0, true);
    enemy.level = 80;
    sim.add_entity(enemy, ActorSkillSet::enemy(vec!["Ab_Noop".to_string()]));

    let ab_json = r#"{
        "OnStart": [],
        "Modifiers": {
            "M_TurnEnd2": {
                "Stacking": "Replace",
                "LifeTime": {"FixedValue": {"Value": 2}},
                "LifeStepMoment": "TurnEnd"
            }
        }
    }"#;
    sim.world
        .bundle_mut()
        .load_ability_json("Ab_Noop", ab_json)
        .unwrap();

    let init_ctx = ExecutionContext::new("Avatar", "Ab_Noop");
    for owner in ["OffBarMemo", "OnBarMemo", "Avatar"] {
        sim.world
            .add_modifier_with_lifecycle(
                owner,
                "M_TurnEnd2",
                "Ab_Noop",
                Some(2.0),
                None,
                None,
                false,
                None,
                false,
                FxHashMap::default(),
                FxHashMap::default(),
                false,
                &init_ctx,
            )
            .unwrap();
    }

    let mod_life = |s: &TurnSimulator, owner: &str| -> Option<f64> {
        s.world
            .modifier_engine
            .get_owner_modifier_uids(owner, Some("M_TurnEnd2"))
            .into_iter()
            .next()
            .and_then(|uid| s.world.modifier_engine.get_modifier(uid))
            .and_then(|m| m.life_time)
    };

    let push_insert = |s: &mut TurnSimulator, actor_id: &str, ov: Option<(String, String)>| {
        s.world.enqueue_insert_action(PendingInsertAction {
            actor_id: actor_id.to_string(),
            name: format!("Ins_{actor_id}"),
            action_kind: ActionKind::Basic,
            category: ActionScheduleCategory::ImmediateExtraTurn,
            target_ids: vec!["Enemy".to_string()],
            custom_tags: Vec::new(),
            active_predicate: None,
            on_insert_abort: None,
            pred_ctx: ExecutionContext::new(actor_id, ""),
            abort_on_wave_clear: true,
            emit_insert_events: true,
            can_insert_ultra_skill: false,
            override_ability: ov,
            abort_behavior_flags: Vec::new(),
            dynamic_values: FxHashMap::default(),
            custom_strings: FxHashMap::default(),
        });
    };

    assert_eq!(mod_life(&sim, "OffBarMemo"), Some(2.0));
    assert_eq!(mod_life(&sim, "OnBarMemo"), Some(2.0));
    assert_eq!(mod_life(&sim, "Avatar"), Some(2.0));

    // No-override insert actions: only off-bar memosprite ticks TurnEnd.
    push_insert(&mut sim, "OffBarMemo", None);
    sim.drain_scheduler().unwrap();
    push_insert(&mut sim, "OnBarMemo", None);
    sim.drain_scheduler().unwrap();
    push_insert(&mut sim, "Avatar", None);
    sim.drain_scheduler().unwrap();

    assert_eq!(mod_life(&sim, "OffBarMemo"), Some(1.0));
    assert_eq!(mod_life(&sim, "OnBarMemo"), Some(2.0));
    assert_eq!(mod_life(&sim, "Avatar"), Some(2.0));

    // Override-ability insert action on off-bar memosprite must NOT tick TurnEnd.
    push_insert(
        &mut sim,
        "OffBarMemo",
        Some(("Ab_Noop".to_string(), "FollowUp".to_string())),
    );
    sim.drain_scheduler().unwrap();
    assert_eq!(mod_life(&sim, "OffBarMemo"), Some(1.0));

    // Second no-override insert action expires the off-bar memosprite's modifier.
    push_insert(&mut sim, "OffBarMemo", None);
    sim.drain_scheduler().unwrap();
    assert_eq!(mod_life(&sim, "OffBarMemo"), None);
}

#[test]
fn test_abyss_turn_countdown_event_initial_150av_and_cycle_reset() {
    use crate::simulator::{ActorSkillSet, TurnSimulator};
    use crate::stage::director::WaveSpec;

    let mut sim = TurnSimulator::new();

    let mut ally = Entity::new(EntityId(1), "Ally", 120.0, 3000.0, false);
    ally.level = 80;
    sim.add_entity(ally, ActorSkillSet::ally("Ab_Noop", "Ab_Noop", ""));

    let mut cd = Entity::new(EntityId(2), "BattleEvent_30150", 100.0, 1000.0, false);
    cd.distance_remaining = 15000.0;
    cd.is_countdown = true;
    cd.is_battle_event = true;
    cd.is_unselectable = true;
    cd.battle_event_sub_type = "AbyssTurnCountDownEvent".to_string();
    sim.add_entity(cd, ActorSkillSet::default());

    let mut mob1 = Entity::new(EntityId(3), "Wave1_Mob", 90.0, 1000.0, true);
    mob1.level = 80;
    sim.add_entity(mob1, ActorSkillSet::enemy(vec![]));

    let mut mob2 = Entity::new(EntityId(4), "Wave2_Mob", 90.0, 1000.0, true);
    mob2.level = 80;
    sim.add_wave(WaveSpec {
        wave_index: 2,
        is_moc: true,
        enemies: vec![(mob2, ActorSkillSet::enemy(vec![]))],
        ..WaveSpec::default()
    });

    // Initial runway is 15000 (150 AV at Speed 100).
    let init_dist = sim
        .world
        .get_entity("BattleEvent_30150")
        .unwrap()
        .distance_remaining;
    assert!((init_dist - 15000.0).abs() < 1e-6);

    // Completing its turn resets runway to 10000 (100 AV cycle cadence).
    sim.end_current_turn("BattleEvent_30150").unwrap();
    let after_turn_dist = sim
        .world
        .get_entity("BattleEvent_30150")
        .unwrap()
        .distance_remaining;
    assert!((after_turn_dist - 10000.0).abs() < 1e-6);

    // MoC wave transition resets AbyssTurnCountDownEvent back to 15000 (150 AV),
    // while regular units reset to 10000.
    sim.world.get_entity_mut("Wave1_Mob").unwrap().current_hp = 0.0;
    sim.transition_to_next_wave().unwrap();
    let after_wave_cd = sim
        .world
        .get_entity("BattleEvent_30150")
        .unwrap()
        .distance_remaining;
    let after_wave_ally = sim.world.get_entity("Ally").unwrap().distance_remaining;
    assert!((after_wave_cd - 15000.0).abs() < 1e-6);
    assert!((after_wave_ally - 10000.0).abs() < 1e-6);
}

#[test]
fn test_physical_break_bleed_dot_populates_max_cap_and_deals_damage() {
    let mut world = BattleWorld::new();
    world.crit_mode = CritMode::Never;

    let mut breaker = Entity::new(EntityId(1), "Breaker", 120.0, 3000.0, false);
    breaker.level = 80;
    breaker.base_atk = 1000.0;
    breaker.element = "Physical".to_string();
    world.add_entity(breaker);

    let mut boss = Entity::new(EntityId(2), "Boss", 100.0, 1_000_000.0, true);
    boss.level = 90;
    boss.max_toughness = 120.0;
    boss.current_toughness = 30.0;
    boss.weaknesses = vec!["Physical".to_string()];
    world.add_entity(boss);

    let bleed_json = r#"{
        "LifeStepMoment": "ModifierPhase1End",
        "Stacking": "ReplaceByCaster",
        "_CallbackList": [
            {
                "Event": "OnCreate",
                "CallbackConfig": [
                    {
                        "$type": "RPG.GameCore.SetDynamicValueByProperty",
                        "DynamicKey": "MDF_TargetMaxHP",
                        "ReadTargetType": { "Alias": "ModifierOwnerEntity" },
                        "Value": "MaxHP"
                    },
                    {
                        "$type": "RPG.GameCore.SetDynamicValue",
                        "DynamicKey": { "Value": "MDF_DamageValue" },
                        "Value": {
                            "IsDynamic": true,
                            "PostfixExpr": {
                                "DynamicHashes": [518695521, -472632166],
                                "FixedValues": [],
                                "OpCodes": "AQABAQQR"
                            }
                        }
                    },
                    {
                        "$type": "RPG.GameCore.PredicateTaskList",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByCompareDynamicValue",
                            "CompareType": "Greater",
                            "DynamicKey": { "Value": "MDF_DamageValue" },
                            "CompareValue": {
                                "IsDynamic": true,
                                "PostfixExpr": {
                                    "DynamicHashes": [1008130519],
                                    "FixedValues": [],
                                    "OpCodes": "AQAR"
                                }
                            }
                        },
                        "SuccessTaskList": [
                            {
                                "$type": "RPG.GameCore.SetDynamicValue",
                                "DynamicKey": { "Value": "MDF_DamageValue" },
                                "Value": {
                                    "IsDynamic": true,
                                    "PostfixExpr": {
                                        "DynamicHashes": [1008130519],
                                        "FixedValues": [],
                                        "OpCodes": "AQAR"
                                    }
                                }
                            }
                        ]
                    }
                ]
            },
            {
                "Event": "OnPhase1",
                "CallbackConfig": [
                    {
                        "$type": "RPG.GameCore.DamageByAttackProperty",
                        "TargetType": { "Alias": "ModifierOwnerEntity" },
                        "AttackProperty": {
                            "AttackType": "DOT",
                            "DamageType": { "DamageType": "Physical" },
                            "FinalFormulaType": "ByPureDamage",
                            "DamageValue": {
                                "IsDynamic": true,
                                "PostfixExpr": {
                                    "DynamicHashes": [286452074],
                                    "FixedValues": [],
                                    "OpCodes": "AQAR"
                                }
                            }
                        }
                    }
                ]
            }
        ]
    }"#;
    world
        .bundle_mut()
        .load_global_modifier_json("MCommon_Element_Bleed", bleed_json)
        .unwrap();

    let break_ab = r#"{
        "OnStart": [
            {
                "$type": "RPG.GameCore.DamageByAttackProperty",
                "TargetType": { "Alias": "AbilityTargetEntity" },
                "AttackProperty": {
                    "DamageType": "Physical",
                    "DamageProperty": "Attack",
                    "DamagePercentage": { "FixedValue": { "Value": 1.0 } },
                    "StanceValue": { "FixedValue": { "Value": 40.0 } }
                }
            }
        ]
    }"#;
    world
        .bundle_mut()
        .load_ability_json("Ab_PhysBreak", break_ab)
        .unwrap();

    let mut ctx = ExecutionContext::new("Breaker", "Ab_PhysBreak");
    ctx.ability_target_ids = vec!["Boss".to_string()];
    ctx.current_skill_type = "Skill".to_string();
    world.execute_ability("Ab_PhysBreak", ctx, "OnStart").unwrap();

    let bleed_uid = world
        .modifier_engine
        .get_owner_modifier_uids("Boss", Some("MCommon_Element_Bleed"))
        .into_iter()
        .next()
        .expect("MCommon_Element_Bleed should be applied on Physical break");
    let bleed = world.modifier_engine.get_modifier(bleed_uid).unwrap();
    let expected_cap =
        2.0 * crate::damage::avatar_break_base_damage(80) * (0.5 + 120.0 / 120.0);
    assert!((bleed.dynamic_values[&dotnet_hash("MDF_EliteRatio")] - 0.07).abs() < 1e-9);
    assert!((bleed.dynamic_values[&dotnet_hash("MDF_CommonRatio")] - 0.16).abs() < 1e-9);
    let max_cap = bleed.dynamic_values[&dotnet_hash("MDF_DamageMax")];
    assert!(max_cap > 0.0);
    assert!(
        (max_cap - expected_cap).abs() < 1e-6,
        "expected MDF_DamageMax={expected_cap}, got {max_cap}"
    );

    let hp_before = world.get_entity("Boss").unwrap().current_hp;
    let mut p1_ctx = ExecutionContext::new("Boss", "");
    p1_ctx.param_entity_id = Some("Boss".to_string());
    world
        .dispatch_event("OnPhase1", Some("Boss"), &mut p1_ctx)
        .unwrap();
    let hp_after = world.get_entity("Boss").unwrap().current_hp;
    let dot_dmg = hp_before - hp_after;
    let expected_dot = expected_cap * ((80.0 * 10.0 + 200.0) / ((80.0 * 10.0 + 200.0) + (90.0 * 10.0 + 200.0)));
    assert!(dot_dmg > 0.0, "Bleed DoT should deal non-zero damage");
    assert!(
        (dot_dmg - expected_dot).abs() < 1e-6,
        "expected capped Bleed DoT={expected_dot}, got {dot_dmg}"
    );
}

#[test]
fn test_set_entity_dynamic_propagates_derived_insert_counts() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Actor", 100.0, 1000.0, false));
    world.add_entity(Entity::new(EntityId(2), "Other", 100.0, 1000.0, false));
    world.entity_dynamics.insert_str("Actor", 919869332, 2.0);
    world.entity_dynamics.insert_str("Actor", -2132577860, 2.0);
    world.entity_dynamics.insert_str("Actor", -801861873, 3.0);
    world.entity_dynamics.insert_str("Actor", 949335869, 3.0);

    world.set_entity_dynamic_and_notify("Actor", 1373901656, 6.0).unwrap();
    world.set_entity_dynamic_and_notify("Actor", 1976184479, 12.0).unwrap();
    assert_eq!(world.entity_dynamics.get_str("Actor", -2132577860), Some(8.0));
    assert_eq!(world.entity_dynamics.get_str("Actor", 949335869), Some(15.0));

    world.set_entity_dynamic_and_notify("Actor", 1373901656, 0.0).unwrap();
    world.set_entity_dynamic_and_notify("Actor", 1976184479, 0.0).unwrap();
    assert_eq!(world.entity_dynamics.get_str("Actor", -2132577860), Some(2.0));
    assert_eq!(world.entity_dynamics.get_str("Actor", 949335869), Some(3.0));

    // Entities without the derived hash declared must not gain spurious derived entries.
    world.set_entity_dynamic_and_notify("Other", 1373901656, 6.0).unwrap();
    assert_eq!(world.entity_dynamics.get_str("Other", -2132577860), None);
}

#[test]
fn test_set_modifier_value_official_count_mul_empty_name_and_onstack_version_guard() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Ally1", 100.0, 1000.0, false));
    world.add_entity(Entity::new(EntityId(2), "Ally2", 100.0, 1000.0, false));
    world.sync_views_fast();

    let ab = serde_json::json!({
        "Name": "Ab_OfficialSetMod",
        "Modifiers": {
            "M_DropZero": {
                "Stacking": "Stack",
                "Count": { "FixedValue": { "Value": 2 } },
                "MaxLayer": { "FixedValue": { "Value": 10 } }
            },
            "M_KeepZero": {
                "Stacking": "Stack",
                "BehaviorFlagList": ["RetainCountZero"],
                "Count": { "FixedValue": { "Value": 2 } },
                "MaxLayer": { "FixedValue": { "Value": 10 } }
            },
            "M_EmptyNameMulti": {
                "Stacking": "Stack",
                "Count": { "FixedValue": { "Value": 1 } },
                "MaxLayer": { "FixedValue": { "Value": 10 } },
                "_CallbackList": [
                    {
                        "Event": "OnAdded",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.SetModifierValue",
                                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "AllLightTeam" },
                                "ValueType": "Layer",
                                "ModifyFunction": "Add",
                                "Value": { "FixedValue": { "Value": 1 } }
                            }
                        ]
                    }
                ]
            },
            "M_ReentrantStack": {
                "Stacking": "Stack",
                "Count": { "FixedValue": { "Value": 1 } },
                "MaxLayer": { "FixedValue": { "Value": 5 } },
                "_CallbackList": [
                    {
                        "Event": "OnStack",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.PredicateTaskList",
                                "Predicate": {
                                    "$type": "RPG.GameCore.ByCompareModifierValue",
                                    "ModifierName": "M_ReentrantStack",
                                    "ValueType": "Layer",
                                    "CompareType": "Less",
                                    "CompareValue": { "FixedValue": { "Value": 2 } }
                                },
                                "SuccessTaskList": [
                                    {
                                        "$type": "RPG.GameCore.AddModifier",
                                        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity" },
                                        "ModifierName": { "Value": "M_ReentrantStack" }
                                    }
                                ]
                            }
                        ]
                    }
                ]
            }
        }
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_OfficialSetMod", &ab.to_string())
        .unwrap();

    let mut ctx = ExecutionContext::new("Ally1", "Ab_OfficialSetMod");
    for m in ["M_DropZero", "M_KeepZero", "M_EmptyNameMulti", "M_ReentrantStack"] {
        let task = serde_json::json!({
            "$type": "RPG.GameCore.AddModifier",
            "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
            "ModifierName": { "Value": m }
        });
        world.execute_task(&task, &mut ctx).unwrap();
    }

    // Mul doubles layer 2 -> 4 on M_KeepZero.
    let mul_task = serde_json::json!({
        "$type": "RPG.GameCore.SetModifierValue",
        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
        "ModifierName": { "Value": "M_KeepZero" },
        "ValueType": "Layer",
        "ModifyFunction": "Mul",
        "Value": { "FixedValue": { "Value": 2 } }
    });
    world.execute_task(&mul_task, &mut ctx).unwrap();
    let keep_uid = world
        .modifier_engine
        .get_owner_modifier_uids("Ally1", Some("M_KeepZero"))[0];
    assert_eq!(world.modifier_engine.get_modifier(keep_uid).unwrap().layer, 4);

    // Layer Set(0) leaves modifier alive at layer=0 (official `Layer = 1` does not
    // trigger `Destroy(CountZero = 9)`, matching `MCommon_FastAction` GT).
    let set_zero_task = serde_json::json!({
        "$type": "RPG.GameCore.SetModifierValue",
        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
        "ModifierName": { "Value": "M_DropZero" },
        "ValueType": "Layer",
        "ModifyFunction": "Set",
        "Value": { "FixedValue": { "Value": 0 } }
    });
    world.execute_task(&set_zero_task, &mut ctx).unwrap();
    let drop_uid = world
        .modifier_engine
        .get_owner_modifier_uids("Ally1", Some("M_DropZero"))[0];
    assert_eq!(world.modifier_engine.get_modifier(drop_uid).unwrap().layer, 0);
    assert_eq!(world.modifier_engine.get_modifier(drop_uid).unwrap().count, 2);

    // Count Set(0) destroys modifier without RetainCountZero, keeps one with RetainCountZero.
    for m in ["M_DropZero", "M_KeepZero"] {
        let zero_task = serde_json::json!({
            "$type": "RPG.GameCore.SetModifierValue",
            "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
            "ModifierName": { "Value": m },
            "ValueType": "Count",
            "ModifyFunction": "Set",
            "Value": { "FixedValue": { "Value": 0 } }
        });
        world.execute_task(&zero_task, &mut ctx).unwrap();
    }
    assert!(world
        .modifier_engine
        .get_owner_modifier_uids("Ally1", Some("M_DropZero"))
        .is_empty());
    assert_eq!(world.modifier_engine.get_modifier(keep_uid).unwrap().count, 0);

    // Empty ModifierName with AllLightTeam (2 entities) only adds +1 once (1 -> 2, not 3).
    let empty_uid = world
        .modifier_engine
        .get_owner_modifier_uids("Ally1", Some("M_EmptyNameMulti"))[0];
    assert_eq!(world.modifier_engine.get_modifier(empty_uid).unwrap().layer, 2);

    // Nested OnStack re-entrancy restores version guard counters to 0 after unwinding.
    let reent_uid = world
        .modifier_engine
        .get_owner_modifier_uids("Ally1", Some("M_ReentrantStack"))[0];
    let reent = world.modifier_engine.get_modifier(reent_uid).unwrap();
    assert_eq!(reent.layer, 2);
    assert_eq!(reent.on_stack_version_cur, 0);
    assert_eq!(reent.on_stack_version_max, 0);
}

#[test]
fn test_self_destroyed_modifier_dynamic_values_readable_in_same_callback() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Owner", 100.0, 1000.0, false));
    world.sync_views_fast();

    let ab = serde_json::json!({
        "Name": "Ab_SelfDestroyDyn",
        "Modifiers": {
            "M_SelfDest": {
                "DynamicValues": {
                    "Floats": {
                        "MDF_Saved": { "ReadInfo": { "Type": "None", "Index": 0 } }
                    }
                },
                "_CallbackList": [
                    {
                        "Event": "OnTurnEnd",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.SetDynamicValue",
                                "DynamicKey": { "Value": "MDF_Saved" },
                                "Value": { "FixedValue": { "Value": 42.0 } }
                            },
                            {
                                "$type": "RPG.GameCore.RemoveModifier",
                                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity" },
                                "ModifierName": "M_SelfDest"
                            },
                            {
                                "$type": "RPG.GameCore.SetDynamicValue",
                                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                                "DynamicKey": { "Value": "Out_Copied" },
                                "Value": {
                                    "IsDynamic": true,
                                    "PostfixExpr": {
                                        "OpCodes": "AQAR",
                                        "FixedValues": [],
                                        "DynamicHashes": [dotnet_hash("MDF_Saved")]
                                    }
                                }
                            }
                        ]
                    }
                ]
            }
        }
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_SelfDestroyDyn", &ab.to_string())
        .unwrap();

    let mut ctx = ExecutionContext::new("Owner", "Ab_SelfDestroyDyn");
    let add = serde_json::json!({
        "$type": "RPG.GameCore.AddModifier",
        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
        "ModifierName": { "Value": "M_SelfDest" }
    });
    world.execute_task(&add, &mut ctx).unwrap();

    let mut te_ctx = ExecutionContext::new("Owner", "");
    te_ctx.param_entity_id = Some("Owner".to_string());
    world.process_on_level_turn_end("Owner", &mut te_ctx).unwrap();

    assert!(world
        .modifier_engine
        .get_owner_modifier_uids("Owner", Some("M_SelfDest"))
        .is_empty());
    assert_eq!(
        world
            .entity_dynamics
            .get_str("Owner", dotnet_hash("Out_Copied")),
        Some(42.0)
    );
    assert!(world.modifier_engine.destroyed_dyn_cache.is_empty());
}

#[test]
fn test_process_on_level_turn_end_per_modifier_order_and_dead_unstage_gate() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Actor", 100.0, 1000.0, false));
    world.sync_views_fast();

    let ab = serde_json::json!({
        "Name": "Ab_SingleLoopTurnEnd",
        "Modifiers": {
            "M_FirstExpiring": {
                "LifeTime": { "FixedValue": { "Value": 1 } },
                "_CallbackList": [
                    {
                        "Event": "OnDestroy",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                                "Key": { "Value": "Seq" },
                                "AddValue": { "FixedValue": { "Value": 1 } }
                            },
                            {
                                "$type": "RPG.GameCore.SetDynamicValue",
                                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                                "DynamicKey": { "Value": "A_Destroy_At" },
                                "Value": {
                                    "IsDynamic": true,
                                    "PostfixExpr": {
                                        "OpCodes": "AQAR",
                                        "FixedValues": [],
                                        "DynamicHashes": [dotnet_hash("Seq")]
                                    }
                                }
                            }
                        ]
                    },
                    {
                        "Event": "OnTurnEnd",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.SetDynamicValue",
                                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                                "DynamicKey": { "Value": "A_TurnEnd_Ran" },
                                "Value": { "FixedValue": { "Value": 1.0 } }
                            }
                        ]
                    }
                ]
            },
            "M_SecondAlive": {
                "LifeTime": { "FixedValue": { "Value": 2 } },
                "_CallbackList": [
                    {
                        "Event": "OnTurnEnd",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                                "Key": { "Value": "Seq" },
                                "AddValue": { "FixedValue": { "Value": 1 } }
                            },
                            {
                                "$type": "RPG.GameCore.SetDynamicValue",
                                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                                "DynamicKey": { "Value": "B_TurnEnd_At" },
                                "Value": {
                                    "IsDynamic": true,
                                    "PostfixExpr": {
                                        "OpCodes": "AQAR",
                                        "FixedValues": [],
                                        "DynamicHashes": [dotnet_hash("Seq")]
                                    }
                                }
                            }
                        ]
                    }
                ]
            },
            "M_KeepDead": {
                "LifeTime": { "FixedValue": { "Value": 2 } }
            }
        }
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_SingleLoopTurnEnd", &ab.to_string())
        .unwrap();

    let mut ctx = ExecutionContext::new("Actor", "Ab_SingleLoopTurnEnd");
    for m in ["M_FirstExpiring", "M_SecondAlive", "M_KeepDead"] {
        let add = serde_json::json!({
            "$type": "RPG.GameCore.AddModifier",
            "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
            "ModifierName": { "Value": m }
        });
        world.execute_task(&add, &mut ctx).unwrap();
    }
    let keep_uid = world
        .modifier_engine
        .get_owner_modifier_uids("Actor", Some("M_KeepDead"))[0];
    world
        .modifier_engine
        .by_uid
        .get_mut(&keep_uid)
        .unwrap()
        .keep_active_when_unstage = true;

    let mut te_ctx = ExecutionContext::new("Actor", "");
    te_ctx.param_entity_id = Some("Actor".to_string());
    world.process_on_level_turn_end("Actor", &mut te_ctx).unwrap();

    // A expired & destroyed before B's OnTurnEnd, and A's own OnTurnEnd did not run.
    assert_eq!(world.entity_dynamics.get_str("Actor", dotnet_hash("A_Destroy_At")), Some(1.0));
    assert_eq!(world.entity_dynamics.get_str("Actor", dotnet_hash("B_TurnEnd_At")), Some(2.0));
    assert_eq!(world.entity_dynamics.get_str("Actor", dotnet_hash("A_TurnEnd_Ran")), None);

    // When entity is dead, only keep_active_when_unstage modifiers tick (B stays at 1, KeepDead expires 1->0).
    world.get_entity_mut("Actor").unwrap().current_hp = 0.0;
    world.process_on_level_turn_end("Actor", &mut te_ctx).unwrap();
    let b_uid = world
        .modifier_engine
        .get_owner_modifier_uids("Actor", Some("M_SecondAlive"))[0];
    assert_eq!(world.modifier_engine.get_modifier(b_uid).unwrap().life_time, Some(1.0));
    assert!(world
        .modifier_engine
        .get_owner_modifier_uids("Actor", Some("M_KeepDead"))
        .is_empty());
}

#[test]
fn test_jingyuan_exrank01_turn_insert_and_enhance_passive_buff_chain() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "JingYuan", 99.0, 3000.0, false));
    world.add_entity(Entity::new(EntityId(2), "Boss", 100.0, 10000.0, true));
    world.sync_views_fast();

    // Base Skill02/Skill03 insert counts and derived ReadInfo=None totals.
    world.entity_dynamics.insert_str("JingYuan", 919869332, 2.0);
    world.entity_dynamics.insert_str("JingYuan", -2132577860, 2.0);
    world.entity_dynamics.insert_str("JingYuan", -801861873, 3.0);
    world.entity_dynamics.insert_str("JingYuan", 949335869, 3.0);

    let ab_exrank = serde_json::json!({
        "Name": "Avatar_JingYuan_00_ExRank01",
        "OnStart": [
            {
                "$type": "RPG.GameCore.AddModifier",
                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                "ModifierName": { "Value": "MAvatar_JingYuan_00_EnhancedState" }
            },
            {
                "$type": "RPG.GameCore.TurnInsertAbility",
                "AbilityName": { "Value": "Avatar_JingYuan_00_ExRank01_Insert_SelectTarget" },
                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                "AbilityTarget": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                "InsertAbilityPriority": "AvatarBuffSelf"
            }
        ],
        "Modifiers": {
            "MAvatar_JingYuan_00_EnhancedState": {},
            "MAvatar_ExRank01_JingYuan_00_InsertCheck": {},
            "MAvatar_JingYuan_00_ExRank01_EnhancePassive_Buff": {
                "Stacking": "ReplaceByCaster",
                "_CallbackList": [
                    {
                        "Event": "OnStack",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.SetDynamicValue",
                                "DynamicKey": { "Value": "SkillP02_SkillAddInsertCount" },
                                "Value": { "IsDynamic": false, "FixedValue": { "Value": 6.0 } }
                            },
                            {
                                "$type": "RPG.GameCore.SetDynamicValue",
                                "DynamicKey": { "Value": "SkillP02_UltraAddInsertCount" },
                                "Value": { "IsDynamic": false, "FixedValue": { "Value": 12.0 } }
                            },
                            {
                                "$type": "RPG.GameCore.StackProperty",
                                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                                "Property": "AllDamageTypeAddedRatio",
                                "PropertyValue": { "IsDynamic": false, "FixedValue": { "Value": 2.4 } }
                            }
                        ]
                    },
                    {
                        "Event": "OnDestroy",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.SetDynamicValue",
                                "DynamicKey": { "Value": "SkillP02_SkillAddInsertCount" },
                                "Value": { "IsDynamic": false, "FixedValue": { "Value": 0.0 } }
                            },
                            {
                                "$type": "RPG.GameCore.SetDynamicValue",
                                "DynamicKey": { "Value": "SkillP02_UltraAddInsertCount" },
                                "Value": { "IsDynamic": false, "FixedValue": { "Value": 0.0 } }
                            }
                        ]
                    }
                ]
            }
        }
    });
    let ab_select = serde_json::json!({
        "Name": "Avatar_JingYuan_00_ExRank01_Insert_SelectTarget",
        "OnStart": [
            {
                "$type": "RPG.GameCore.PredicateTaskList",
                "Predicate": {
                    "$type": "RPG.GameCore.ByHaveEnemyAlive",
                    "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" }
                },
                "SuccessTaskList": [
                    {
                        "$type": "RPG.GameCore.AddModifier",
                        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                        "ModifierName": { "Value": "MAvatar_JingYuan_00_ExRank01_EnhancePassive_Buff" }
                    }
                ],
                "FailedTaskList": [
                    {
                        "$type": "RPG.GameCore.AddModifier",
                        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                        "ModifierName": { "Value": "MAvatar_ExRank01_JingYuan_00_InsertCheck" }
                    }
                ]
            }
        ]
    });

    world
        .bundle_mut()
        .load_ability_json("Avatar_JingYuan_00_ExRank01", &ab_exrank.to_string())
        .unwrap();
    world
        .bundle_mut()
        .load_ability_json(
            "Avatar_JingYuan_00_ExRank01_Insert_SelectTarget",
            &ab_select.to_string(),
        )
        .unwrap();

    // 1. Passive OnStart adds EnhancedState and stages TurnInsertAbility.
    let ctx = ExecutionContext::new("JingYuan", "Avatar_JingYuan_00_ExRank01");
    world
        .execute_ability("Avatar_JingYuan_00_ExRank01", ctx, "OnStart")
        .unwrap();
    assert!(!world
        .modifier_engine
        .get_owner_modifier_uids("JingYuan", Some("MAvatar_JingYuan_00_EnhancedState"))
        .is_empty());
    assert_eq!(world.scheduler.staging_intents.len(), 1);
    assert_eq!(
        world.scheduler.staging_intents[0].name,
        "Avatar_JingYuan_00_ExRank01_Insert_SelectTarget"
    );

    // 2. Executing the inserted ability with an enemy alive applies EnhancePassive_Buff,
    //    propagates derived Skill/Ult insert counts, and grants +2.4 AllDamageTypeAddedRatio.
    let insert_ctx = ExecutionContext::new(
        "JingYuan",
        "Avatar_JingYuan_00_ExRank01_Insert_SelectTarget",
    );
    world
        .execute_ability(
            "Avatar_JingYuan_00_ExRank01_Insert_SelectTarget",
            insert_ctx,
            "OnStart",
        )
        .unwrap();
    assert!(!world
        .modifier_engine
        .get_owner_modifier_uids("JingYuan", Some("MAvatar_JingYuan_00_ExRank01_EnhancePassive_Buff"))
        .is_empty());
    assert_eq!(world.entity_dynamics.get_str("JingYuan", -2132577860), Some(8.0));
    assert_eq!(world.entity_dynamics.get_str("JingYuan", 949335869), Some(15.0));
    let dmg_bonus = world.calculate_entity_stat("JingYuan", StatType::DmgBoost, false, None);
    assert!((dmg_bonus - 2.4).abs() < 1e-6, "expected +2.4 AllDamageTypeAddedRatio, got {dmg_bonus}");

    // 3. Removing EnhancePassive_Buff fires OnDestroy and restores derived insert counts to base.
    let remove_task = serde_json::json!({
        "$type": "RPG.GameCore.RemoveModifier",
        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
        "ModifierName": "MAvatar_JingYuan_00_ExRank01_EnhancePassive_Buff"
    });
    let mut rctx = ExecutionContext::new("JingYuan", "Avatar_JingYuan_00_ExRank01");
    world.execute_task(&remove_task, &mut rctx).unwrap();
    assert_eq!(world.entity_dynamics.get_str("JingYuan", -2132577860), Some(2.0));
    assert_eq!(world.entity_dynamics.get_str("JingYuan", 949335869), Some(3.0));
}

#[test]
fn test_add_modifier_replace_refreshes_count_for_set_modifier_value() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Owner", 100.0, 1000.0, false));
    let ability = serde_json::json!({
        "Name": "Ab_ReplaceCount",
        "OnStart": [
            {
                "$type": "RPG.GameCore.AddModifier",
                "TargetType": { "Alias": "Caster" },
                "ModifierName": { "Value": "M_CountReplace" },
                "Count": { "IsDynamic": false, "FixedValue": { "Value": 3 } }
            },
            {
                "$type": "RPG.GameCore.SetModifierValue",
                "ModifierName": { "Value": "M_CountReplace" },
                "ValueType": "Count",
                "ModifyFunction": "Add"
            },
            {
                "$type": "RPG.GameCore.AddModifier",
                "TargetType": { "Alias": "Caster" },
                "ModifierName": { "Value": "M_CountReplace" },
                "Count": { "IsDynamic": false, "FixedValue": { "Value": 5 } }
            },
            {
                "$type": "RPG.GameCore.SetModifierValue",
                "ModifierName": { "Value": "M_CountReplace" },
                "ValueType": "Count",
                "ModifyFunction": "Add"
            },
            {
                "$type": "RPG.GameCore.SetModifierValue",
                "ModifierName": { "Value": "M_CountReplace" },
                "ValueType": "Count",
                "ModifyFunction": "Add"
            }
        ],
        "Modifiers": {
            "M_CountReplace": {
                "Stacking": "Replace"
            }
        }
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_ReplaceCount", &ability.to_string())
        .unwrap();

    let ctx = ExecutionContext::new("Owner", "Ab_ReplaceCount");
    world.execute_ability("Ab_ReplaceCount", ctx, "OnStart").unwrap();

    let uids = world
        .modifier_engine
        .get_owner_modifier_uids("Owner", Some("M_CountReplace"));
    assert_eq!(uids.len(), 1, "refreshed modifier should stay alive");
    let m = world.modifier_engine.get_modifier(uids[0]).unwrap();
    assert_eq!(m.count, 3);
    assert_eq!(m.layer, 3);
}

#[test]
fn test_set_modifier_value_omitted_value_type_defaults_to_count_and_fast_action_turns() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "Owner", 100.0, 1000.0, false));
    let ability = serde_json::json!({
        "Name": "Ab_OmittedValueType",
        "Modifiers": {
            "M_SetZeroDrop": {
                "Stacking": "Replace"
            },
            "M_SetZeroKeep": {
                "BehaviorFlagList": ["RetainCountZero"],
                "Stacking": "Replace"
            },
            "M_AddZeroDrop": {
                "Stacking": "Replace"
            },
            "M_AddZeroKeep": {
                "BehaviorFlagList": ["RetainCountZero"],
                "Stacking": "Replace"
            },
            "M_FastActionTurns": {
                "Count": 1,
                "Stacking": "Replace",
                "DynamicValues": {
                    "Floats": {
                        "-1040746489": { "ReadInfo": { "Type": "None", "Index": 0 } },
                        "959953854": { "ReadInfo": { "Type": "None", "Index": 0 } }
                    }
                }
            }
        }
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_OmittedValueType", &ability.to_string())
        .unwrap();

    let mut ctx = ExecutionContext::new("Owner", "Ab_OmittedValueType");
    for m in [
        "M_SetZeroDrop",
        "M_SetZeroKeep",
        "M_AddZeroDrop",
        "M_AddZeroKeep",
        "M_FastActionTurns",
    ] {
        let add = serde_json::json!({
            "$type": "RPG.GameCore.AddModifier",
            "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
            "ModifierName": { "Value": m }
        });
        world.execute_task(&add, &mut ctx).unwrap();
    }

    // 4.8.0 runtime probe confirmed omitted ValueType defaults to Count(0):
    // Set(0) destroys without RetainCountZero and keeps alive at count=0 with it.
    for m in ["M_SetZeroDrop", "M_SetZeroKeep"] {
        let set_zero = serde_json::json!({
            "$type": "RPG.GameCore.SetModifierValue",
            "ModifierName": { "Value": m },
            "Value": { "FixedValue": { "Value": 0 } }
        });
        world.execute_task(&set_zero, &mut ctx).unwrap();
    }
    assert!(
        world
            .modifier_engine
            .get_owner_modifier_uids("Owner", Some("M_SetZeroDrop"))
            .is_empty(),
        "omitted ValueType (Count) Set(0) should destroy modifier without RetainCountZero"
    );
    let set_keep_uids = world
        .modifier_engine
        .get_owner_modifier_uids("Owner", Some("M_SetZeroKeep"));
    assert_eq!(set_keep_uids.len(), 1, "RetainCountZero should keep modifier alive at count=0");
    assert_eq!(world.modifier_engine.get_modifier(set_keep_uids[0]).unwrap().count, 0);

    // Omitted ValueType (Count) + ModifyFunction=Add + omitted Value (-1) reaching 0
    // destroys without RetainCountZero and keeps alive at count=0 with RetainCountZero.
    for m in ["M_AddZeroDrop", "M_AddZeroKeep"] {
        let add_dec = serde_json::json!({
            "$type": "RPG.GameCore.SetModifierValue",
            "ModifierName": { "Value": m },
            "ModifyFunction": "Add"
        });
        world.execute_task(&add_dec, &mut ctx).unwrap();
    }
    assert!(
        world
            .modifier_engine
            .get_owner_modifier_uids("Owner", Some("M_AddZeroDrop"))
            .is_empty(),
        "omitted ValueType (Count) Add(-1) reaching 0 should destroy modifier without RetainCountZero"
    );
    let keep_uids = world
        .modifier_engine
        .get_owner_modifier_uids("Owner", Some("M_AddZeroKeep"));
    assert_eq!(keep_uids.len(), 1, "RetainCountZero should keep modifier alive at count=0");
    assert_eq!(world.modifier_engine.get_modifier(keep_uids[0]).unwrap().count, 0);

    // MDF_FastAction_Turns (-1040746489, ReadInfo=None) defaults to 1.0, so
    // `MDF_FastAction_Turns - MDF_CurrentTurnsLeft` evaluates to 1 and keeps count=1 alive.
    let fa_uid = world
        .modifier_engine
        .get_owner_modifier_uids("Owner", Some("M_FastActionTurns"))[0];
    let mut fa_ctx = ExecutionContext::new("Owner", "Ab_OmittedValueType");
    fa_ctx.modifier_owner_id = Some("Owner".to_string());
    fa_ctx.modifier_uid = Some(fa_uid);
    let fa_set = serde_json::json!({
        "$type": "RPG.GameCore.SetModifierValue",
        "ModifierName": { "Value": "M_FastActionTurns" },
        "Value": {
            "IsDynamic": true,
            "PostfixExpr": {
                "OpCodes": "AQABAQMR",
                "FixedValues": [],
                "DynamicHashes": [-1040746489, 959953854]
            }
        }
    });
    world.execute_task(&fa_set, &mut fa_ctx).unwrap();
    let fa_uids = world
        .modifier_engine
        .get_owner_modifier_uids("Owner", Some("M_FastActionTurns"));
    assert_eq!(fa_uids.len(), 1, "M_FastActionTurns should stay alive at count=1");
    assert_eq!(world.modifier_engine.get_modifier(fa_uids[0]).unwrap().count, 1);
}

#[test]
fn test_target_sort_monster_rank_clamps_max_rank_and_preserves_ties() {
    use crate::vm::target_alias::resolve_target_type;

    let mut world = BattleWorld::new();
    let mut e_hi_hp = Entity::new(EntityId(1), "EliteA", 100.0, 4_400_000.0, true);
    e_hi_hp.monster_rank = "Elite".to_string();
    let mut e_lo_hp = Entity::new(EntityId(2), "EliteB", 100.0, 3_700_000.0, true);
    e_lo_hp.monster_rank = "Elite".to_string();
    let mut minion = Entity::new(EntityId(3), "Minion", 100.0, 1_000_000.0, true);
    minion.monster_rank = "Minion".to_string();
    let mut boss = Entity::new(EntityId(4), "Boss", 100.0, 10_000_000.0, true);
    boss.monster_rank = "BigBoss".to_string();
    boss.is_boss = true;

    // Insert in deliberate non-HP order: Minion, EliteB (lower HP), EliteA (higher HP), Boss
    world.add_entity(minion);
    world.add_entity(e_lo_hp);
    world.add_entity(e_hi_hp);
    world.add_entity(boss);

    let seq = serde_json::json!({
        "$type": "RPG.GameCore.TargetSequence",
        "Sequence": [
            { "$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam" },
            {
                "$type": "RPG.GameCore.TargetSortMonsterRank",
                "HighestFirst": true,
                "MaxRank": "Elite"
            }
        ]
    });
    let ctx = ExecutionContext::new("Owner", "Ab_RankSort");
    let got = resolve_target_type(&world, Some(&seq), &ctx);
    assert_eq!(
        got,
        vec![
            "EliteB".to_string(),
            "EliteA".to_string(),
            "Boss".to_string(),
            "Minion".to_string(),
        ],
        "expected Elite/BigBoss clamped to Elite to preserve prior order and precede Minion"
    );
}

#[test]
fn test_target_shuffle_non_damage_retarget_uses_mod_add_oracle_via_template() {
    let mut world = BattleWorld::new();
    let hero = Entity::new(EntityId(1), "Hero", 120.0, 1000.0, false);
    let mut e0 = Entity::new(EntityId(2), "MobA", 100.0, 4_400_000.0, true);
    e0.monster_rank = "Elite".to_string();
    let mut e1 = Entity::new(EntityId(3), "MobB", 100.0, 3_700_000.0, true);
    e1.monster_rank = "Elite".to_string();
    world.add_entity(hero);
    world.add_entity(e0);
    world.add_entity(e1);

    let ability = serde_json::json!({
        "Name": "Ab_ModOracle",
        "Modifiers": {
            "M_TestMark": { "Stacking": "ReplaceByCaster" }
        },
        "TaskListTemplate": [
            {
                "Name": "Tpl_AddMark",
                "TaskList": [
                    {
                        "$type": "RPG.GameCore.AddModifier",
                        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity" },
                        "ModifierName": { "Value": "M_TestMark" },
                        "Count": { "IsDynamic": false, "FixedValue": { "Value": 1 } }
                    }
                ]
            }
        ],
        "OnStart": [
            {
                "$type": "RPG.GameCore.Retarget",
                "TargetType": {
                    "$type": "RPG.GameCore.TargetSequence",
                    "Sequence": [
                        { "$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam" },
                        { "$type": "RPG.GameCore.TargetShuffle" },
                        {
                            "$type": "RPG.GameCore.TargetSortMonsterRank",
                            "HighestFirst": true,
                            "MaxRank": "Elite"
                        },
                        {
                            "$type": "RPG.GameCore.TargetTake",
                            "Count": { "IsDynamic": false, "FixedValue": { "Value": 1 } }
                        }
                    ]
                },
                "ByRandom": true,
                "MaxNumber": { "IsDynamic": false, "FixedValue": { "Value": 1 } },
                "TaskList": [
                    {
                        "$type": "RPG.GameCore.IncludeTaskListTemplate",
                        "Name": "Tpl_AddMark"
                    }
                ]
            }
        ]
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_ModOracle", &ability.to_string())
        .unwrap();

    // Seed mod_add_retarget_oracle with MobB (lower HP) and enemy_retarget_oracle with MobA.
    world.oracle.mod_add_retarget_oracle.borrow_mut().push((
        0.0,
        "Hero".to_string(),
        "MobB".to_string(),
        "M_TestMark".to_string(),
        false,
    ));
    world.oracle.enemy_retarget_oracle.borrow_mut().push((
        0.0,
        "Hero".to_string(),
        "MobA".to_string(),
        false,
        false,
    ));

    let ctx = ExecutionContext::new("Hero", "Ab_ModOracle");
    world.execute_ability("Ab_ModOracle", ctx, "OnStart").unwrap();

    assert!(
        world.modifier_engine.has_modifier("MobB", "M_TestMark", None),
        "expected non-damage TargetShuffle + template AddModifier to follow mod_add_retarget_oracle"
    );
    assert!(
        !world.modifier_engine.has_modifier("MobA", "M_TestMark", None),
        "MobA must not receive the mark when mod_add_retarget_oracle picks MobB"
    );
    assert!(
        !world.oracle.enemy_retarget_oracle.borrow()[0].4,
        "enemy_retarget_oracle must stay unused for non-damage modifier retarget"
    );
}

#[test]
fn test_negative_hp_delta_reduces_max_hp_flat_not_percent() {
    let mut world = BattleWorld::new();
    let mob = Entity::new(EntityId(1), "SummonMob", 100.0, 743_706.0, true);
    world.add_entity(mob);

    let ability = serde_json::json!({
        "Name": "Ab_NegHpDelta",
        "Modifiers": {
            "M_ShadowHp": {
                "_CallbackList": [
                    {
                        "Event": "OnStack",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.StackProperty",
                                "Property": "HPDelta",
                                "PropertyValue": {
                                    "IsDynamic": false,
                                    "FixedValue": { "Value": -223_111.8 }
                                },
                                "TargetType": {
                                    "$type": "RPG.GameCore.TargetAlias",
                                    "Alias": "ModifierOwnerEntity"
                                }
                            }
                        ]
                    }
                ]
            }
        },
        "OnStart": [
            {
                "$type": "RPG.GameCore.AddModifier",
                "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                "ModifierName": { "Value": "M_ShadowHp" }
            }
        ]
    });
    world
        .bundle_mut()
        .load_ability_json("Ab_NegHpDelta", &ability.to_string())
        .unwrap();

    let ctx = ExecutionContext::new("SummonMob", "Ab_NegHpDelta");
    world.execute_ability("Ab_NegHpDelta", ctx, "OnStart").unwrap();

    let new_max = world.calculate_entity_stat("SummonMob", StatType::MaxHpPercent, false, None);
    let cur_hp = world.get_entity("SummonMob").unwrap().current_hp;
    assert!(
        (new_max - 520_594.2).abs() < 1e-3,
        "expected flat negative HPDelta to yield MaxHP=520594.2, got {new_max}"
    );
    assert!(
        (cur_hp - 520_594.2).abs() < 1e-3,
        "expected current_hp to scale proportionally to 520594.2 (not clamp to 1.0), got {cur_hp}"
    );
}

#[test]
fn test_danheng_il_exrank01_propagates_bp_exchange_max() {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "DanHengIL", 102.0, 3000.0, false));
    world.sync_views_fast();

    // Base Skill03[3] = 3.0, initial derived BPExChangeMAX (1370255962) = 3.0,
    // ExRank01[4] (-463558747) = 1.0.
    world.entity_dynamics.insert_str("DanHengIL", -1299561882, 3.0);
    world.entity_dynamics.insert_str("DanHengIL", 1370255962, 3.0);
    world.entity_dynamics.insert_str("DanHengIL", -463558747, 1.0);
    world.entity_dynamics.insert_str("DanHengIL", -15214227, 0.0);

    let ab = serde_json::json!({
        "Name": "Avatar_DanHengIL_00_ExRank01",
        "OnStart": [
            {
                "$type": "RPG.GameCore.SetDynamicValue",
                "DynamicKey": { "Value": "ExRank01_AddBPExChangeMAX" },
                "Value": {
                    "IsDynamic": true,
                    "PostfixExpr": {
                        "DynamicHashes": [-463558747],
                        "FixedValues": [],
                        "OpCodes": "AQAR"
                    }
                }
            }
        ]
    });
    world
        .bundle_mut()
        .load_ability_json("Avatar_DanHengIL_00_ExRank01", &ab.to_string())
        .unwrap();

    let ctx = ExecutionContext::new("DanHengIL", "Avatar_DanHengIL_00_ExRank01");
    world
        .execute_ability("Avatar_DanHengIL_00_ExRank01", ctx, "OnStart")
        .unwrap();

    assert_eq!(world.entity_dynamics.get_str("DanHengIL", -15214227), Some(1.0));
    assert_eq!(world.entity_dynamics.get_str("DanHengIL", 1370255962), Some(4.0));
}

#[test]
fn test_set_dynamic_value_by_pre_calc_stance_damage_xueyi_cases() {
    let mut world = BattleWorld::new();

    let mut xueyi = Entity::new(EntityId(1), "Xueyi", 120.0, 3000.0, false);
    xueyi.element = "Quantum".to_string();
    xueyi.base_atk = 2500.0;
    xueyi.base_white_atk = 1000.0;
    world.add_entity(xueyi);

    let mut enemy = Entity::new(EntityId(2), "Enemy", 100.0, 50_000.0, true);
    enemy.max_toughness = 180.0;
    enemy.current_toughness = 90.0;
    enemy.current_stance_count = 1;
    enemy.weaknesses = vec!["Fire".to_string()]; // No Quantum weakness
    world.add_entity(enemy);

    let key_hash = dotnet_hash("MDF_PreCalcStanceDamage");
    let make_task = |stance: f64, add_force: bool, force_ratio: f64| {
        serde_json::json!({
            "$type": "RPG.GameCore.SetDynamicValueByPreCalcStanceDamage",
            "DynamicKey": "MDF_PreCalcStanceDamage",
            "AttackerTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
            "DefenderTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity" },
            "AttackType": "Ultra",
            "DamageType": { "DamageType": "Quantum" },
            "StanceValue": { "IsDynamic": false, "FixedValue": { "Value": stance } },
            "AddForceStanceDamageFlag": add_force,
            "ForceStanceBreakRatio": { "IsDynamic": false, "FixedValue": { "Value": force_ratio } }
        })
    };

    let mut ctx = ExecutionContext::new("Xueyi", "Avatar_Xueyi_00_Skill03_Phase02");
    ctx.param_entity_id = Some("Enemy".to_string());

    // 1. Off-weakness with ForceStanceDamage (ratio 1.0): 120 stance capped by 90 remaining toughness.
    world.execute_task(&make_task(120.0, true, 1.0), &mut ctx).unwrap();
    assert_eq!(world.entity_dynamics.get_str("Xueyi", key_hash), Some(90.0));

    // 2. Off-weakness with ForceStanceBreakRatio = 0.5 and +50% Attacker_StanceBreakAddedRatio:
    //    120 * 1.5 * 0.5 = 90 -> within remaining toughness 150.
    world.get_entity_mut("Enemy").unwrap().current_toughness = 150.0;
    let mut ddata = FxHashMap::default();
    ddata.insert("Attacker_StanceBreakAddedRatio".to_string(), 0.5);
    ctx.damage_data = Some(ddata);
    world.execute_task(&make_task(120.0, true, 0.5), &mut ctx).unwrap();
    assert_eq!(world.entity_dynamics.get_str("Xueyi", key_hash), Some(90.0));
    ctx.damage_data = None;

    // 3. Off-weakness without ForceStanceDamage: 0 stance damage.
    world.execute_task(&make_task(120.0, false, 1.0), &mut ctx).unwrap();
    assert_eq!(world.entity_dynamics.get_str("Xueyi", key_hash), Some(0.0));

    // 4. Matching weakness without ForceStanceDamage: full 120 applied against 150 remaining.
    world.get_entity_mut("Enemy").unwrap().weaknesses.push("Quantum".to_string());
    world.execute_task(&make_task(120.0, false, 0.5), &mut ctx).unwrap();
    assert_eq!(world.entity_dynamics.get_str("Xueyi", key_hash), Some(120.0));

    // 5. Toughness locked -> 0.
    world.get_entity_mut("Enemy").unwrap().toughness_locked = true;
    world.execute_task(&make_task(120.0, true, 1.0), &mut ctx).unwrap();
    assert_eq!(world.entity_dynamics.get_str("Xueyi", key_hash), Some(0.0));
    world.get_entity_mut("Enemy").unwrap().toughness_locked = false;

    // 6. Already broken without exo-toughness -> 0; with exo-toughness -> capped by red stance.
    {
        let e = world.get_entity_mut("Enemy").unwrap();
        e.is_broken = true;
        e.current_toughness = 0.0;
    }
    world.execute_task(&make_task(120.0, true, 1.0), &mut ctx).unwrap();
    assert_eq!(world.entity_dynamics.get_str("Xueyi", key_hash), Some(0.0));

    {
        let e = world.get_entity_mut("Enemy").unwrap();
        e.red_stance_active = true;
        e.red_stance_count = 1;
        e.max_red_stance = 45.0;
        e.current_red_stance = 45.0;
    }
    world.execute_task(&make_task(120.0, false, 1.0), &mut ctx).unwrap();
    assert_eq!(world.entity_dynamics.get_str("Xueyi", key_hash), Some(45.0));
}

#[test]
fn test_set_dynamic_value_by_pre_calc_stance_damage_rejects_unverifiable_config() {
    let mut world = BattleWorld::new();
    let mut xueyi = Entity::new(EntityId(1), "Xueyi", 120.0, 3000.0, false);
    xueyi.element = "Quantum".to_string();
    world.add_entity(xueyi);
    let mut enemy = Entity::new(EntityId(2), "Enemy", 100.0, 50_000.0, true);
    enemy.max_toughness = 120.0;
    enemy.current_toughness = 120.0;
    world.add_entity(enemy);

    let key_hash = dotnet_hash("MDF_PreCalcStanceDamage");
    let mut ctx = ExecutionContext::new("Xueyi", "Avatar_Xueyi_00_Skill03_Phase02");
    ctx.param_entity_id = Some("Enemy".to_string());

    // Unsupported DamageType SourceType must fail instead of writing 0.
    let bad_dmg_type = serde_json::json!({
        "$type": "RPG.GameCore.SetDynamicValueByPreCalcStanceDamage",
        "DynamicKey": "MDF_PreCalcStanceDamage",
        "AttackerTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
        "DefenderTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity" },
        "AttackType": "Ultra",
        "DamageType": { "SourceType": "UnknownDynamicSource" },
        "StanceValue": { "IsDynamic": false, "FixedValue": { "Value": 120.0 } }
    });
    let err = world.execute_task(&bad_dmg_type, &mut ctx).unwrap_err();
    assert!(err.contains("SetDynamicValueByPreCalcStanceDamage"));
    assert_eq!(world.entity_dynamics.get_str("Xueyi", key_hash), None);

    // Missing StanceValue must fail instead of writing 0.
    let missing_stance = serde_json::json!({
        "$type": "RPG.GameCore.SetDynamicValueByPreCalcStanceDamage",
        "DynamicKey": "MDF_PreCalcStanceDamage",
        "AttackerTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
        "DefenderTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity" },
        "AttackType": "Ultra",
        "DamageType": { "DamageType": "Quantum" }
    });
    let err = world.execute_task(&missing_stance, &mut ctx).unwrap_err();
    assert!(err.contains("missing StanceValue"));
    assert_eq!(world.entity_dynamics.get_str("Xueyi", key_hash), None);
}

#[test]
fn test_random_select_monster_id_from_pool_rejects_missing_table_without_writing() {
    let mut world = BattleWorld::new();
    let tv = Entity::new(EntityId(1), "Monster_3012010_2", 100.0, 20_000.0, true);
    world.add_entity(tv);

    let key_hash = dotnet_hash("MonsterIDKey");
    let task = serde_json::json!({
        "$type": "RPG.GameCore.RandomSelectMonsterIDFromPool",
        "RandomPoolID": { "IsDynamic": false, "FixedValue": { "Value": 1.0 } },
        "PoolFilter": ["Elite"],
        "MonsterIDKey": "MonsterIDKey"
    });
    let mut ctx = ExecutionContext::new("Monster_3012010_2", "Monster_W3_TV_01_Skill01_Phase02");
    let err = world.execute_task(&task, &mut ctx).unwrap_err();
    assert!(err.contains("RandomSelectMonsterIDFromPool"));
    assert!(world.first_task_error().is_some());
    assert_eq!(
        world.entity_dynamics.get_str("Monster_3012010_2", key_hash),
        None
    );
}

#[test]
fn test_trigger_anim_state_with_move_raw_matches_pruned_order_rng_pause_and_rejects_unexpanded() {
    let make_world = |victim_hp: f64| {
        let mut w = BattleWorld::new();
        w.set_free_run_rng_seed(Some(71));
        w.strict_unknown_tasks = true;
        w.add_entity(Entity::new(EntityId(1), "actor", 100.0, 1000.0, false));
        w.get_entity_mut("actor").unwrap().base_atk = 1000.0;
        w.add_entity(Entity::new(EntityId(2), "victim", 100.0, victim_hp, true));
        w
    };
    let dmg = |pct: f64| {
        serde_json::json!({
            "$type": "RPG.GameCore.DamageByAttackProperty",
            "TargetType": {"Alias": "AbilityTargetEntity"},
            "AttackProperty": {"DamagePercentage": pct}
        })
    };
    let raw = serde_json::json!({
        "OnStart": [{
            "$type": "RPG.GameCore.TriggerAnimStateWithMove",
            "EventList": [
                {
                    "NormalizedTime": {"FixedValue": {"Value": 0.8}},
                    "TaskList": [
                        {"$type": "RPG.GameCore.SetDynamicValueByAddValue", "DynamicKey": "OrderTrace", "AddValue": {"FixedValue": {"Value": 2.0}}},
                        dmg(2.0)
                    ]
                },
                {
                    "NormalizedTime": {"FixedValue": {"Value": 0.2}},
                    "TaskList": [
                        {"$type": "RPG.GameCore.SetDynamicValue", "DynamicKey": "OrderTrace", "Value": {"FixedValue": {"Value": 10.0}}},
                        dmg(1.0)
                    ]
                }
            ]
        }]
    });

    // 1. Raw vs pruned parity: NormalizedTime order (0.2 -> 10, then 0.8 -> +2 = 12), hits, damage, HP, and RNG match.
    let order_hash = dotnet_hash("OrderTrace");
    let mut raw_world = make_world(5000.0);
    let mut pruned_world = make_world(5000.0);
    raw_world.bundle_mut().load_ability_value("move", &raw);
    let pruned = hsr_data::prunable::prune_ability_value(&raw);
    pruned_world.bundle_mut().load_ability_value("move", &pruned);

    let mut raw_ctx = ExecutionContext::new("actor", "move");
    raw_ctx.ability_target_ids.push("victim".into());
    raw_world.execute_ability("move", raw_ctx, "OnStart").unwrap();

    let mut pruned_ctx = ExecutionContext::new("actor", "move");
    pruned_ctx.ability_target_ids.push("victim".into());
    pruned_world
        .execute_ability("move", pruned_ctx, "OnStart")
        .unwrap();

    assert_eq!(raw_world.damage_log.len(), 2);
    assert_eq!(pruned_world.damage_log.len(), 2);
    assert_eq!(raw_world.random_events(), pruned_world.random_events());
    assert_eq!(
        raw_world.get_entity("victim").unwrap().current_hp,
        pruned_world.get_entity("victim").unwrap().current_hp
    );
    assert!(
        raw_world.damage_log[0].breakdown.final_damage
            < raw_world.damage_log[1].breakdown.final_damage
    );
    assert_eq!(
        raw_world.entity_dynamics.get_str("actor", order_hash),
        Some(12.0)
    );
    assert_eq!(
        pruned_world.entity_dynamics.get_str("actor", order_hash),
        Some(12.0)
    );

    // 2. Resumable pause/resume over raw TriggerAnimStateWithMove: pauses on each Crit without double execution.
    let mut paused_world = make_world(5000.0);
    paused_world.bundle_mut().load_ability_value("move", &raw);
    paused_world.pause_crits(true).unwrap();
    let mut pctx = ExecutionContext::new("actor", "move");
    pctx.ability_target_ids.push("victim".into());
    let mut stops = 0usize;
    let mut paused = paused_world
        .execute_resumable_ability("move", pctx, "OnStart")
        .unwrap();
    while let Some(point) = paused_world.pending_random() {
        stops += 1;
        paused_world
            .resume_ability(&mut paused, &point.id, None)
            .unwrap();
    }
    assert!(paused.is_none());
    assert_eq!(stops, 2);
    assert_eq!(paused_world.damage_log.len(), 2);
    assert_eq!(paused_world.random_events(), raw_world.random_events());
    assert_eq!(
        paused_world.get_entity("victim").unwrap().current_hp,
        raw_world.get_entity("victim").unwrap().current_hp
    );
    assert_eq!(
        paused_world.entity_dynamics.get_str("actor", order_hash),
        Some(12.0)
    );

    // 3. Unexpanded TriggerAnimStateWithMove (direct execute_task or malformed EventList) is explicitly rejected.
    let mut direct_world = make_world(1.0);
    let mut dctx = ExecutionContext::new("actor", "direct");
    dctx.ability_target_ids.push("victim".into());
    let err = direct_world
        .execute_task(&raw["OnStart"][0], &mut dctx)
        .unwrap_err();
    assert!(err.contains("TriggerAnimStateWithMove"));
    assert_eq!(direct_world.damage_log.len(), 0);

    let mut malformed_world = make_world(1.0);
    malformed_world.bundle_mut().load_ability_value(
        "bad_move",
        &serde_json::json!({
            "OnStart": [{
                "$type": "RPG.GameCore.TriggerAnimStateWithMove",
                "EventList": 123
            }]
        }),
    );
    let mut mctx = ExecutionContext::new("actor", "bad_move");
    mctx.ability_target_ids.push("victim".into());
    let err = malformed_world
        .execute_ability("bad_move", mctx, "OnStart")
        .unwrap_err();
    assert!(err.contains("TriggerAnimStateWithMove"));
}
