//! Isolated acceptance tests for Enemy AI `FriendSelect` target selection.
//!
//! All expected behaviors are derived strictly from raw 4.8.0 game configs
//! (`Config/ConfigCharacter/Monster/*.json`, `Config/ConfigAI/*.json`,
//! `Config/ConfigAbility/Monster/*.json`, `ExcelOutput/StageConfig.json`) and
//! public `hsr_data` / `hsr_kernel` contracts.

use hsr_data::{
    compile_monster_ai_json, dotnet_hash, AbilityIndex, CompiledMonsterSkillSpec,
    CompiledMonsterSpec, ExcelTables, GameDataLoader, MemoryDataStore,
};
use hsr_kernel::{
    axis::{
        session::{replay_axis, Boundary, Outcome, Session, Step},
        Avatar, BattleInput, Endgame, PeakOptions, Tier, Training,
    },
    entity::{Entity, EntityId},
    priority_table::ActionKind,
    simulator::{
        strict::{Advance, Command, Decision, Reject},
        ActorSkillSet, TurnSimulator,
    },
    vm::random::{RandomKind, RandomPoint, RandomSource},
};
use rustc_hash::FxHashMap;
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

fn record_target_ability(buff_mod: Option<&str>) -> Value {
    let mut tasks = vec![json!({
        "$type": "RPG.GameCore.SetDynamicEntityParam",
        "ReadTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
        "ParamTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
        "DynamicKey": "chosen"
    })];
    if let Some(m) = buff_mod {
        tasks.push(json!({
            "$type": "RPG.GameCore.AddModifier",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
            "ModifierName": {"Value": m}
        }));
    }
    json!({
        "TargetInfo": {"TargetType": "SkillTargetEntityList"},
        "OnStart": tasks
    })
}

fn compile_memory_monster_ai(
    skill_cfg: Value,
    ai_doc: Value,
    entry_ability_name: &str,
    entry_ability_doc: Value,
) -> (String, Value) {
    let skill_key = skill_cfg["Name"].as_str().unwrap_or("Skill01").to_string();
    let cfg_path = "Config/ConfigCharacter/Monster/Synthetic_FriendSelect_Config.json";
    let ai_path = "Config/ConfigAI/Synthetic_FriendSelect_AI.json";
    let mut store = MemoryDataStore::new();
    store.insert_json(
        cfg_path,
        json!({
            "SkillList": [skill_cfg],
            "CustomValues": {"AIFlag": 1}
        }),
    );
    store.insert_json(ai_path, ai_doc);

    let mut tables = ExcelTables::from_memory(store);
    let mut index = AbilityIndex::default();
    index
        .abilities
        .insert(entry_ability_name.to_string(), entry_ability_doc);

    let mut skills_by_key = FxHashMap::default();
    skills_by_key.insert(
        skill_key.clone(),
        CompiledMonsterSkillSpec {
            skill_id: 900001,
            trigger_key: skill_key,
            damage_type: None,
            attack_type: Some("Normal".into()),
            sp_hit_base: 0.0,
            base_params: Vec::new(),
            effective_params: Vec::new(),
            is_passive: false,
            is_blast: false,
            is_aoe: false,
            hit_count: 1,
            delay_ratio: 1.0,
            target_type: None,
        },
    );

    let monster = CompiledMonsterSpec {
        monster_id: 9000010,
        monster_template_id: 900001,
        name: "SyntheticFriendSelector".into(),
        rank: "MinionLv2".into(),
        level: 80,
        hard_level_group: 1,
        elite_group: 0,
        initial_delay_ratio: 1.0,
        initial_distance: 10000.0,
        stance_count: 1,
        hp: 1000.0,
        raw_hp: 1000.0,
        atk: 100.0,
        def_: 100.0,
        speed: 200.0,
        toughness: 30.0,
        status_probability: 0.0,
        status_resistance: 0.0,
        weaknesses: Vec::new(),
        damage_res: FxHashMap::default(),
        debuff_resist: FxHashMap::default(),
        max_phase: 1,
        phases: Vec::new(),
        skills: FxHashMap::default(),
        skills_by_key,
        summon_ids: Vec::new(),
        custom_values: FxHashMap::default(),
        json_config_path: cfg_path.into(),
        ai_path: ai_path.into(),
        ability_list: Vec::new(),
        battle_events: Vec::new(),
        custom_value_tags: Vec::new(),
        override_ai_skill_sequence: Vec::new(),
    };

    let compiled_str = compile_monster_ai_json(&mut tables, &index, &monster)
        .expect("compile_monster_ai_json should succeed");
    let compiled_val: Value =
        serde_json::from_str(&compiled_str).expect("compiled AI JSON must parse");
    (compiled_str, compiled_val)
}

fn add_dummy_hero(sim: &mut TurnSimulator, id: u32, name: &str, spawn_seq: usize) {
    let mut hero = Entity::new(EntityId(id), name, 100.0, 2000.0, false);
    hero.avatar_id = 1001;
    hero.energy = 0.0;
    hero.max_energy = 120.0;
    let mut skills = ActorSkillSet::ally("hero_basic", "hero_skill", "hero_ult");
    skills
        .skill_target_infos
        .insert("Skill01".into(), json!({"TargetType": "EnemySelect"}));
    skills
        .skill_target_infos
        .insert("Skill02".into(), json!({"TargetType": "EnemySelect"}));
    skills
        .skill_target_infos
        .insert("Skill03".into(), json!({"TargetType": "AllEnemy"}));
    sim.world
        .bundle_mut()
        .load_ability_value("hero_basic", &json!({"OnStart": []}));
    sim.world
        .bundle_mut()
        .load_ability_value("hero_skill", &json!({"OnStart": []}));
    sim.world
        .bundle_mut()
        .load_ability_value("hero_ult", &json!({"OnStart": []}));
    sim.add_entity(hero, skills);
    sim.set_entity_spawn_seq(name, spawn_seq);
}

fn add_enemy_unit(sim: &mut TurnSimulator, id: u32, name: &str, speed: f64, spawn_seq: usize) {
    let enemy = Entity::new(EntityId(id), name, speed, 2000.0, true);
    sim.add_entity(enemy, ActorSkillSet::enemy(Vec::new()));
    sim.set_entity_spawn_seq(name, spawn_seq);
}

fn chosen_targets(sim: &TurnSimulator, actor: &str) -> Vec<String> {
    sim.world
        .dynamic_entity_params
        .get(&(actor.to_string(), "chosen".to_string()))
        .cloned()
        .unwrap_or_default()
}

fn expect_enemy_target_chance(sim: &mut TurnSimulator) -> RandomPoint {
    match sim.advance_strict(5).expect("expected Chance pause") {
        Advance::Chance(point) => {
            assert_eq!(point.id.kind, RandomKind::EnemyTarget);
            point
        }
        other => panic!("expected Advance::Chance(EnemyTarget), got {other:?}"),
    }
}

fn run_one_enemy_turn_direct(sim: &mut TurnSimulator) {
    match sim
        .advance_strict(5)
        .expect("expected direct turn to finish")
    {
        Advance::Decision(menu) => {
            // Enemy finished its turn and advanced to hero's Primary turn.
            assert_eq!(menu.anchor.actor, "hero");
        }
        other => panic!("expected hero Decision after enemy turn, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// 1. Stage 30506021 RipperPart pattern: FriendSelect + TargetFilter(ByIsContainModifier)
//    Grounded in Config/ConfigCharacter/Monster/Monster_W5_RipperPart_00_Config.json:Skill01
//    and Config/ConfigAI/Monster_W5_RipperPart_00_AI.json:Decision01
// ---------------------------------------------------------------------------
#[test]
fn friend_select_target_filter_modifier_ripper_part_pattern() {
    let entry_doc = record_target_ability(Some("Monster_W5_RipperPart_00_Buff"));
    let skill_cfg = json!({
        "Name": "Skill01",
        "SkillType": "Skill",
        "UseType": "SelectEntity",
        "TargetInfo": {
            "TargetType": "FriendSelect",
            "TargetFilter": {
                "$type": "RPG.GameCore.TargetSequence",
                "Sequence": [
                    {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
                    {
                        "$type": "RPG.GameCore.TargetFilter",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByIsContainModifier",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                            "ModifierName": {"Value": "Monster_W5_Ripper_00_Passive"}
                        }
                    }
                ]
            }
        },
        "EntryAbility": "Monster_W5_RipperPart_00_Skill01_Phase01"
    });
    let ai_doc = json!({
        "DecisionList": [{
            "$type": "RPG.GameCore.AIDecisionConfig",
            "DecisionName": "Decision01",
            "RootTask": {
                "$type": "RPG.GameCore.SequenceConfig",
                "TaskList": [{"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill01"}]
            },
            "ConsiderAxisList": [{
                "$type": "RPG.GameCore.CheckPredicateAxis",
                "Predicate": {
                    "$type": "RPG.GameCore.ByCompareDynamicValue",
                    "DynamicKey": {"Value": "AIFlag"},
                    "ContextScope": "TargetEntity",
                    "CompareType": "Equal",
                    "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                },
                "SuccessScore": {"Value": 0.5}
            }]
        }]
    });

    let (ai_json, compiled) = compile_memory_monster_ai(
        skill_cfg,
        ai_doc,
        "Monster_W5_RipperPart_00_Skill01_Phase01",
        entry_doc.clone(),
    );
    assert_eq!(
        compiled["skills_by_key"]["Skill01"]["plain_friend_select"],
        true
    );
    assert_eq!(
        compiled["skills_by_key"]["Skill01"]["skill_target_type"],
        "FriendSelect"
    );
    assert!(compiled["skills_by_key"]["Skill01"]["target_filter"].is_object());

    let mut sim = TurnSimulator::new();
    sim.world.set_free_run_rng_seed(Some(20262));
    sim.world
        .bundle_mut()
        .load_ability_value("Monster_W5_RipperPart_00_Skill01_Phase01", &entry_doc);
    sim.world
        .bundle_mut()
        .load_global_modifier_value("Monster_W5_Ripper_00_Passive", &json!({}));
    sim.world
        .bundle_mut()
        .load_global_modifier_value("Monster_W5_RipperPart_00_Buff", &json!({}));

    add_enemy_unit(&mut sim, 1, "ripper_boss", 60.0, 1);
    add_enemy_unit(&mut sim, 2, "ripper_part", 110.0, 2);
    add_enemy_unit(&mut sim, 3, "other_minion", 50.0, 3);
    add_dummy_hero(&mut sim, 4, "hero", 4);

    // Put the filter modifier on ripper_boss AND (adversarially) on light-team hero.
    sim.world
        .grant_modifier_simple("ripper_boss", "ripper_boss", "Monster_W5_Ripper_00_Passive")
        .unwrap();
    sim.world
        .grant_modifier_simple("hero", "ripper_boss", "Monster_W5_Ripper_00_Passive")
        .unwrap();

    sim.set_enemy_ai_json("ripper_part", &ai_json).unwrap();

    let mut direct = sim.clone();
    run_one_enemy_turn_direct(&mut direct);
    assert_eq!(chosen_targets(&direct, "ripper_part"), ["ripper_boss"]);
    assert_eq!(direct.world.random_cursor(), 1);
    assert!(direct.world.modifier_engine.has_modifier(
        "ripper_boss",
        "Monster_W5_RipperPart_00_Buff",
        Some("ripper_part")
    ));
    assert!(!direct.world.modifier_engine.has_modifier(
        "ripper_part",
        "Monster_W5_RipperPart_00_Buff",
        None
    ));
    assert!(!direct.world.modifier_engine.has_modifier(
        "other_minion",
        "Monster_W5_RipperPart_00_Buff",
        None
    ));
    assert!(!direct.world.modifier_engine.has_modifier(
        "hero",
        "Monster_W5_RipperPart_00_Buff",
        None
    ));

    // Paused strict execution must pause on the singleton draw with probability 1.0,
    // reject wrong anchor & illegal candidates, and match direct run bit-for-bit.
    sim.world.pause_enemy_targets(true).unwrap();
    let pt = expect_enemy_target_chance(&mut sim);
    assert_eq!(pt.id.actor, "ripper_part");
    assert_eq!(pt.id.ability, "Monster_W5_RipperPart_00_Skill01_Phase01");
    assert_eq!(pt.candidates.len(), 1);
    assert_eq!(pt.candidates[0].value, "ripper_boss");
    assert!((pt.candidates[0].probability - 1.0).abs() < 1e-12);

    let mut bad_anchor = pt.id.clone();
    bad_anchor.occurrence += 1;
    assert_eq!(
        sim.resume_strict(&bad_anchor, None),
        Err(Reject::WrongAnchor)
    );
    for illegal in ["ripper_part", "other_minion", "hero"] {
        assert!(matches!(
            sim.resume_strict(&pt.id, Some(illegal)),
            Err(Reject::Illegal(_))
        ));
    }

    let mut forced = sim.clone();
    assert_eq!(forced.resume_strict(&pt.id, Some("ripper_boss")), Ok(None));
    run_one_enemy_turn_direct(&mut forced);
    assert_eq!(chosen_targets(&forced, "ripper_part"), ["ripper_boss"]);
    assert_eq!(forced.world.random_events()[0].source, RandomSource::Forced);

    assert_eq!(sim.resume_strict(&pt.id, None), Ok(None));
    run_one_enemy_turn_direct(&mut sim);
    assert_eq!(sim.world.random_events(), direct.world.random_events());
    assert_eq!(
        chosen_targets(&sim, "ripper_part"),
        chosen_targets(&direct, "ripper_part")
    );
    assert_eq!(sim.world.random_cursor(), direct.world.random_cursor());
}

// ---------------------------------------------------------------------------
// 2. Stage 420502 Monster_202208202 Skill02: FriendSelect + TargetFilter(TargetAlias: Caster)
//    Grounded in Config/ConfigCharacter/Monster/Monster_W2_Xuanlu_02_Config_RL.json:Skill02
//    and Config/ConfigAI/Monster_W2_Xuanlu_02_AI.json:Decision01
// ---------------------------------------------------------------------------
#[test]
fn friend_select_xuanlu_twig_skill02_singleton_self_pool() {
    let entry_doc = record_target_ability(Some("MMonster_W2_Xuanlu_02_Counter_RL"));
    let skill_cfg = json!({
        "Name": "Skill02",
        "UseType": "SelectEntity",
        "TargetInfo": {
            "TargetType": "FriendSelect",
            "TargetFilter": {
                "$type": "RPG.GameCore.TargetAlias",
                "Alias": "Caster"
            }
        },
        "EntryAbility": "Monster_W2_Xuanlu_02_Skill02_Phase01_RL"
    });
    let ai_doc = json!({
        "DecisionList": [{
            "$type": "RPG.GameCore.AIDecisionConfig",
            "DecisionName": "Decision01",
            "RootTask": {
                "$type": "RPG.GameCore.SequenceConfig",
                "TaskList": [
                    {
                        "$type": "RPG.GameCore.DefineDynamicValue",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                        "DynamicKey": {"Value": "AIFlag"},
                        "ResetValue": {"IsDynamic": false, "FixedValue": {"Value": 2}},
                        "ContextScope": "TargetEntity"
                    },
                    {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill02"}
                ]
            },
            "ConsiderAxisList": [{
                "$type": "RPG.GameCore.CheckPredicateAxis",
                "Predicate": {
                    "$type": "RPG.GameCore.ByCompareDynamicValue",
                    "DynamicKey": {"Value": "AIFlag"},
                    "ContextScope": "TargetEntity",
                    "CompareType": "Equal",
                    "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                },
                "SuccessScore": {"Value": 1}
            }]
        }]
    });

    let (ai_json, compiled) = compile_memory_monster_ai(
        skill_cfg,
        ai_doc,
        "Monster_W2_Xuanlu_02_Skill02_Phase01_RL",
        entry_doc.clone(),
    );
    assert_eq!(
        compiled["skills_by_key"]["Skill02"]["plain_friend_select"],
        true
    );
    // EntryAbility TargetInfo is SkillTargetEntityList (NOT Caster), so friend_select_caster is false.
    assert_eq!(
        compiled["skills_by_key"]["Skill02"]["friend_select_caster"],
        false
    );

    let mut sim = TurnSimulator::new();
    sim.world.set_free_run_rng_seed(Some(20263));
    sim.world
        .bundle_mut()
        .load_ability_value("Monster_W2_Xuanlu_02_Skill02_Phase01_RL", &entry_doc);
    sim.world
        .bundle_mut()
        .load_global_modifier_value("MMonster_W2_Xuanlu_02_Counter_RL", &json!({}));

    // Multi-enemy dark team must collapse strictly to [twig_caster].
    add_enemy_unit(&mut sim, 1, "xuanlu_boss", 60.0, 1);
    add_enemy_unit(&mut sim, 2, "twig_caster", 110.0, 2);
    add_enemy_unit(&mut sim, 3, "twig_other", 50.0, 3);
    add_dummy_hero(&mut sim, 4, "hero", 4);
    sim.set_enemy_ai_json("twig_caster", &ai_json).unwrap();

    let mut direct = sim.clone();
    run_one_enemy_turn_direct(&mut direct);
    assert_eq!(chosen_targets(&direct, "twig_caster"), ["twig_caster"]);
    assert_eq!(direct.world.random_cursor(), 1);
    assert_eq!(direct.enemy_ai_states["twig_caster"].ai_flag, 2);
    assert!(direct.world.modifier_engine.has_modifier(
        "twig_caster",
        "MMonster_W2_Xuanlu_02_Counter_RL",
        Some("twig_caster")
    ));
    assert!(!direct.world.modifier_engine.has_modifier(
        "xuanlu_boss",
        "MMonster_W2_Xuanlu_02_Counter_RL",
        None
    ));
    assert!(!direct.world.modifier_engine.has_modifier(
        "twig_other",
        "MMonster_W2_Xuanlu_02_Counter_RL",
        None
    ));

    sim.world.pause_enemy_targets(true).unwrap();
    let pt = expect_enemy_target_chance(&mut sim);
    assert_eq!(pt.candidates.len(), 1);
    assert_eq!(pt.candidates[0].value, "twig_caster");
    assert!((pt.candidates[0].probability - 1.0).abs() < 1e-12);
    assert!(matches!(
        sim.resume_strict(&pt.id, Some("xuanlu_boss")),
        Err(Reject::Illegal(_))
    ));
    assert!(matches!(
        sim.resume_strict(&pt.id, Some("twig_other")),
        Err(Reject::Illegal(_))
    ));
    assert_eq!(sim.resume_strict(&pt.id, None), Ok(None));
    run_one_enemy_turn_direct(&mut sim);
    assert_eq!(sim.world.random_events(), direct.world.random_events());
    assert_eq!(chosen_targets(&sim, "twig_caster"), ["twig_caster"]);
}

// ---------------------------------------------------------------------------
// 3. Negative: Caster unselectable / off-formation on TargetFilter(Caster) fails closed
// ---------------------------------------------------------------------------
#[test]
fn friend_select_xuanlu_twig_skill02_caster_unselectable_fails_closed() {
    let entry_doc = record_target_ability(None);
    let skill_cfg = json!({
        "Name": "Skill02",
        "UseType": "SelectEntity",
        "TargetInfo": {
            "TargetType": "FriendSelect",
            "TargetFilter": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"}
        },
        "EntryAbility": "entry_self"
    });
    let ai_doc = json!({
        "DecisionList": [{
            "$type": "RPG.GameCore.AIDecisionConfig",
            "DecisionName": "Decision01",
            "RootTask": {
                "$type": "RPG.GameCore.SequenceConfig",
                "TaskList": [{"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill02"}]
            },
            "ConsiderAxisList": [{
                "$type": "RPG.GameCore.CheckPredicateAxis",
                "Predicate": {
                    "$type": "RPG.GameCore.ByCompareDynamicValue",
                    "DynamicKey": {"Value": "AIFlag"},
                    "ContextScope": "TargetEntity",
                    "CompareType": "Equal",
                    "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                },
                "SuccessScore": {"Value": 1}
            }]
        }]
    });
    let (ai_json, _) =
        compile_memory_monster_ai(skill_cfg, ai_doc, "entry_self", entry_doc.clone());

    for flag in ["unselectable", "not_in_formation"] {
        let mut sim = TurnSimulator::new();
        sim.world.set_free_run_rng_seed(Some(20263));
        sim.world
            .bundle_mut()
            .load_ability_value("entry_self", &entry_doc);
        add_enemy_unit(&mut sim, 1, "xuanlu_boss", 60.0, 1);
        add_enemy_unit(&mut sim, 2, "twig_caster", 200.0, 2);
        add_dummy_hero(&mut sim, 3, "hero", 3);
        let caster = sim.world.get_entity_mut("twig_caster").unwrap();
        if flag == "unselectable" {
            caster.is_unselectable = true;
        } else {
            caster.not_in_formation = true;
        }
        sim.set_enemy_ai_json("twig_caster", &ai_json).unwrap();

        let err = sim
            .advance_strict(5)
            .expect_err("empty FriendSelect self-pool must fail closed");
        assert!(
            err.contains("empty or stale FriendSelect"),
            "flag={flag}, got err={err}"
        );
        assert_eq!(sim.world.random_cursor(), 0);
        assert!(chosen_targets(&sim, "twig_caster").is_empty());
    }
}

// ---------------------------------------------------------------------------
// 4. Stage 420502 Monster_202208202 Skill01: TargetFilter(ByCheckCustomValueBool -635409194)
//    Multi-candidate uniform draw (NOT aggro-weighted) in spawn_seq order.
// ---------------------------------------------------------------------------
#[test]
fn friend_select_target_filter_custom_bool_uniform_order_xuanlu_skill01() {
    let entry_doc = record_target_ability(None);
    let skill_cfg = json!({
        "Name": "Skill01",
        "UseType": "SelectEntity",
        "TargetInfo": {
            "TargetType": "FriendSelect",
            "TargetFilter": {
                "$type": "RPG.GameCore.TargetSequence",
                "Sequence": [
                    {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
                    {
                        "$type": "RPG.GameCore.TargetFilter",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByCheckCustomValueBool",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                            "Key": {"Hash": -635409194}
                        }
                    }
                ]
            }
        },
        "EntryAbility": "entry_xuanlu_s1"
    });
    let ai_doc = json!({
        "DecisionList": [{
            "$type": "RPG.GameCore.AIDecisionConfig",
            "DecisionName": "Decision02",
            "RootTask": {
                "$type": "RPG.GameCore.SequenceConfig",
                "TaskList": [{"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill01"}]
            },
            "ConsiderAxisList": [{
                "$type": "RPG.GameCore.CheckPredicateAxis",
                "Predicate": {
                    "$type": "RPG.GameCore.ByCompareDynamicValue",
                    "DynamicKey": {"Value": "AIFlag"},
                    "ContextScope": "TargetEntity",
                    "CompareType": "Equal",
                    "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                },
                "SuccessScore": {"Value": 1}
            }]
        }]
    });
    let (ai_json, compiled) =
        compile_memory_monster_ai(skill_cfg, ai_doc, "entry_xuanlu_s1", entry_doc.clone());
    assert_eq!(
        compiled["skills_by_key"]["Skill01"]["plain_friend_select"],
        true
    );

    let mut sim = TurnSimulator::new();
    sim.world.set_free_run_rng_seed(Some(20264));
    sim.world
        .bundle_mut()
        .load_ability_value("entry_xuanlu_s1", &entry_doc);
    add_enemy_unit(&mut sim, 1, "e1", 50.0, 1);
    add_enemy_unit(&mut sim, 2, "e2", 50.0, 2);
    add_enemy_unit(&mut sim, 3, "e3", 50.0, 3);
    add_enemy_unit(&mut sim, 4, "caster", 110.0, 4);
    add_dummy_hero(&mut sim, 5, "hero", 5);

    // Deliberately unequal aggro to prove FriendSelect is strictly uniform.
    sim.world.get_entity_mut("e2").unwrap().base_aggro = 50.0;
    sim.world.get_entity_mut("e3").unwrap().base_aggro = 400.0;
    sim.world.entity_dynamics.insert_str("e2", -635409194, 1.0);
    sim.world.entity_dynamics.insert_str("e3", -635409194, 1.0);
    sim.set_enemy_ai_json("caster", &ai_json).unwrap();

    let mut paused = sim.clone();
    paused.world.pause_enemy_targets(true).unwrap();
    let pt = expect_enemy_target_chance(&mut paused);
    let names: Vec<&str> = pt.candidates.iter().map(|c| c.value.as_str()).collect();
    assert_eq!(names, ["e2", "e3"]);
    assert!(pt
        .candidates
        .iter()
        .all(|c| (c.probability - 0.5).abs() < 1e-12));

    // Scripted low roll -> e2, scripted high roll -> e3.
    for (roll, expected) in [(0.1, "e2"), (0.9, "e3")] {
        let mut branch = sim.clone();
        branch.world.set_random_script(vec![roll]).unwrap();
        run_one_enemy_turn_direct(&mut branch);
        branch.world.finish_random_controls().unwrap();
        assert_eq!(chosen_targets(&branch, "caster"), [expected]);
    }
}

// ---------------------------------------------------------------------------
// 5. AvoidSelf: true & IsDynamicTarget: true (Theoroi/Witch/SW_Boss/Vtuber patterns)
// ---------------------------------------------------------------------------
#[test]
fn friend_select_avoid_self_and_is_dynamic_target() {
    let entry_doc = record_target_ability(None);
    let ai_doc = json!({
        "DecisionList": [{
            "$type": "RPG.GameCore.AIDecisionConfig",
            "DecisionName": "Act",
            "RootTask": {
                "$type": "RPG.GameCore.SequenceConfig",
                "TaskList": [{"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill02"}]
            },
            "ConsiderAxisList": [{
                "$type": "RPG.GameCore.CheckPredicateAxis",
                "Predicate": {
                    "$type": "RPG.GameCore.ByCompareDynamicValue",
                    "DynamicKey": {"Value": "AIFlag"},
                    "ContextScope": "TargetEntity",
                    "CompareType": "Equal",
                    "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                },
                "SuccessScore": {"Value": 1}
            }]
        }]
    });

    // Subcase A: AvoidSelf excludes caster & draws uniformly across remaining living enemies.
    let avoid_cfg = json!({
        "Name": "Skill02",
        "SkillType": "Skill",
        "UseType": "SelectEntity",
        "TargetInfo": {"TargetType": "FriendSelect", "AvoidSelf": true},
        "EntryAbility": "entry_avoid"
    });
    let (avoid_ai, avoid_val) =
        compile_memory_monster_ai(avoid_cfg, ai_doc.clone(), "entry_avoid", entry_doc.clone());
    assert_eq!(
        avoid_val["skills_by_key"]["Skill02"]["plain_friend_select"],
        true
    );
    assert_eq!(avoid_val["skills_by_key"]["Skill02"]["avoid_self"], true);

    let mut sim = TurnSimulator::new();
    sim.world.set_free_run_rng_seed(Some(20265));
    sim.world
        .bundle_mut()
        .load_ability_value("entry_avoid", &entry_doc);
    add_enemy_unit(&mut sim, 1, "caster", 200.0, 1);
    add_enemy_unit(&mut sim, 2, "ally1", 50.0, 2);
    add_enemy_unit(&mut sim, 3, "ally2", 50.0, 3);
    add_dummy_hero(&mut sim, 4, "hero", 4);
    sim.set_enemy_ai_json("caster", &avoid_ai).unwrap();
    sim.world.pause_enemy_targets(true).unwrap();
    let pt = expect_enemy_target_chance(&mut sim);
    assert_eq!(
        pt.candidates
            .iter()
            .map(|c| c.value.as_str())
            .collect::<Vec<_>>(),
        ["ally1", "ally2"]
    );
    assert!(pt
        .candidates
        .iter()
        .all(|c| (c.probability - 0.5).abs() < 1e-12));

    // Subcase B: AvoidSelf when caster is the ONLY living selectable enemy MUST fail closed.
    let mut solo = TurnSimulator::new();
    solo.world.set_free_run_rng_seed(Some(20265));
    solo.world
        .bundle_mut()
        .load_ability_value("entry_avoid", &entry_doc);
    add_enemy_unit(&mut solo, 1, "caster", 200.0, 1);
    add_enemy_unit(&mut solo, 2, "dead_ally", 50.0, 2);
    solo.world.get_entity_mut("dead_ally").unwrap().current_hp = 0.0;
    add_dummy_hero(&mut solo, 3, "hero", 3);
    solo.set_enemy_ai_json("caster", &avoid_ai).unwrap();
    let err = solo
        .advance_strict(5)
        .expect_err("AvoidSelf with no other living ally must fail closed");
    assert!(err.contains("empty or stale FriendSelect"), "got {err}");
    assert_eq!(solo.world.random_cursor(), 0);

    // Subcase C: IsDynamicTarget: true (Monster_W5_Vtuber_00:Skill04 pattern) compiles & runs.
    let dyn_entry = json!({
        "TargetInfo": {"TargetType": "Caster"},
        "OnStart": [{
            "$type": "RPG.GameCore.SetDynamicEntityParam",
            "ReadTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
            "ParamTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
            "DynamicKey": "chosen"
        }]
    });
    let dyn_cfg = json!({
        "Name": "Skill02",
        "SkillType": "Skill",
        "UseType": "SelectEntity",
        "TargetInfo": {"TargetType": "FriendSelect", "IsDynamicTarget": true},
        "EntryAbility": "entry_dyn"
    });
    let (dyn_ai, dyn_val) =
        compile_memory_monster_ai(dyn_cfg, ai_doc, "entry_dyn", dyn_entry.clone());
    assert_eq!(
        dyn_val["skills_by_key"]["Skill02"]["plain_friend_select"],
        true
    );

    let mut dyn_sim = TurnSimulator::new();
    dyn_sim.world.set_free_run_rng_seed(Some(20265));
    dyn_sim
        .world
        .bundle_mut()
        .load_ability_value("entry_dyn", &dyn_entry);
    add_enemy_unit(&mut dyn_sim, 1, "vtuber", 200.0, 1);
    add_enemy_unit(&mut dyn_sim, 2, "partner", 50.0, 2);
    add_dummy_hero(&mut dyn_sim, 3, "hero", 3);
    dyn_sim.set_enemy_ai_json("vtuber", &dyn_ai).unwrap();
    dyn_sim.world.pause_enemy_targets(true).unwrap();
    let pt = expect_enemy_target_chance(&mut dyn_sim);
    assert_eq!(
        pt.candidates
            .iter()
            .map(|c| c.value.as_str())
            .collect::<Vec<_>>(),
        ["vtuber", "partner"]
    );
    assert!(pt
        .candidates
        .iter()
        .all(|c| (c.probability - 0.5).abs() < 1e-12));
}

// ---------------------------------------------------------------------------
// 6. All 11 invalid/dead entity kinds excluded even with filter mod + spawn_seq order
// ---------------------------------------------------------------------------
#[test]
fn friend_select_excludes_all_invalid_and_dead_dark_team_entities_and_respects_spawn_seq() {
    let entry_doc = record_target_ability(None);
    let skill_cfg = json!({
        "Name": "Skill01",
        "UseType": "SelectEntity",
        "TargetInfo": {
            "TargetType": "FriendSelect",
            "TargetFilter": {
                "$type": "RPG.GameCore.TargetSequence",
                "Sequence": [
                    {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
                    {
                        "$type": "RPG.GameCore.TargetFilter",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByIsContainModifier",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                            "ModifierName": {"Value": "Test_Filter_Mod"}
                        }
                    }
                ]
            }
        },
        "EntryAbility": "entry_filter"
    });
    let ai_doc = json!({
        "DecisionList": [{
            "$type": "RPG.GameCore.AIDecisionConfig",
            "DecisionName": "Act",
            "RootTask": {
                "$type": "RPG.GameCore.SequenceConfig",
                "TaskList": [{"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill01"}]
            },
            "ConsiderAxisList": [{
                "$type": "RPG.GameCore.CheckPredicateAxis",
                "Predicate": {
                    "$type": "RPG.GameCore.ByCompareDynamicValue",
                    "DynamicKey": {"Value": "AIFlag"},
                    "ContextScope": "TargetEntity",
                    "CompareType": "Equal",
                    "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                },
                "SuccessScore": {"Value": 1}
            }]
        }]
    });
    let (ai_json, _) =
        compile_memory_monster_ai(skill_cfg, ai_doc, "entry_filter", entry_doc.clone());

    let build = |early_seq: usize, late_seq: usize| {
        let mut sim = TurnSimulator::new();
        sim.world.set_free_run_rng_seed(Some(20266));
        sim.world
            .bundle_mut()
            .load_ability_value("entry_filter", &entry_doc);
        sim.world
            .bundle_mut()
            .load_global_modifier_value("Test_Filter_Mod", &json!({}));

        add_enemy_unit(&mut sim, 1, "caster", 200.0, 1);
        add_enemy_unit(&mut sim, 2, "valid_early", 50.0, early_seq);
        add_enemy_unit(&mut sim, 3, "valid_late", 50.0, late_seq);

        let invalids: [(&str, fn(&mut Entity)); 10] = [
            ("dead", |e| e.current_hp = 0.0),
            ("vm_limbo", |e| e.vm_limbo_pending = true),
            ("revive_limbo", |e| {
                e.current_hp = 0.0;
                e.in_revivable_limbo = true;
            }),
            ("departed", |e| e.is_departed = true),
            ("removed", |e| e.removed_from_battle = true),
            ("unselectable", |e| e.is_unselectable = true),
            ("off_formation", |e| e.not_in_formation = true),
            ("battle_event", |e| e.is_battle_event = true),
            ("dummy", |e| e.is_dummy = true),
            ("stage_ctrl", |e| e.is_stage_controller = true),
        ];
        for (idx, (name, mutate)) in invalids.into_iter().enumerate() {
            add_enemy_unit(&mut sim, 10 + idx as u32, name, 40.0, 100 + idx);
            mutate(sim.world.get_entity_mut(name).unwrap());
            sim.world
                .grant_modifier_simple(name, "caster", "Test_Filter_Mod")
                .unwrap();
        }
        add_dummy_hero(&mut sim, 30, "hero", 200);
        sim.world
            .grant_modifier_simple("hero", "caster", "Test_Filter_Mod")
            .unwrap();
        sim.world
            .grant_modifier_simple("valid_early", "caster", "Test_Filter_Mod")
            .unwrap();
        sim.world
            .grant_modifier_simple("valid_late", "caster", "Test_Filter_Mod")
            .unwrap();

        sim.set_enemy_ai_json("caster", &ai_json).unwrap();
        sim.world.pause_enemy_targets(true).unwrap();
        sim
    };

    let mut sim_a = build(10, 20);
    let pt_a = expect_enemy_target_chance(&mut sim_a);
    assert_eq!(
        pt_a.candidates
            .iter()
            .map(|c| c.value.as_str())
            .collect::<Vec<_>>(),
        ["valid_early", "valid_late"]
    );
    assert!(pt_a
        .candidates
        .iter()
        .all(|c| (c.probability - 0.5).abs() < 1e-12));

    // Reversing spawn_seq must reorder candidates without changing entity vector order.
    let mut sim_b = build(30, 5);
    let pt_b = expect_enemy_target_chance(&mut sim_b);
    assert_eq!(
        pt_b.candidates
            .iter()
            .map(|c| c.value.as_str())
            .collect::<Vec<_>>(),
        ["valid_late", "valid_early"]
    );
}

// ---------------------------------------------------------------------------
// 7. Empty filter, stale/illegal ai_picked, and Charm override fail closed
// ---------------------------------------------------------------------------
#[test]
fn friend_select_empty_filter_stale_ai_picked_and_charm_fail_closed() {
    let entry_doc = record_target_ability(None);
    let filter_cfg = json!({
        "Name": "Skill01",
        "UseType": "SelectEntity",
        "TargetInfo": {
            "TargetType": "FriendSelect",
            "TargetFilter": {
                "$type": "RPG.GameCore.TargetSequence",
                "Sequence": [
                    {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
                    {
                        "$type": "RPG.GameCore.TargetFilter",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByIsContainModifier",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                            "ModifierName": {"Value": "Monster_W5_Ripper_00_Passive"}
                        }
                    }
                ]
            }
        },
        "EntryAbility": "entry_neg"
    });
    let ai_doc = json!({
        "DecisionList": [{
            "$type": "RPG.GameCore.AIDecisionConfig",
            "DecisionName": "Act",
            "RootTask": {
                "$type": "RPG.GameCore.SequenceConfig",
                "TaskList": [{"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill01"}]
            },
            "ConsiderAxisList": [{
                "$type": "RPG.GameCore.CheckPredicateAxis",
                "Predicate": {
                    "$type": "RPG.GameCore.ByCompareDynamicValue",
                    "DynamicKey": {"Value": "AIFlag"},
                    "ContextScope": "TargetEntity",
                    "CompareType": "Equal",
                    "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                },
                "SuccessScore": {"Value": 1}
            }]
        }]
    });
    let (ai_json, _) =
        compile_memory_monster_ai(filter_cfg, ai_doc, "entry_neg", entry_doc.clone());

    // Subcase A: Nobody holds Monster_W5_Ripper_00_Passive -> fail closed, no fallback.
    let mut empty = TurnSimulator::new();
    empty.world.set_free_run_rng_seed(Some(20267));
    empty
        .world
        .bundle_mut()
        .load_ability_value("entry_neg", &entry_doc);
    empty
        .world
        .bundle_mut()
        .load_global_modifier_value("Monster_W5_Ripper_00_Passive", &json!({}));
    add_enemy_unit(&mut empty, 1, "caster", 200.0, 1);
    add_enemy_unit(&mut empty, 2, "ally1", 50.0, 2);
    add_enemy_unit(&mut empty, 3, "ally2", 50.0, 3);
    add_dummy_hero(&mut empty, 4, "hero", 4);
    empty.set_enemy_ai_json("caster", &ai_json).unwrap();
    let err = empty
        .advance_strict(5)
        .expect_err("empty FriendSelect filter must fail closed");
    assert!(err.contains("empty or stale FriendSelect"), "got {err}");
    assert_eq!(empty.world.random_cursor(), 0);
    assert!(chosen_targets(&empty, "caster").is_empty());

    // Subcase B: Active charm_target_override fails closed even with valid filter target.
    let mut charmed = TurnSimulator::new();
    charmed.world.set_free_run_rng_seed(Some(20267));
    charmed
        .world
        .bundle_mut()
        .load_ability_value("entry_neg", &entry_doc);
    charmed
        .world
        .bundle_mut()
        .load_global_modifier_value("Monster_W5_Ripper_00_Passive", &json!({}));
    add_enemy_unit(&mut charmed, 1, "caster", 200.0, 1);
    add_enemy_unit(&mut charmed, 2, "boss", 50.0, 2);
    add_dummy_hero(&mut charmed, 3, "hero", 3);
    charmed
        .world
        .grant_modifier_simple("boss", "boss", "Monster_W5_Ripper_00_Passive")
        .unwrap();
    charmed.world.charm_target_override = Some("boss".into());
    charmed.set_enemy_ai_json("caster", &ai_json).unwrap();
    let err = charmed
        .advance_strict(5)
        .expect_err("Charm override on FriendSelect must fail closed");
    assert!(err.contains("Charm"), "got {err}");
    assert_eq!(charmed.world.random_cursor(), 0);

    // Subcase C: Stale/illegal ai_picked (preselected target outside legal pool) fails closed.
    let mut stale = TurnSimulator::new();
    stale.world.set_free_run_rng_seed(Some(20267));
    stale
        .world
        .bundle_mut()
        .load_ability_value("entry_neg", &entry_doc);
    stale
        .world
        .bundle_mut()
        .load_global_modifier_value("Monster_W5_Ripper_00_Passive", &json!({}));
    add_enemy_unit(&mut stale, 1, "caster", 200.0, 1);
    add_enemy_unit(&mut stale, 2, "boss", 50.0, 2);
    add_enemy_unit(&mut stale, 3, "unmarked", 50.0, 3);
    add_dummy_hero(&mut stale, 4, "hero", 4);
    stale
        .world
        .grant_modifier_simple("boss", "boss", "Monster_W5_Ripper_00_Passive")
        .unwrap();
    stale.set_enemy_ai_json("caster", &ai_json).unwrap();
    // Inject a stale preselection ("unmarked" lacks the filter modifier) on a direct Skill01 turn.
    stale
        .enemy_ai_states
        .get_mut("caster")
        .unwrap()
        .ai_selected_targets
        .push("unmarked".into());
    // Wait: run_enemy_actions clears ai_selected_targets at decision start; instead test via
    // SelectAISkillTarget whose selector is empty/disjoint with TargetFilter or UseSkill directly
    // when the target is removed mid-decision: attach a Modifier that departs the selected ally!
    let ai_stale_decision = json!({
        "DecisionList": [{
            "$type": "RPG.GameCore.AIDecisionConfig",
            "DecisionName": "Act",
            "RootTask": {
                "$type": "RPG.GameCore.SequenceConfig",
                "TaskList": [
                    {
                        "$type": "RPG.GameCore.SelectAISkillTarget",
                        "SkillName": "Skill01",
                        "Selector": {
                            "$type": "RPG.GameCore.AITaskTargetTypeSelector",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllTeamMember"}
                        }
                    },
                    {
                        "$type": "RPG.GameCore.RemoveModifier",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllTeamMember"},
                        "ModifierName": {"Value": "Monster_W5_Ripper_00_Passive"}
                    },
                    {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill01"}
                ]
            },
            "ConsiderAxisList": [{
                "$type": "RPG.GameCore.CheckPredicateAxis",
                "Predicate": {
                    "$type": "RPG.GameCore.ByCompareDynamicValue",
                    "DynamicKey": {"Value": "AIFlag"},
                    "ContextScope": "TargetEntity",
                    "CompareType": "Equal",
                    "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                },
                "SuccessScore": {"Value": 1}
            }]
        }]
    });
    let (stale_ai_json, _) = compile_memory_monster_ai(
        json!({
            "Name": "Skill01",
            "UseType": "SelectEntity",
            "TargetInfo": {
                "TargetType": "FriendSelect",
                "TargetFilter": {
                    "$type": "RPG.GameCore.TargetSequence",
                    "Sequence": [
                        {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
                        {
                            "$type": "RPG.GameCore.TargetFilter",
                            "Predicate": {
                                "$type": "RPG.GameCore.ByIsContainModifier",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                                "ModifierName": {"Value": "Monster_W5_Ripper_00_Passive"}
                            }
                        }
                    ]
                }
            },
            "EntryAbility": "entry_neg"
        }),
        ai_stale_decision,
        "entry_neg",
        entry_doc,
    );
    stale.set_enemy_ai_json("caster", &stale_ai_json).unwrap();
    let err = stale
        .advance_strict(5)
        .expect_err("stale ai_picked invalidated before UseSkill must fail closed");
    assert!(err.contains("empty or stale FriendSelect"), "got {err}");
    assert_eq!(stale.world.random_cursor(), 0);
}

// ---------------------------------------------------------------------------
// 8. Negative anti-masking: compiler & runtime reject ComplexSkillAI, unknown TargetInfo keys,
//    UsableConditions, non-SelectEntity UseType, malformed types, and stochastic TargetFilter
// ---------------------------------------------------------------------------
#[test]
fn friend_select_compiler_rejects_complex_ai_unknown_target_info_and_stochastic_filter() {
    let entry_doc = record_target_ability(None);
    let ai_doc = json!({
        "DecisionList": [{
            "$type": "RPG.GameCore.AIDecisionConfig",
            "DecisionName": "Act",
            "RootTask": {
                "$type": "RPG.GameCore.SequenceConfig",
                "TaskList": [{"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill01"}]
            },
            "ConsiderAxisList": [{
                "$type": "RPG.GameCore.CheckPredicateAxis",
                "Predicate": {
                    "$type": "RPG.GameCore.ByCompareDynamicValue",
                    "DynamicKey": {"Value": "AIFlag"},
                    "ContextScope": "TargetEntity",
                    "CompareType": "Equal",
                    "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                },
                "SuccessScore": {"Value": 1}
            }]
        }]
    });

    let rejected_configs: [(&str, Value); 6] = [
        (
            "complex_skill_ai",
            json!({
                "Name": "Skill01",
                "UseType": "SelectEntity",
                "TargetInfo": {"TargetType": "FriendSelect"},
                "ComplexSkillAI": {"Groups": [{"GroupName": "Unknown"}]},
                "EntryAbility": "entry_bad"
            }),
        ),
        (
            "unknown_target_info_key",
            json!({
                "Name": "Skill01",
                "UseType": "SelectEntity",
                "TargetInfo": {"TargetType": "FriendSelect", "UnknownSelectionRule": true},
                "EntryAbility": "entry_bad"
            }),
        ),
        (
            "usable_conditions_present",
            json!({
                "Name": "Skill01",
                "UseType": "SelectEntity",
                "TargetInfo": {"TargetType": "FriendSelect"},
                "UsableConditions": [{"UsableCondition": {"$type": "RPG.GameCore.ByCompareDynamicValue"}}],
                "EntryAbility": "entry_bad"
            }),
        ),
        (
            "non_select_entity_use_type",
            json!({
                "Name": "Skill01",
                "UseType": "AutoUse",
                "TargetInfo": {"TargetType": "FriendSelect"},
                "EntryAbility": "entry_bad"
            }),
        ),
        (
            "non_bool_avoid_self",
            json!({
                "Name": "Skill01",
                "UseType": "SelectEntity",
                "TargetInfo": {"TargetType": "FriendSelect", "AvoidSelf": "yes"},
                "EntryAbility": "entry_bad"
            }),
        ),
        (
            "non_object_target_filter",
            json!({
                "Name": "Skill01",
                "UseType": "SelectEntity",
                "TargetInfo": {"TargetType": "FriendSelect", "TargetFilter": "AllDarkTeam"},
                "EntryAbility": "entry_bad"
            }),
        ),
    ];

    for (label, cfg) in rejected_configs {
        let (ai_json, compiled) =
            compile_memory_monster_ai(cfg, ai_doc.clone(), "entry_bad", entry_doc.clone());
        assert_eq!(
            compiled["skills_by_key"]["Skill01"]["plain_friend_select"], false,
            "case {label} must NOT compile as plain_friend_select"
        );
        let mut sim = TurnSimulator::new();
        sim.world.set_free_run_rng_seed(Some(20268));
        sim.world
            .bundle_mut()
            .load_ability_value("entry_bad", &entry_doc);
        add_enemy_unit(&mut sim, 1, "caster", 200.0, 1);
        add_enemy_unit(&mut sim, 2, "ally", 50.0, 2);
        add_dummy_hero(&mut sim, 3, "hero", 3);
        sim.set_enemy_ai_json("caster", &ai_json).unwrap();
        let err = sim
            .advance_strict(5)
            .expect_err(&format!("case {label} must fail closed at runtime"));
        assert!(
            err.contains("unresolved FriendSelect"),
            "case {label}: expected unresolved FriendSelect, got {err}"
        );
        assert_eq!(sim.world.random_cursor(), 0);
    }

    // Stochastic TargetFilter (contains TargetShuffle) must fail closed at probe_targets.
    let stochastic_cfg = json!({
        "Name": "Skill01",
        "UseType": "SelectEntity",
        "TargetInfo": {
            "TargetType": "FriendSelect",
            "TargetFilter": {
                "$type": "RPG.GameCore.TargetSequence",
                "Sequence": [
                    {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
                    {"$type": "RPG.GameCore.TargetShuffle"}
                ]
            }
        },
        "EntryAbility": "entry_stochastic"
    });
    let (stoch_ai, _) = compile_memory_monster_ai(
        stochastic_cfg,
        ai_doc,
        "entry_stochastic",
        entry_doc.clone(),
    );
    let mut sim = TurnSimulator::new();
    sim.world.set_free_run_rng_seed(Some(20268));
    sim.world
        .bundle_mut()
        .load_ability_value("entry_stochastic", &entry_doc);
    add_enemy_unit(&mut sim, 1, "caster", 200.0, 1);
    add_enemy_unit(&mut sim, 2, "ally", 50.0, 2);
    add_dummy_hero(&mut sim, 3, "hero", 3);
    sim.set_enemy_ai_json("caster", &stoch_ai).unwrap();
    let err = sim
        .advance_strict(5)
        .expect_err("stochastic TargetFilter must fail closed");
    assert!(err.contains("stochastic AI TargetFilter"), "got {err}");
    assert_eq!(sim.world.random_cursor(), 0);
}

fn wait_or_basic_step(menu: Decision) -> Step {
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
        .unwrap_or_else(|| &menu.legal[0])
        .clone();
    Step {
        anchor: menu.anchor,
        command,
    }
}

// ---------------------------------------------------------------------------
// 9. Real-data Stage 30506021 (Peak King, Wave 3 Ripper 5024010 + RipperPart 5022010)
// ---------------------------------------------------------------------------
#[test]
#[ignore = "requires TBGD 4.8.0"]
fn stage_30506021_real_data_compile_ripper_part_turn_and_smoke() {
    let root = resolve_tbgd_root().expect("TBGD 4.8.0 root required");
    let index = AbilityIndex::load_with_cache(&root, None).expect("load AbilityIndex");
    let mut loader = GameDataLoader::with_ability_index(root, index.into());

    let stage = loader.load_stage(30506021).expect("load stage 30506021");
    let ripper_part = stage
        .summon_monsters
        .get(&5022010)
        .or_else(|| {
            stage
                .waves
                .iter()
                .find_map(|w| w.summon_monsters.get(&5022010))
        })
        .expect("stage 30506021 must include summon 5022010 (RipperPart)");
    let idx = loader.ability_index.as_ref().unwrap().clone();
    let ai_json =
        compile_monster_ai_json(&mut loader.tables, &idx, ripper_part).expect("compile 5022010 AI");
    let ai_val: Value = serde_json::from_str(&ai_json).unwrap();
    let sk01 = &ai_val["skills_by_key"]["Skill01"];
    assert_eq!(sk01["skill_target_type"], "FriendSelect");
    assert_eq!(
        sk01["entry_ability"],
        "Monster_W5_RipperPart_00_Skill01_Phase01"
    );
    assert_eq!(sk01["plain_friend_select"], true);
    assert!(sk01["target_filter"].is_object());

    // Controlled real-data TurnSimulator: real RipperPart AI + real RipperPart Skill01 abilities.
    let mut sim = TurnSimulator::new();
    sim.world.set_free_run_rng_seed(Some(20260305));
    for ab_name in [
        "Monster_W5_RipperPart_00_Skill01_Phase01",
        "Monster_W5_RipperPart_00_Skill01_Phase02",
        "Monster_W5_RipperPart_00_Skill01_Camera",
    ] {
        if let Some(ab) = idx.get_ability(ab_name) {
            sim.world.bundle_mut().load_ability_value(ab_name, ab);
        }
    }
    for mod_name in [
        "Monster_W5_Ripper_00_Passive",
        "Monster_W5_RipperPart_00_Buff",
    ] {
        if let Some(m) = idx.get_global_modifier(mod_name) {
            sim.world
                .bundle_mut()
                .load_global_modifier_value(mod_name, m);
        }
    }
    add_enemy_unit(&mut sim, 1, "Monster_5024010", 60.0, 1);
    add_enemy_unit(&mut sim, 2, "Monster_5022010_1", 110.0, 2);
    add_enemy_unit(&mut sim, 3, "Monster_5022010_2", 50.0, 3);
    add_dummy_hero(&mut sim, 4, "hero", 4);
    sim.world
        .grant_modifier_simple(
            "Monster_5024010",
            "Monster_5024010",
            "Monster_W5_Ripper_00_Passive",
        )
        .unwrap();
    // Seed RipperPart's Buff_MaxLayer / Buff_DamageUpRatio dynamic values.
    sim.world
        .entity_dynamics
        .insert_str("Monster_5022010_1", dotnet_hash("Buff_MaxLayer"), 5.0);
    sim.world.entity_dynamics.insert_str(
        "Monster_5022010_1",
        dotnet_hash("Buff_DamageUpRatio"),
        0.1,
    );
    sim.set_enemy_ai_json("Monster_5022010_1", &ai_json)
        .unwrap();

    sim.world.pause_enemy_targets(true).unwrap();
    let pt = expect_enemy_target_chance(&mut sim);
    assert_eq!(pt.id.actor, "Monster_5022010_1");
    assert_eq!(pt.id.ability, "Monster_W5_RipperPart_00_Skill01_Phase01");
    assert_eq!(pt.candidates.len(), 1);
    assert_eq!(pt.candidates[0].value, "Monster_5024010");
    assert!((pt.candidates[0].probability - 1.0).abs() < 1e-12);
    assert_eq!(sim.resume_strict(&pt.id, None), Ok(None));
    run_one_enemy_turn_direct(&mut sim);
    assert!(sim.world.modifier_engine.has_modifier(
        "Monster_5024010",
        "Monster_W5_RipperPart_00_Buff",
        Some("Monster_5022010_1")
    ));
    assert!(!sim.world.modifier_engine.has_modifier(
        "Monster_5022010_1",
        "Monster_W5_RipperPart_00_Buff",
        None
    ));
    assert!(!sim.world.modifier_engine.has_modifier(
        "Monster_5022010_2",
        "Monster_W5_RipperPart_00_Buff",
        None
    ));

    // Minimal non-blind Session smoke on Stage 30506021 (Peak King, Group 6 / Level 604).
    let input = BattleInput {
        avatars: minimal_non_blind_starter_team(),
        stage_id: 30506021,
        endgame: Endgame::AnomalyArbitration(PeakOptions {
            tier: Tier::King,
            cycle_limit: 7,
            rage_window_cycles: 4,
            reset_cycle_gauge_on_wave_switch: false,
            tag_buff_ids: vec![3033056, 3033041],
            selected_buff_id: Some(3033053),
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
    let seed = 20260305;
    let mut session = Session::new(&input, &mut loader, seed).expect("init stage 30506021");
    let mut steps = 0usize;
    let terminal = loop {
        match session.advance() {
            Boundary::Decision(menu) => {
                session.submit(&wait_or_basic_step(menu)).unwrap();
                steps += 1;
                if steps >= 30 {
                    break false;
                }
            }
            Boundary::Terminal(_) => break true,
            Boundary::Unknown(gap) => {
                panic!("unexpected Unknown on stage 30506021: {}", gap.detail)
            }
            other => panic!("unexpected boundary on stage 30506021: {other:?}"),
        }
    };
    let (review, replay) = replay_axis(&input, &mut loader, session.prefix(), seed);
    assert_eq!(review.consumed, session.prefix().len());
    if !terminal {
        assert!(matches!(review.outcome, Outcome::Exhausted { .. }));
    }
    let replay = replay.expect("replay must succeed");
    assert_eq!(session.trace().random, replay.trace().random);
}

// ---------------------------------------------------------------------------
// 10. Real-data Stage 420502 (AS Xuanlu 202401602 + Twig 202208202 Skill02 & Skill01)
// ---------------------------------------------------------------------------
#[test]
#[ignore = "requires TBGD 4.8.0"]
fn stage_420502_monster_202208202_real_data_compile_and_two_turns() {
    let root = resolve_tbgd_root().expect("TBGD 4.8.0 root required");
    let index = AbilityIndex::load_with_cache(&root, None).expect("load AbilityIndex");
    let mut loader = GameDataLoader::with_ability_index(root, index.into());

    let stage = loader.load_stage(420502).expect("load stage 420502");
    let twig = stage
        .summon_monsters
        .get(&202208202)
        .or_else(|| {
            stage
                .waves
                .iter()
                .find_map(|w| w.summon_monsters.get(&202208202))
        })
        .expect("stage 420502 must include summon 202208202");
    let idx = loader.ability_index.as_ref().unwrap().clone();
    let ai_json =
        compile_monster_ai_json(&mut loader.tables, &idx, twig).expect("compile 202208202 AI");
    let ai_val: Value = serde_json::from_str(&ai_json).unwrap();
    for (sk_key, entry) in [
        ("Skill02", "Monster_W2_Xuanlu_02_Skill02_Phase01_RL"),
        ("Skill01", "Monster_W2_Xuanlu_02_Skill01_Phase01"),
    ] {
        let sk = &ai_val["skills_by_key"][sk_key];
        assert_eq!(sk["skill_target_type"], "FriendSelect");
        assert_eq!(sk["entry_ability"], entry);
        assert_eq!(sk["plain_friend_select"], true);
        assert!(sk["target_filter"].is_object());
    }

    // Controlled TurnSimulator with real 202208202 AI & real Skill02/Skill01 abilities.
    let mut sim = TurnSimulator::new();
    sim.world.set_free_run_rng_seed(Some(20260452));
    for ab_name in [
        "Monster_W2_Xuanlu_02_Skill02_Phase01_RL",
        "Monster_W2_Xuanlu_02_Skill02_Phase02_RL",
        "Monster_W2_Xuanlu_02_Skill02_Camera",
        "Monster_W2_Xuanlu_02_Skill01_Phase01",
        "Monster_W2_Xuanlu_02_Skill01_Phase02",
        "Monster_W2_Xuanlu_02_Skill01_Camera",
    ] {
        if let Some(ab) = idx.get_ability(ab_name) {
            sim.world.bundle_mut().load_ability_value(ab_name, ab);
        }
    }
    // Tag Xuanlu boss with MonsterType_Xuanlu (dotnet_hash == -635409194) before add_entity
    // (matching director.rs spawn setup so TargetEntityView carries the tag).
    assert_eq!(dotnet_hash("MonsterType_Xuanlu"), -635409194);
    let mut xuanlu = Entity::new(EntityId(1), "Monster_202401602", 40.0, 1000.0, true);
    xuanlu.custom_value_tag_hashes.insert(-635409194);
    sim.add_entity(xuanlu, ActorSkillSet::enemy(Vec::new()));
    sim.set_entity_spawn_seq("Monster_202401602", 1);
    add_enemy_unit(&mut sim, 2, "Monster_202208202", 250.0, 2);
    add_dummy_hero(&mut sim, 3, "hero", 3);
    // Seed Skill01 params from real compiled twig data (Buff AttackAddedRatio & LifeTime).
    let sk01_params = twig
        .skills_by_key
        .get("Skill01")
        .map(|s| s.effective_params.as_slice())
        .unwrap_or(&[]);
    let atk_ratio = sk01_params.first().copied().unwrap_or(0.2);
    let buff_lifetime = sk01_params.get(1).copied().unwrap_or(2.0).max(1.0);
    sim.world
        .entity_dynamics
        .insert_str("Monster_202208202", -1468124281, atk_ratio);
    sim.world
        .entity_dynamics
        .insert_str("Monster_202208202", -1472889456, buff_lifetime);
    sim.set_enemy_ai_json("Monster_202208202", &ai_json)
        .unwrap();

    // Turn 1 (AIFlag=1): Skill02 targets strictly self [Monster_202208202] -> attaches Counter_RL.
    sim.world.pause_enemy_targets(true).unwrap();
    let pt1 = expect_enemy_target_chance(&mut sim);
    assert_eq!(pt1.id.actor, "Monster_202208202");
    assert_eq!(pt1.id.ability, "Monster_W2_Xuanlu_02_Skill02_Phase01_RL");
    assert_eq!(pt1.candidates.len(), 1);
    assert_eq!(pt1.candidates[0].value, "Monster_202208202");
    assert!((pt1.candidates[0].probability - 1.0).abs() < 1e-12);
    assert_eq!(sim.resume_strict(&pt1.id, None), Ok(None));

    // Turn 2 (AIFlag=2): Skill01 targets strictly [Monster_202401602] -> attaches Buff.
    let pt2 = expect_enemy_target_chance(&mut sim);
    assert_eq!(sim.enemy_ai_states["Monster_202208202"].ai_flag, 2);
    assert!(sim.world.modifier_engine.has_modifier(
        "Monster_202208202",
        "MMonster_W2_Xuanlu_02_Counter_RL",
        Some("Monster_202208202")
    ));
    assert!(!sim.world.modifier_engine.has_modifier(
        "Monster_202401602",
        "MMonster_W2_Xuanlu_02_Counter_RL",
        None
    ));
    assert_eq!(pt2.id.actor, "Monster_202208202");
    assert_eq!(pt2.id.ability, "Monster_W2_Xuanlu_02_Skill01_Phase01");
    assert_eq!(pt2.candidates.len(), 1);
    assert_eq!(pt2.candidates[0].value, "Monster_202401602");
    assert!((pt2.candidates[0].probability - 1.0).abs() < 1e-12);
    assert_eq!(sim.resume_strict(&pt2.id, None), Ok(None));

    // Let Turn 2 complete before checking buff attachment.
    let _ = sim.advance_strict(5).unwrap();
    assert!(sim.world.modifier_engine.has_modifier(
        "Monster_202401602",
        "MMonster_W2_Xuanlu_02_Buff",
        Some("Monster_202208202")
    ));
    assert!(!sim.world.modifier_engine.has_modifier(
        "Monster_202208202",
        "MMonster_W2_Xuanlu_02_Buff",
        None
    ));
}
