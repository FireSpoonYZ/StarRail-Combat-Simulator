//! Isolated acceptance tests for preserved fail-closed refusal gates:
//! - Cat 6: `STAT_Crazy` (`MCommon_CTRL_Crazy`, `Monster_SW_Minion01_01_CTRL_Crazy`)
//! - Cat 9: `AIComplexSkillAISelector` (`BattleEvent20030_Ultra` verified envelope & refusals)
//!
//! All expectations are derived strictly from raw 4.8.0 game data and public
//! `hsr_data` / `hsr_kernel` contracts. Zero blind-test setups or seeds are used.

use hsr_data::{
    compile_monster_ai_json, AbilityIndex, CompiledMonsterSkillSpec, CompiledMonsterSpec,
    ExcelTables, GameDataLoader, MemoryDataStore,
};
use hsr_kernel::{
    entity::{Entity, EntityId},
    priority_table::ActionKind,
    simulator::{
        strict::{Advance, Command, Window},
        ActorSkillSet, TurnSimulator,
    },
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

fn add_synthetic_hero(
    sim: &mut TurnSimulator,
    id: u32,
    avatar_id: u32,
    name: &str,
    speed: f64,
    max_hp: f64,
    energy: f64,
    spawn_seq: usize,
) {
    let mut hero = Entity::new(EntityId(id), name, speed, max_hp, false);
    hero.avatar_id = avatar_id;
    hero.energy = energy;
    hero.max_energy = 100.0;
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

fn add_synthetic_enemy(sim: &mut TurnSimulator, id: u32, name: &str, speed: f64, spawn_seq: usize) {
    let enemy = Entity::new(EntityId(id), name, speed, 5000.0, true);
    sim.add_entity(enemy, ActorSkillSet::enemy(Vec::new()));
    sim.set_entity_spawn_seq(name, spawn_seq);
}

// ---------------------------------------------------------------------------
// Cat 6 — STAT_Crazy fail-closed refusal gate anti-regression
// Grounded in Config/ConfigGlobalModifier/GlobalModifier_Common_Specific.json
// (MCommon_CTRL_Crazy, StatusID 30020029) & Monster_SW_Minion01_01_CTRL_Crazy.
// ---------------------------------------------------------------------------
#[test]
fn stat_crazy_preserves_fail_closed_unresolved_target_gate() {
    let mut sim = TurnSimulator::new();
    sim.world.set_free_run_rng_seed(Some(202661));
    sim.world.sp.current_sp = 3;

    // Exact raw behavior flags + Ultra disable from MCommon_CTRL_Crazy.
    sim.world.bundle_mut().load_global_modifier_value(
        "MCommon_CTRL_Crazy",
        &json!({
            "LifeStepMoment": "ModifierPhase1End",
            "BehaviorFlagList": ["STAT_Crazy", "Crazy", "AvatarBreak", "STAT_CTRL", "DispelPriorityHigh"],
            "_CallbackList": [{
                "Event": "OnStack",
                "CallbackConfig": [{
                    "$type": "RPG.GameCore.AttachSkillTypeDisable",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                    "Types": ["Ultra"]
                }]
            }]
        }),
    );

    add_synthetic_hero(&mut sim, 1, 1001, "afflicted", 200.0, 2000.0, 100.0, 1);
    add_synthetic_hero(&mut sim, 2, 1002, "teammate", 50.0, 2000.0, 100.0, 2);
    add_synthetic_enemy(&mut sim, 3, "enemy_a", 40.0, 3);
    add_synthetic_enemy(&mut sim, 4, "enemy_b", 40.0, 4);

    sim.world
        .grant_modifier_simple("afflicted", "enemy_a", "MCommon_CTRL_Crazy")
        .unwrap();

    // Opening window offers teammate's Ult + Wait, NEVER afflicted's Ult (STAT_CTRL + Ultra disabled).
    let opening = match sim.advance_strict(10).expect("expected Opening window") {
        Advance::Decision(d) => d,
        other => panic!("expected Opening Decision, got {other:?}"),
    };
    assert_eq!(opening.anchor.window, Window::Opening);
    assert!(opening.legal.contains(&Command::Wait));
    assert!(opening.legal.iter().any(|c| matches!(
        c,
        Command::Cast {
            actor,
            kind: ActionKind::Ultimate,
            ..
        } if actor == "teammate"
    )));
    assert!(!opening.legal.iter().any(|c| matches!(
        c,
        Command::Cast { actor, .. } if actor == "afflicted"
    )));
    sim.submit_strict(&opening.anchor, &Command::Wait).unwrap();

    // Afflicted actor's turn MUST NOT open Window::Primary; it opens Window::BeforeAction instead.
    let before = match sim
        .advance_strict(10)
        .expect("expected BeforeAction window")
    {
        Advance::Decision(d) => d,
        other => panic!("expected BeforeAction Decision, got {other:?}"),
    };
    assert_eq!(before.anchor.actor, "afflicted");
    assert_eq!(before.anchor.window, Window::BeforeAction);
    assert_ne!(before.anchor.window, Window::Primary);
    assert!(!before.legal.iter().any(|c| matches!(
        c,
        Command::Cast { actor, .. } if actor == "afflicted"
    )));

    // Compare direct vs paused_enemy_targets parity on Automatic refusal.
    let mut paused = sim.clone();
    paused.world.pause_enemy_targets(true).unwrap();

    for (label, mut branch) in [("direct", sim), ("paused", paused)] {
        branch
            .submit_strict(&before.anchor, &Command::Wait)
            .unwrap();
        let err = branch.advance_strict(10).expect_err(&format!(
            "{label}: STAT_Crazy must fail closed at Automatic"
        ));
        assert!(err.contains("STAT_Crazy"), "{label}: got {err}");
        assert!(branch.world.pending_random().is_none());
        assert_eq!(branch.world.random_cursor(), 0);
        assert!(branch.turn_log.is_empty());

        let unresolved = branch
            .world
            .unresolved_target()
            .expect("STAT_Crazy must populate unresolved_target");
        assert_eq!(unresolved.selector, "STAT_Crazy");
        assert_eq!(unresolved.id.actor, "afflicted");
        let cand_names: Vec<&str> = unresolved
            .candidates
            .iter()
            .map(|c| c.entity.as_str())
            .collect();
        assert_eq!(cand_names, ["enemy_a", "enemy_b"]);
        assert!(unresolved
            .candidates
            .iter()
            .all(|c| c.probability.is_none()));
        // Zero arbitrary damage dealt to enemies or allies.
        assert_eq!(
            branch.world.get_entity("enemy_a").unwrap().current_hp,
            5000.0
        );
        assert_eq!(
            branch.world.get_entity("enemy_b").unwrap().current_hp,
            5000.0
        );
        assert_eq!(
            branch.world.get_entity("teammate").unwrap().current_hp,
            2000.0
        );
    }
}

#[test]
fn stat_crazy_sw_minion_variant_also_fails_closed() {
    let mut sim = TurnSimulator::new();
    sim.world.set_free_run_rng_seed(Some(202662));
    sim.world.bundle_mut().load_global_modifier_value(
        "Monster_SW_Minion01_01_CTRL_Crazy",
        &json!({
            "LifeStepMoment": "ModifierPhase1End",
            "BehaviorFlagList": ["STAT_Crazy", "Crazy", "AvatarBreak", "STAT_CTRL"],
            "_CallbackList": [{
                "Event": "OnStack",
                "CallbackConfig": [{
                    "$type": "RPG.GameCore.AttachSkillTypeDisable",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                    "Types": ["Skill", "Ultra"]
                }]
            }]
        }),
    );

    add_synthetic_hero(&mut sim, 1, 1001, "afflicted", 200.0, 2000.0, 0.0, 1);
    add_synthetic_enemy(&mut sim, 2, "enemy_a", 40.0, 2);
    sim.world
        .grant_modifier_simple("afflicted", "enemy_a", "Monster_SW_Minion01_01_CTRL_Crazy")
        .unwrap();

    let err = sim
        .advance_strict(10)
        .expect_err("Monster_SW_Minion01_01_CTRL_Crazy must fail closed");
    assert!(err.contains("STAT_Crazy"), "got {err}");
    assert_eq!(
        sim.world.unresolved_target().unwrap().selector,
        "STAT_Crazy"
    );
    assert_eq!(sim.world.random_cursor(), 0);
    assert!(sim.turn_log.is_empty());
}

// ---------------------------------------------------------------------------
// Cat 9 — AIComplexSkillAISelector (BattleEvent20030_Ultra) verified envelope
//         and fail-closed refusal gates
// Grounded in Config/ConfigCharacter/Monster/Monster_W5_Gluttony_02_Config.json:Skill03
// and Config/ConfigAI/ComplexSkillAIGlobalGroup/BattleEvent/Avatar_BattleEvent20030_ComplexSkillAI.json
// ---------------------------------------------------------------------------
fn battle_event_20030_complex_ai_json() -> Value {
    json!({
        "GroupsMap": {
            "BattleEvent20030_Ultra": {
                "Factors": [
                    {
                        "Source": {
                            "$type": "RPG.GameCore.ComplexSkillAISourcePropertyFormation",
                            "ValueList": [{"ValueName": "CurrentHP", "Property": "CurrentHP"}],
                            "Expression": {
                                "IsDynamic": true,
                                "PostfixExpr": {"OpCodes": "AQAR", "FixedValues": [], "DynamicHashes": [244246377]}
                            }
                        },
                        "Mapper": {
                            "$type": "RPG.GameCore.ComplexSkillAIMapperMultiRange",
                            "Ranges": [{"ymin": {"Value": 1}, "xmax": {"Value": 100000}, "ymax": {"Value": 100000}}]
                        }
                    },
                    {
                        "Source": {
                            "$type": "RPG.GameCore.ComplexSkillAISourcePropertyFormation",
                            "ValueList": [{"ValueName": "Shield", "Property": "Shield"}],
                            "Expression": {
                                "IsDynamic": true,
                                "PostfixExpr": {"OpCodes": "AQAR", "FixedValues": [], "DynamicHashes": [-239767697]}
                            }
                        },
                        "Mapper": {
                            "$type": "RPG.GameCore.ComplexSkillAIMapperMultiRange",
                            "Ranges": [{"ymin": {"Value": 1}, "xmax": {"Value": 100000}, "ymax": {"Value": 100000}}]
                        }
                    }
                ]
            }
        }
    })
}

fn compile_gluttony_skill03_ai(group_name: &str, selector_source: &str) -> (String, Value) {
    let cfg_path = "Config/ConfigCharacter/Monster/Synthetic_Gluttony_Config.json";
    let ai_path = "Config/ConfigAI/Synthetic_Gluttony_AI.json";
    let group_path =
        "Config/ConfigAI/ComplexSkillAIGlobalGroup/BattleEvent/Avatar_BattleEvent20030_ComplexSkillAI.json";
    let entry_doc = json!({
        "TargetInfo": {"TargetType": "SkillTargetEntityList"},
        "OnStart": [{
            "$type": "RPG.GameCore.SetDynamicEntityParam",
            "ReadTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
            "ParamTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
            "DynamicKey": "chosen"
        }]
    });

    let mut store = MemoryDataStore::new();
    store.insert_json(group_path, battle_event_20030_complex_ai_json());
    store.insert_json(
        cfg_path,
        json!({
            "SkillList": [{
                "Name": "Skill03",
                "SkillType": "Skill",
                "UseType": "SelectEntity",
                "TargetInfo": {"TargetType": "EnemySelect", "AllowEnemyServant": "Forbidden"},
                "ComplexSkillAI": {
                    "SkillBasicPower": {"Value": 90},
                    "Groups": [{
                        "$type": "RPG.GameCore.ComplexSkillAIFactorGroupWeight",
                        "GroupName": group_name
                    }]
                },
                "EntryAbility": "Synthetic_Gluttony_Skill03"
            }],
            "CustomValues": {"AIFlag": 1}
        }),
    );
    store.insert_json(
        ai_path,
        json!({
            "DecisionList": [{
                "$type": "RPG.GameCore.AIDecisionConfig",
                "DecisionName": "Grab",
                "RootTask": {
                    "$type": "RPG.GameCore.SequenceConfig",
                    "TaskList": [
                        {
                            "$type": "RPG.GameCore.SelectAISkillTarget",
                            "SkillName": "Skill03",
                            "Selector": {
                                "$type": "RPG.GameCore.AIComplexSkillAISelector",
                                "UseSourceInSkillConfig": selector_source
                            }
                        },
                        {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill03"}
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
        }),
    );

    let mut tables = ExcelTables::from_memory(store);
    let mut index = AbilityIndex::default();
    index
        .abilities
        .insert("Synthetic_Gluttony_Skill03".into(), entry_doc);
    index
        .abilities
        .insert("Synthetic_Gluttony_Passive".into(), json!({"OnStart": []}));
    let mut skills_by_key = FxHashMap::default();
    skills_by_key.insert(
        "Skill03".into(),
        CompiledMonsterSkillSpec {
            skill_id: 503501203,
            trigger_key: "Skill03".into(),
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
        monster_id: 503501202,
        monster_template_id: 5035012,
        name: "SyntheticGluttony".into(),
        rank: "BigBoss".into(),
        level: 100,
        hard_level_group: 3,
        elite_group: 0,
        initial_delay_ratio: 1.0,
        initial_distance: 10000.0,
        stance_count: 1,
        hp: 10000.0,
        raw_hp: 10000.0,
        atk: 100.0,
        def_: 100.0,
        speed: 200.0,
        toughness: 100.0,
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
        ability_list: vec!["Synthetic_Gluttony_Passive".into()],
        battle_events: Vec::new(),
        custom_value_tags: Vec::new(),
        override_ai_skill_sequence: Vec::new(),
    };
    let ai_str = compile_monster_ai_json(&mut tables, &index, &monster).unwrap();
    let ai_val: Value = serde_json::from_str(&ai_str).unwrap();
    assert_eq!(ai_val["has_one_more"], false);
    (ai_str, ai_val)
}

fn gluttony_world(ai_json: &str) -> TurnSimulator {
    let mut sim = TurnSimulator::new();
    sim.world.set_free_run_rng_seed(Some(202691));
    sim.world.bundle_mut().load_ability_value(
        "Synthetic_Gluttony_Skill03",
        &json!({
            "TargetInfo": {"TargetType": "SkillTargetEntityList"},
            "OnStart": [{
                "$type": "RPG.GameCore.SetDynamicEntityParam",
                "ReadTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                "ParamTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                "DynamicKey": "chosen"
            }]
        }),
    );
    add_synthetic_enemy(&mut sim, 1, "gluttony", 110.0, 1);
    add_synthetic_hero(&mut sim, 2, 1001, "a", 100.0, 10000.0, 0.0, 2);
    add_synthetic_hero(&mut sim, 3, 1002, "b", 40.0, 3000.0, 0.0, 3);
    add_synthetic_hero(&mut sim, 4, 1009, "c", 30.0, 3000.0, 0.0, 4);
    add_synthetic_hero(&mut sim, 5, 1105, "pet", 20.0, 50000.0, 0.0, 5);
    add_synthetic_hero(&mut sim, 6, 1110, "departed", 10.0, 50000.0, 0.0, 6);
    sim.world.get_entity_mut("pet").unwrap().is_memosprite = true;
    sim.world.get_entity_mut("departed").unwrap().is_departed = true;
    sim.set_enemy_ai_json("gluttony", ai_json).unwrap();
    sim
}

#[test]
fn complex_skill_ai_hp_shield_verified_envelope_selects_unique_max_and_forbids_servants() {
    let (ai_json, compiled) = compile_gluttony_skill03_ai("BattleEvent20030_Ultra", "Skill03");
    assert_eq!(
        compiled["skills_by_key"]["Skill03"]["verified_hp_shield_ai"],
        true
    );
    assert_eq!(
        compiled["skills_by_key"]["Skill03"]["allow_enemy_servant"],
        "Forbidden"
    );

    // a: MaxHP=10000 but CurrentHP=1000; b: CurrentHP=2500; c: CurrentHP=2000 + Shield=800 (=2800).
    // pet (50000 HP, memosprite) & departed (50000 HP) must be excluded.
    let mut sim = gluttony_world(&ai_json);
    sim.world.get_entity_mut("a").unwrap().current_hp = 1000.0;
    sim.world.get_entity_mut("b").unwrap().current_hp = 2500.0;
    sim.world.get_entity_mut("c").unwrap().current_hp = 2000.0;
    sim.world.get_entity_mut("c").unwrap().shield = 800.0;

    let mut with_shield = sim.clone();
    assert!(matches!(
        with_shield.advance_strict(5).unwrap(),
        Advance::Decision(_)
    ));
    assert_eq!(
        with_shield.world.dynamic_entity_params[&("gluttony".into(), "chosen".into())],
        ["c"]
    );
    let sels = with_shield.world.target_selections();
    assert_eq!(sels.len(), 1);
    assert_eq!(sels[0].candidates.len(), 3); // a, b, c only (pet & departed excluded)
    assert_eq!(sels[0].selected, 2); // c
    assert!(sels[0].candidates.iter().all(|c| c.probability.is_none()));
    assert_eq!(with_shield.world.random_cursor(), 1); // singleton UseSkill draw
    assert!(with_shield.world.unresolved_target().is_none());

    // Without c's shield, live CurrentHP picks b (2500) over a (MaxHP=10000, CurrentHP=1000).
    let mut no_shield = sim.clone();
    no_shield.world.get_entity_mut("c").unwrap().shield = 0.0;
    assert!(matches!(
        no_shield.advance_strict(5).unwrap(),
        Advance::Decision(_)
    ));
    assert_eq!(
        no_shield.world.dynamic_entity_params[&("gluttony".into(), "chosen".into())],
        ["b"]
    );
}

#[test]
fn complex_skill_ai_hp_shield_ties_floor_ceil_and_range_caps_fail_closed() {
    let (ai_json, _) = compile_gluttony_skill03_ai("BattleEvent20030_Ultra", "Skill03");

    let refusal_cases: [(&str, f64, f64, f64, f64); 6] = [
        ("exact_tie_hp_plus_shield", 600.0, 0.0, 500.0, 100.0),
        ("sub_integer_floor_ceil_ambiguity", 600.4, 0.0, 600.2, 0.0),
        ("hp_at_or_above_100000_cap", 100000.0, 0.0, 500.0, 0.0),
        ("hp_below_1_lower_bound", 0.5, 0.0, 500.0, 0.0),
        ("shield_at_or_above_100000_cap", 500.0, 100000.0, 500.0, 0.0),
        ("negative_shield", 500.0, -1.0, 600.0, 0.0),
    ];

    for (label, a_hp, a_sh, b_hp, b_sh) in refusal_cases {
        let mut sim = gluttony_world(&ai_json);
        let a = sim.world.get_entity_mut("a").unwrap();
        a.base_max_hp = a_hp.max(10000.0);
        a.current_hp = a_hp;
        a.shield = a_sh;
        let b = sim.world.get_entity_mut("b").unwrap();
        b.base_max_hp = b_hp.max(3000.0);
        b.current_hp = b_hp;
        b.shield = b_sh;
        sim.world.get_entity_mut("c").unwrap().current_hp = 200.0;

        let err = sim
            .advance_strict(5)
            .expect_err(&format!("{label}: must remain fail-closed"));
        assert!(
            err.contains("AIComplexSkillAISelector") && err.contains("unknown distribution"),
            "{label}: got {err}"
        );
        assert!(
            sim.world.unresolved_target().is_some(),
            "{label}: unresolved_target must be recorded"
        );
        assert_eq!(
            sim.world.random_cursor(),
            0,
            "{label}: cursor must not advance"
        );
        assert!(sim.turn_log.is_empty(), "{label}: no skill may be cast");
    }
}

#[test]
fn complex_skill_ai_hp_shield_taunt_charm_and_unverified_group_fail_closed() {
    let (ai_json, _) = compile_gluttony_skill03_ai("BattleEvent20030_Ultra", "Skill03");

    // 1. Taunt / TargetSelectRestrict on boss OR on candidate fails closed.
    for (label, owner, def) in [
        (
            "boss_taunt",
            "gluttony",
            json!({"BehaviorFlagList": ["Taunt"]}),
        ),
        (
            "boss_restrict",
            "gluttony",
            json!({
                "TargetSelectRestrictType": "EnemySelect",
                "TargetSelectRestrict": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"}
            }),
        ),
        (
            "candidate_taunt",
            "a",
            json!({"BehaviorFlagList": ["Taunt"]}),
        ),
    ] {
        let mut sim = gluttony_world(&ai_json);
        sim.world.get_entity_mut("a").unwrap().current_hp = 500.0;
        sim.world.get_entity_mut("b").unwrap().current_hp = 900.0;
        sim.world.get_entity_mut("c").unwrap().current_hp = 300.0;
        sim.world
            .bundle_mut()
            .load_global_modifier_value("TestRestrict", &def);
        sim.world
            .grant_modifier_simple(owner, "a", "TestRestrict")
            .unwrap();
        let err = sim
            .advance_strict(5)
            .expect_err(&format!("{label}: must fail closed"));
        assert!(err.contains("forced-target"), "{label}: got {err}");
        assert!(sim.world.unresolved_target().is_some());
        assert_eq!(sim.world.random_cursor(), 0);
    }

    // 2. Charm override fails closed.
    let mut charmed = gluttony_world(&ai_json);
    charmed.world.get_entity_mut("a").unwrap().current_hp = 500.0;
    charmed.world.get_entity_mut("b").unwrap().current_hp = 900.0;
    charmed.world.get_entity_mut("c").unwrap().current_hp = 300.0;
    charmed.world.charm_target_override = Some("a".into());
    let err = charmed
        .advance_strict(5)
        .expect_err("Charm on ComplexSkillAI must fail closed");
    assert!(err.contains("forced-target"), "got {err}");
    assert_eq!(charmed.world.random_cursor(), 0);

    // 3. Unverified GroupName or UseSourceInSkillConfig mismatch fails closed.
    for (label, group, source) in [
        ("unknown_group", "UnknownGroup", "Skill03"),
        ("source_mismatch", "BattleEvent20030_Ultra", "Skill99"),
    ] {
        let (bad_ai, compiled) = compile_gluttony_skill03_ai(group, source);
        if group != "BattleEvent20030_Ultra" {
            assert_eq!(
                compiled["skills_by_key"]["Skill03"]["verified_hp_shield_ai"],
                false
            );
        }
        let mut sim = gluttony_world(&bad_ai);
        sim.world.get_entity_mut("a").unwrap().current_hp = 500.0;
        sim.world.get_entity_mut("b").unwrap().current_hp = 900.0;
        sim.world.get_entity_mut("c").unwrap().current_hp = 300.0;
        let err = sim
            .advance_strict(5)
            .expect_err(&format!("{label}: must fail closed"));
        assert!(err.contains("unverified"), "{label}: got {err}");
        assert!(sim.world.unresolved_target().is_some());
        assert_eq!(sim.world.random_cursor(), 0);
    }
}

#[test]
#[ignore = "requires TBGD 4.8.0"]
fn stage_30512021_monster_503501202_real_data_refusal_and_verified_envelope() {
    let root = resolve_tbgd_root().expect("TBGD 4.8.0 root required");
    let index = AbilityIndex::load_with_cache(&root, None).expect("load AbilityIndex");
    let mut loader = GameDataLoader::with_ability_index(root, index.into());

    let stage = loader.load_stage(30512021).expect("load stage 30512021");
    let boss = stage.waves[0]
        .monsters
        .iter()
        .find(|m| m.monster_id == 503501202)
        .expect("stage 30512021 wave 0 must have 503501202");
    let idx = loader.ability_index.as_ref().unwrap().clone();
    let ai_json =
        compile_monster_ai_json(&mut loader.tables, &idx, boss).expect("compile 503501202 AI");
    let ai_val: Value = serde_json::from_str(&ai_json).unwrap();
    let sk03 = &ai_val["skills_by_key"]["Skill03"];
    assert_eq!(sk03["verified_hp_shield_ai"], true);
    assert_eq!(sk03["allow_enemy_servant"], "Forbidden");
    assert_eq!(sk03["skill_target_type"], "EnemySelect");

    // Extract Gluttony's real Skill03 decision and verify unambiguous HP+Shield succeeds
    // while an exact tie fails closed on real compiled Skill03 metadata.
    let mut sim = TurnSimulator::new();
    sim.world.set_free_run_rng_seed(Some(20261204));
    sim.world.bundle_mut().load_ability_value(
        "Monster_W5_Gluttony_00_Skill03_Phase01",
        &json!({
            "TargetInfo": {"TargetType": "SkillTargetEntityList"},
            "OnStart": [{
                "$type": "RPG.GameCore.SetDynamicEntityParam",
                "ReadTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                "ParamTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                "DynamicKey": "chosen"
            }]
        }),
    );
    // Replace Gluttony's decision list with its real Skill03 selector at AIFlag=1 while
    // keeping its exact real compiled skills_by_key["Skill03"] verbatim.
    let mut patched_ai = ai_val.clone();
    patched_ai["has_one_more"] = json!(false);
    patched_ai["decisions"] = json!([{
        "decision_name": "Skill03Direct",
        "ai_flag_condition": 1,
        "use_skills": ["Skill03"],
        "root_task": {
            "$type": "RPG.GameCore.SequenceConfig",
            "TaskList": [
                {
                    "$type": "RPG.GameCore.SelectAISkillTarget",
                    "SkillName": "Skill03",
                    "Selector": {
                        "$type": "RPG.GameCore.AIComplexSkillAISelector",
                        "UseSourceInSkillConfig": "Skill03"
                    }
                },
                {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill03"}
            ]
        },
        "success_score": 1.0
    }]);
    add_synthetic_enemy(&mut sim, 1, "Monster_503501202", 110.0, 1);
    add_synthetic_hero(&mut sim, 2, 1001, "UID_1001", 100.0, 3000.0, 0.0, 2);
    add_synthetic_hero(&mut sim, 3, 1002, "UID_1002", 40.0, 3000.0, 0.0, 3);
    sim.set_enemy_ai_json("Monster_503501202", &patched_ai.to_string())
        .unwrap();

    // Unambiguous winner: UID_1002 (2500 + 800 = 3300 > 2800).
    let mut ok_branch = sim.clone();
    ok_branch
        .world
        .get_entity_mut("UID_1001")
        .unwrap()
        .current_hp = 2800.0;
    ok_branch
        .world
        .get_entity_mut("UID_1002")
        .unwrap()
        .current_hp = 2500.0;
    ok_branch.world.get_entity_mut("UID_1002").unwrap().shield = 800.0;
    assert!(matches!(
        ok_branch.advance_strict(5).unwrap(),
        Advance::Decision(_)
    ));
    assert_eq!(
        ok_branch.world.dynamic_entity_params[&("Monster_503501202".into(), "chosen".into())],
        ["UID_1002"]
    );

    // Exact tie: UID_1001 (3000) == UID_1002 (2500 + 500) -> MUST fail closed.
    let mut tie_branch = sim.clone();
    tie_branch
        .world
        .get_entity_mut("UID_1001")
        .unwrap()
        .current_hp = 3000.0;
    tie_branch
        .world
        .get_entity_mut("UID_1002")
        .unwrap()
        .current_hp = 2500.0;
    tie_branch.world.get_entity_mut("UID_1002").unwrap().shield = 500.0;
    let err = tie_branch
        .advance_strict(5)
        .expect_err("real 503501202 Skill03 tie must fail closed");
    assert!(err.contains("unknown distribution"), "got {err}");
    assert!(tie_branch.world.unresolved_target().is_some());
    assert_eq!(tie_branch.world.random_cursor(), 0);
}
