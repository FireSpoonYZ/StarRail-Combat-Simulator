//! Isolated acceptance tests for Phase 2 Category 1 (`no eligible enemy AI decision`).
//!
//! All expected behaviors and assertions are derived strictly from raw TBGD 4.8.0
//! configs (`target/tbg-480`) and existing public kernel/data contracts:
//!   - 1a: `Monster_W2_LycanMecha_00_AI.json` (`Monster_2033010`, MoC `30127041`)
//!   - 1b: `Monster_XP_Elite01_00_AI_IF.json` (`Monster_800302201`, Kafka AS `420271`,
//!         `TriggerParallelAbility` per-entry `Predicate`, `SummonEliteID_1..4`,
//!         `Monster_W3_Dinosaur_01_AI_IF.json`)
//!   - 1c: `Monster_AML_Boss_00_Part2_AI_IF.json` (`Monster_801314501`, AML Boss AS `420291`,
//!         `ConstructBodyPart.IdentifyType`, `PartEntity0..3`)
//!   - 1d: `Monster_W2_Huanlong_00_AI_IF.json` (`Monster_801502202`, Huanlong AS `420212`,
//!         `initial_ai_flag == 0` vs `Vtuber_00` `initial_ai_flag == 1` anti-regression)
//!   - Anti-masking negative tests verifying genuine no-match AI states still fail closed.
//!
//! Zero blind-test configs, builds, or seeds from `setup.json` are referenced.

use hsr_data::{
    collect_monster_blueprint_extras, compile_monster, compile_monster_ai_json, load_stage,
    AbilityIndex, CompiledMonsterSpec, ExcelTables, GameDataLoader, MemoryDataStore,
};
use hsr_kernel::axis::{
    session::{replay_axis, Boundary, Outcome, Session, Step},
    Avatar, BattleInput, ChallengeOptions, Endgame, Training,
};
use hsr_kernel::entity::{Entity, EntityId};
use hsr_kernel::expr::dotnet_hash;
use hsr_kernel::priority_table::ActionKind;
use hsr_kernel::simulator::{
    strict::{Advance, Command, Decision},
    ActorSkillSet, TurnSimulator,
};
use hsr_kernel::stage::enemy_ai::EnemyAISpec;
use hsr_kernel::vm::executor::{BattleWorld, SummonMonsterBlueprint};
use hsr_kernel::vm::target_alias::{resolve_target_alias, ExecutionContext, TargetWorld};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::{json, Value};
use std::path::PathBuf;

// ---------------------------------------------------------------------------
// Shared synthetic & real-data helpers
// ---------------------------------------------------------------------------

fn resolve_tbgd_root() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("HSR_AXIS_DATA") {
        let pb = PathBuf::from(p);
        if pb.join("ExcelOutput").exists() {
            return Some(pb);
        }
    }
    let fallback = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480");
    if fallback.join("ExcelOutput").exists() {
        return Some(fallback);
    }
    None
}

fn non_blind_avatar(id: i64, light_cone_id: i64) -> Avatar {
    Avatar {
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
    }
}

fn starter_team() -> Vec<Avatar> {
    vec![
        non_blind_avatar(1001, 20003), // March 7th
        non_blind_avatar(1002, 20000), // Dan Heng
        non_blind_avatar(1009, 20005), // Asta
        non_blind_avatar(1105, 20001), // Natasha
    ]
}

fn pick_simple_command(menu: &Decision) -> Step {
    if let Some(wait) = menu.legal.iter().find(|c| matches!(c, Command::Wait)) {
        return Step {
            anchor: menu.anchor.clone(),
            command: wait.clone(),
        };
    }
    if let Some(confirm) = menu.legal.iter().find(|c| matches!(c, Command::Confirm)) {
        return Step {
            anchor: menu.anchor.clone(),
            command: confirm.clone(),
        };
    }
    let cmd = menu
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
        .unwrap_or(&menu.legal[0])
        .clone();
    Step {
        anchor: menu.anchor.clone(),
        command: cmd,
    }
}

fn noop_skill_ability() -> Value {
    json!({
        "TargetInfo": {"TargetType": "AllEnemy"},
        "OnStart": []
    })
}

fn add_dummy_ally(sim: &mut TurnSimulator, id: u32, name: &str) {
    let mut ally = Entity::new(EntityId(id), name, 200.0, 20000.0, false);
    ally.is_player_controlled = true;
    ally.base_atk = 100.0;
    ally.base_def = 500.0;
    sim.world
        .bundle_mut()
        .load_ability_value("Hero_Noop", &noop_skill_ability());
    let mut set = ActorSkillSet::default();
    set.basic_ability = "Hero_Noop".into();
    set.skill_target_infos
        .insert("Skill01".into(), json!({"TargetType": "EnemySelect"}));
    sim.add_entity(ally, set);
}

fn add_dummy_enemy(sim: &mut TurnSimulator, id: u32, name: &str, monster_id: i32) {
    let mut enemy = Entity::new(EntityId(id), name, 120.0, 50000.0, true);
    enemy.monster_id = monster_id;
    enemy.monster_template_id = monster_id;
    enemy.monster_phase = 1;
    enemy.max_phase = 2;
    enemy.base_atk = 100.0;
    enemy.base_def = 500.0;
    enemy.max_toughness = 90.0;
    enemy.current_toughness = 90.0;
    sim.world.add_entity(enemy);
}

fn mk_part_blueprint(monster_id: i32, name: &str) -> SummonMonsterBlueprint {
    SummonMonsterBlueprint {
        monster_id,
        monster_template_id: monster_id / 100,
        name: name.to_string(),
        rank: "Elite".to_string(),
        level: 80,
        max_hp: 30000.0,
        base_atk: 500.0,
        base_def: 500.0,
        base_speed: 100.0,
        max_toughness: 60.0,
        initial_distance: 10000.0,
        initial_delay_ratio: 1.0,
        is_boss: false,
        weaknesses: Vec::new(),
        damage_res: FxHashMap::default(),
        debuff_resist: FxHashMap::default(),
        effect_res: 0.0,
        effect_hit_rate: 0.0,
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
    }
}

/// Helper to build a synthetic `MemoryDataStore` containing one monster row + template +
/// skills + character config + AI JSON, compile it through `hsr_data::compile_monster`,
/// `collect_monster_blueprint_extras`, and `compile_monster_ai_json`, returning
/// `(CompiledMonsterSpec, initial_dynamics, ai_json, EnemyAISpec)`.
fn compile_synthetic_monster(
    monster_id: i64,
    skill_keys: &[&str],
    summon_ids: &[i64],
    char_cfg: Value,
    ai_doc: Value,
) -> (
    CompiledMonsterSpec,
    FxHashMap<i32, f64>,
    String,
    EnemyAISpec,
) {
    let mut store = MemoryDataStore::new();
    let cfg_path = format!("Config/ConfigCharacter/Monster/Synth_{monster_id}_Config.json");
    let ai_path = format!("Config/ConfigAI/Synth_{monster_id}_AI.json");
    let mut ability_index = AbilityIndex::default();
    if let Some(slist) = char_cfg.get("SkillList").and_then(Value::as_array) {
        for sk in slist {
            if let Some(entry) = sk.get("EntryAbility").and_then(Value::as_str) {
                ability_index.abilities.insert(
                    entry.to_string(),
                    json!({
                        "Name": entry,
                        "TargetInfo": {"TargetType": "EnemySelect"},
                        "OnStart": []
                    }),
                );
            }
        }
    }
    store.insert_json(&cfg_path, char_cfg);
    store.insert_json(&ai_path, ai_doc);

    let mut skill_ids = Vec::new();
    let mut skill_rows = Vec::new();
    for (idx, key) in skill_keys.iter().enumerate() {
        let sid = (monster_id % 10_000_000) * 100 + (idx as i64) + 1;
        skill_ids.push(sid);
        skill_rows.push(json!({
            "SkillID": sid,
            "SkillTriggerKey": key,
            "DamageType": "Physical",
            "AttackType": "Normal",
            "SPHitBase": {"Value": 10},
            "DelayRatio": {"Value": 1.0},
            "AI_CD": 0,
            "AI_ICD": 0,
            "PhaseList": [1, 2],
            "ParamList": [],
            "ModifierList": [],
            "ExtraEffectIDList": []
        }));
    }

    store.append_excel_rows("StageConfig.json", vec![]);
    store.append_excel_rows("BattleEventConfig.json", vec![]);
    store.append_excel_rows(
        "MonsterConfig.json",
        vec![json!({
            "MonsterID": monster_id,
            "MonsterTemplateID": monster_id,
            "EliteGroup": 1,
            "HardLevelGroup": 1,
            "AttackModifyRatio": {"Value": 1.0},
            "DefenceModifyRatio": {"Value": 1.0},
            "HPModifyRatio": {"Value": 1.0},
            "SpeedModifyRatio": {"Value": 1.0},
            "StanceModifyRatio": {"Value": 1.0},
            "StanceWeakList": [],
            "DamageTypeResistance": [],
            "DebuffResist": [],
            "CustomValueTags": [],
            "CustomValues": [],
            "DynamicValues": [],
            "SummonIDList": summon_ids,
            "OverrideAIPath": "",
            "OverrideAISkillSequence": [],
            "AbilityNameList": [],
            "SkillList": skill_ids,
            "OverrideSkillParams": []
        })],
    );
    store.append_excel_rows(
        "MonsterTemplateConfig.json",
        vec![json!({
            "MonsterTemplateID": monster_id,
            "Rank": "Minion",
            "JsonConfig": cfg_path,
            "AIPath": ai_path,
            "AttackBase": {"Value": 100.0},
            "DefenceBase": {"Value": 200.0},
            "HPBase": {"Value": 1000.0},
            "SpeedBase": {"Value": 110.0},
            "StanceBase": {"Value": 60.0},
            "CriticalDamageBase": {"Value": 0.5},
            "StatusResistanceBase": {"Value": 0.1},
            "InitialDelayRatio": {"Value": 1.0},
            "StanceCount": 1,
            "AISkillSequence": []
        })],
    );
    store.append_excel_rows("MonsterSkillConfig.json", skill_rows);
    store.append_excel_rows(
        "HardLevelGroup.json",
        vec![json!({
            "HardLevelGroup": 1,
            "Level": 80,
            "AttackRatio": {"Value": 1.0},
            "DefenceRatio": {"Value": 1.0},
            "HPRatio": {"Value": 1.0},
            "SpeedRatio": {"Value": 1.0},
            "StanceRatio": {"Value": 1.0}
        })],
    );
    store.append_excel_rows(
        "EliteGroup.json",
        vec![json!({
            "EliteGroup": 1,
            "AttackRatio": {"Value": 1.0},
            "DefenceRatio": {"Value": 1.0},
            "HPRatio": {"Value": 1.0},
            "SpeedRatio": {"Value": 1.0},
            "StanceRatio": {"Value": 1.0}
        })],
    );

    let mut tables = ExcelTables::from_memory(store);
    let compiled = compile_monster(
        &mut tables,
        &ability_index,
        monster_id,
        80,
        None,
        None,
        false,
    )
    .expect("compile_monster should succeed");
    let (_, _, initial_dynamics) = collect_monster_blueprint_extras(&mut tables, &compiled)
        .expect("collect_monster_blueprint_extras should succeed");
    let ai_json =
        compile_monster_ai_json(&mut tables, &ability_index, &compiled).expect("compile AI");
    let spec: EnemyAISpec = serde_json::from_str(&ai_json).expect("valid EnemyAISpec json");
    (compiled, initial_dynamics, ai_json, spec)
}

fn load_compiled_monster_into_sim(
    seed: u64,
    enemy_name: &str,
    compiled: &CompiledMonsterSpec,
    initial_dynamics: &FxHashMap<i32, f64>,
    ai_json: &str,
) -> TurnSimulator {
    let mut sim = TurnSimulator::new();
    sim.world.set_free_run_rng_seed(Some(seed));
    add_dummy_ally(&mut sim, 1, "hero_a");
    add_dummy_enemy(&mut sim, 10, enemy_name, compiled.monster_id as i32);

    // Register every entry ability as a clean no-op ability so turn_log records exact skill casts.
    let spec: EnemyAISpec = serde_json::from_str(ai_json).unwrap();
    for meta in spec.skills_by_key.values() {
        if !meta.entry_ability.is_empty() {
            sim.world
                .bundle_mut()
                .load_ability_value(&meta.entry_ability, &noop_skill_ability());
        }
    }

    // Mirror builder's contract: copy compiled initial_dynamics into entity_dynamics.
    for (&hash, &val) in initial_dynamics {
        sim.world
            .entity_dynamics
            .insert((enemy_name.to_string(), hash), val);
    }

    sim.set_enemy_ai_json(enemy_name, ai_json).unwrap();
    sim
}

fn run_single_enemy_ai_turn(sim: &mut TurnSimulator, enemy_name: &str) -> Result<String, String> {
    let names: Vec<String> = TargetWorld::entities(&sim.world)
        .iter()
        .map(|e| e.name.clone())
        .collect();
    for n in names {
        if let Some(ent) = sim.world.get_entity_mut(&n) {
            ent.distance_remaining = if n == enemy_name {
                0.0
            } else if n == "hero_a" {
                500.0
            } else {
                10000.0
            };
        }
    }
    let before = sim.turn_log.len();
    let adv = sim.advance_strict(20)?;
    let added = &sim.turn_log[before..];
    let ability = added
        .iter()
        .find(|t| t.actor_name == enemy_name)
        .map(|r| r.ability_name.clone())
        .ok_or_else(|| format!("expected turn_log entry for {enemy_name}, got {added:?}"))?;
    if let Advance::Decision(menu) = adv {
        let cmd = menu
            .legal
            .iter()
            .find(|c| matches!(c, Command::Wait | Command::Confirm))
            .unwrap_or(&menu.legal[0])
            .clone();
        sim.submit_strict(&menu.anchor, &cmd)
            .map_err(|e| format!("failed to clear hero_a decision: {e:?}"))?;
    }
    Ok(ability)
}

fn run_ai_turn_ability(sim: &mut TurnSimulator, enemy_name: &str) -> String {
    run_single_enemy_ai_turn(sim, enemy_name).expect("enemy AI turn should succeed")
}

// ---------------------------------------------------------------------------
// 1. Anti-masking negative test: genuine no-eligible AI decision MUST fail closed
// ---------------------------------------------------------------------------
#[test]
fn synthetic_no_eligible_decision_still_fails_closed() {
    let ai_json = json!({
        "initial_ai_flag": 1,
        "decisions": [
            {
                "decision_name": "UseSkill01",
                "ai_flag_condition": 1,
                "next_ai_flag": 2,
                "use_skills": ["Skill01"],
                "condition_predicates": [
                    {
                        "$type": "RPG.GameCore.ByCompareDynamicValue",
                        "DynamicKey": {"Value": "AIFlag"},
                        "ContextScope": "TargetEntity",
                        "CompareType": "Equal",
                        "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                    },
                    {
                        "$type": "RPG.GameCore.ByCompareDynamicValue",
                        "DynamicKey": {"Value": "Phase_Flag"},
                        "ContextScope": "TargetEntity",
                        "CompareType": "Equal",
                        "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                    }
                ],
                "success_score": 0.5
            },
            {
                "decision_name": "UseSkill02",
                "ai_flag_condition": 2,
                "next_ai_flag": 1,
                "use_skills": ["Skill02"],
                "condition_predicates": [
                    {
                        "$type": "RPG.GameCore.ByCompareDynamicValue",
                        "DynamicKey": {"Value": "AIFlag"},
                        "ContextScope": "TargetEntity",
                        "CompareType": "Equal",
                        "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 2}}
                    },
                    {
                        "$type": "RPG.GameCore.ByCompareDynamicValue",
                        "DynamicKey": {"Value": "Phase_Flag"},
                        "ContextScope": "TargetEntity",
                        "CompareType": "Equal",
                        "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                    }
                ],
                "success_score": 0.5
            }
        ],
        "skills_by_key": {
            "Skill01": {"trigger_key": "Skill01", "entry_ability": "Ab_Skill01", "skill_target_type": "EnemySelect"},
            "Skill02": {"trigger_key": "Skill02", "entry_ability": "Ab_Skill02", "skill_target_type": "EnemySelect"}
        }
    })
    .to_string();

    let make_sim = |ai_flag: f64, phase_flag: f64| {
        let mut sim = TurnSimulator::new();
        sim.world.set_free_run_rng_seed(Some(910101));
        sim.world
            .bundle_mut()
            .load_ability_value("Ab_Skill01", &noop_skill_ability());
        sim.world
            .bundle_mut()
            .load_ability_value("Ab_Skill02", &noop_skill_ability());
        add_dummy_ally(&mut sim, 1, "hero_a");
        add_dummy_enemy(&mut sim, 10, "enemy", 990001);
        sim.set_enemy_ai_json("enemy", &ai_json).unwrap();
        sim.world
            .entity_dynamics
            .insert(("enemy".to_string(), dotnet_hash("AIFlag")), ai_flag);
        sim.world
            .entity_dynamics
            .insert(("enemy".to_string(), dotnet_hash("Phase_Flag")), phase_flag);
        sim
    };

    // Positive control: (AIFlag=1, Phase_Flag=1) succeeds with Skill01.
    let mut ok_sim = make_sim(1.0, 1.0);
    assert_eq!(run_ai_turn_ability(&mut ok_sim, "enemy"), "Ab_Skill01");

    // Negative cases: unreachable AIFlag=99, unreachable Phase_Flag=99, and runtime AIFlag=0
    // when AI only accepts {1, 2} MUST ALL fail closed — never silently fall back to Basic/Skill01.
    for (label, af, pf) in [
        ("unreachable AIFlag=99", 99.0, 1.0),
        ("unreachable Phase_Flag=99", 1.0, 99.0),
        ("runtime AIFlag=0 with {1,2}-only AI", 0.0, 1.0),
    ] {
        let mut bad = make_sim(af, pf);
        let err = run_single_enemy_ai_turn(&mut bad, "enemy")
            .expect_err(&format!("{label} must fail closed"));
        assert!(
            err.contains("no eligible enemy AI decision"),
            "{label}: expected 'no eligible enemy AI decision', got: {err}"
        );
        assert!(
            bad.turn_log.is_empty() && bad.world.damage_log.is_empty(),
            "{label}: failed AI turn must not execute fallback skills or deal damage"
        );
    }
}

// ---------------------------------------------------------------------------
// 2. Cat 1b VM: `TriggerParallelAbility` honors per-entry `Predicate`
//    (exact `Monster_W2_Kafka_00_SkillIF01_Phase01.OnStart[8]` semantics)
// ---------------------------------------------------------------------------
#[test]
fn synthetic_trigger_parallel_ability_honors_entry_predicate() {
    let mut world = BattleWorld::new();
    world.set_free_run_rng_seed(Some(910102));

    let mut kafka = Entity::new(EntityId(10), "kafka", 120.0, 50000.0, true);
    kafka.monster_id = 200401401;
    kafka.monster_phase = 1;
    world.add_entity(kafka);

    let mut elite01 = Entity::new(EntityId(11), "elite_800302201", 100.0, 20000.0, true);
    elite01.monster_id = 800302201;
    world.add_entity(elite01);

    let mut dino00 = Entity::new(EntityId(12), "dino_300301401", 100.0, 20000.0, true);
    dino00.monster_id = 300301401;
    world.add_entity(dino00);

    let mut dino01 = Entity::new(EntityId(13), "dino_301301201", 100.0, 20000.0, true);
    dino01.monster_id = 301301201;
    world.add_entity(dino01);

    // Bind exact Kafka SummonEliteID_1..4 hashes on caster.
    assert_eq!(dotnet_hash("SummonEliteID_1"), -1043452103);
    assert_eq!(dotnet_hash("SummonEliteID_2"), -1043452100);
    assert_eq!(dotnet_hash("SummonEliteID_3"), -1043452101);
    assert_eq!(dotnet_hash("SummonEliteID_4"), -1043452098);
    for (k, id) in [
        ("SummonEliteID_1", 800302201.0),
        ("SummonEliteID_2", 800301201.0),
        ("SummonEliteID_3", 300301401.0),
        ("SummonEliteID_4", 301301201.0),
    ] {
        world
            .entity_dynamics
            .insert(("kafka".to_string(), dotnet_hash(k)), id);
    }

    // Load global modifiers and sub-abilities.
    for m in [
        "Assist_Elite01",
        "Assist_Dinosaur00",
        "Assist_Dinosaur01_P2",
    ] {
        world.bundle_mut().load_global_modifier_value(m, &json!({}));
    }

    world.bundle_mut().load_ability_value(
        "Sub_Self",
        &json!({
            "OnStart": [{
                "$type": "RPG.GameCore.SetDynamicValue",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                "DynamicKey": {"Value": "MarkSelf"},
                "Value": {"IsDynamic": false, "FixedValue": {"Value": 1}}
            }]
        }),
    );
    world.bundle_mut().load_ability_value(
        "Sub_Elite01_Assist",
        &json!({
            "OnStart": [
                {
                    "$type": "RPG.GameCore.AddModifier",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                    "ModifierName": {"Value": "Assist_Elite01"}
                },
                {
                    "$type": "RPG.GameCore.SetDynamicValue",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                    "DynamicKey": {"Value": "AIFlag"},
                    "Value": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                }
            ]
        }),
    );
    world.bundle_mut().load_ability_value(
        "Sub_Dino00_Assist",
        &json!({
            "OnStart": [
                {
                    "$type": "RPG.GameCore.AddModifier",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                    "ModifierName": {"Value": "Assist_Dinosaur00"}
                },
                {
                    "$type": "RPG.GameCore.SetDynamicValue",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                    "DynamicKey": {"Value": "AIFlag"},
                    "Value": {"IsDynamic": false, "FixedValue": {"Value": 8}}
                }
            ]
        }),
    );
    world.bundle_mut().load_ability_value(
        "Sub_Dino01_P2_Assist",
        &json!({
            "OnStart": [
                {
                    "$type": "RPG.GameCore.AddModifier",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                    "ModifierName": {"Value": "Assist_Dinosaur01_P2"}
                },
                {
                    "$type": "RPG.GameCore.SetDynamicValue",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                    "DynamicKey": {"Value": "AIFlag_IF"},
                    "Value": {"IsDynamic": false, "FixedValue": {"Value": 2}}
                }
            ]
        }),
    );

    let parallel_ab = json!({
        "OnStart": [{
            "$type": "RPG.GameCore.TriggerParallelAbility",
            "ParallelAbilityList": [
                {
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                    "AbilityName": {"Value": "Sub_Self"}
                },
                {
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                    "Predicate": {
                        "$type": "RPG.GameCore.ByCompareMonsterID",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                        "TargetMonsterID": {
                            "IsDynamic": true,
                            "PostfixExpr": {"OpCodes": "AQAR", "FixedValues": [], "DynamicHashes": [-1043452103]}
                        }
                    },
                    "AbilityName": {"Value": "Sub_Elite01_Assist"}
                },
                {
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                    "Predicate": {
                        "$type": "RPG.GameCore.ByCompareMonsterID",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                        "TargetMonsterID": {
                            "IsDynamic": true,
                            "PostfixExpr": {"OpCodes": "AQAR", "FixedValues": [], "DynamicHashes": [-1043452101]}
                        }
                    },
                    "AbilityName": {"Value": "Sub_Dino00_Assist"}
                },
                {
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                    "Predicate": {
                        "$type": "RPG.GameCore.ByAnd",
                        "PredicateList": [
                            {
                                "$type": "RPG.GameCore.ByCompareMonsterID",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                                "TargetMonsterID": {
                                    "IsDynamic": true,
                                    "PostfixExpr": {"OpCodes": "AQAR", "FixedValues": [], "DynamicHashes": [-1043452098]}
                                }
                            },
                            {
                                "$type": "RPG.GameCore.ByCompareDynamicValue",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                                "DynamicKey": {"Value": "GateFlag"},
                                "ContextScope": "TargetEntity",
                                "CompareType": "Equal",
                                "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 2}}
                            }
                        ]
                    },
                    "AbilityName": {"Value": "Sub_Dino01_P2_Assist"}
                }
            ]
        }]
    });
    world
        .bundle_mut()
        .load_ability_value("Kafka_SkillIF01", &parallel_ab);

    // Case A: targeting elite_800302201 fires Sub_Self + Sub_Elite01_Assist ONLY (NOT Dino00 AIFlag=8).
    {
        let mut w = world.clone();
        let mut ctx = ExecutionContext::new("kafka", "Kafka_SkillIF01");
        ctx.ability_target_ids = vec!["elite_800302201".to_string()];
        w.execute_ability("Kafka_SkillIF01", ctx, "OnStart")
            .unwrap();

        assert_eq!(
            w.entity_dynamics
                .get(&("kafka".to_string(), dotnet_hash("MarkSelf")))
                .copied(),
            Some(1.0)
        );
        assert!(w
            .modifier_engine
            .has_modifier("elite_800302201", "Assist_Elite01", None));
        assert!(
            !w.modifier_engine
                .has_modifier("elite_800302201", "Assist_Dinosaur00", None),
            "non-matching Dinosaur00 predicate must NOT run on 800302201"
        );
        assert_eq!(
            w.entity_dynamics
                .get(&("elite_800302201".to_string(), dotnet_hash("AIFlag")))
                .copied(),
            Some(1.0),
            "800302201 must receive AIFlag=1, never Dinosaur00's AIFlag=8"
        );
    }

    // Case B: targeting dino_300301401 fires Sub_Dino00_Assist (AIFlag=8), NOT Sub_Elite01_Assist.
    {
        let mut w = world.clone();
        let mut ctx = ExecutionContext::new("kafka", "Kafka_SkillIF01");
        ctx.ability_target_ids = vec!["dino_300301401".to_string()];
        w.execute_ability("Kafka_SkillIF01", ctx, "OnStart")
            .unwrap();

        assert!(w
            .modifier_engine
            .has_modifier("dino_300301401", "Assist_Dinosaur00", None));
        assert!(!w
            .modifier_engine
            .has_modifier("dino_300301401", "Assist_Elite01", None));
        assert_eq!(
            w.entity_dynamics
                .get(&("dino_300301401".to_string(), dotnet_hash("AIFlag")))
                .copied(),
            Some(8.0)
        );
    }

    // Case C: compound ByAnd (ByCompareMonsterID + ByCompareDynamicValue) on dino_301301201.
    for (gate_val, expect_fired) in [(1.0, false), (2.0, true)] {
        let mut w = world.clone();
        w.entity_dynamics
            .insert(("kafka".to_string(), dotnet_hash("GateFlag")), gate_val);
        let mut ctx = ExecutionContext::new("kafka", "Kafka_SkillIF01");
        ctx.ability_target_ids = vec!["dino_301301201".to_string()];
        w.execute_ability("Kafka_SkillIF01", ctx, "OnStart")
            .unwrap();

        assert_eq!(
            w.modifier_engine
                .has_modifier("dino_301301201", "Assist_Dinosaur01_P2", None),
            expect_fired,
            "GateFlag={gate_val}: compound ByAnd predicate mismatch"
        );
        assert_eq!(
            w.entity_dynamics
                .get(&("dino_301301201".to_string(), dotnet_hash("AIFlag_IF")))
                .copied(),
            if expect_fired { Some(2.0) } else { None }
        );
    }
}

// ---------------------------------------------------------------------------
// 3. Cat 1c VM + AI: `ConstructBodyPart.IdentifyType` + `PartEntity0..3` +
//    exact `Monster_AML_Boss_00_Part2_AI_IF.json` Phase 1 & Phase 2 branches + respawn
// ---------------------------------------------------------------------------
#[test]
fn synthetic_construct_body_part_binds_part_entity_aliases_and_ai_decisions() {
    // Compile exact Monster_AML_Boss_00_Part2_AI_IF-shaped AIStepperDecisionGroupConfig via hsr_data.
    let aml_part2_ai = json!({
        "AIName": "Monster_AML_Boss_00_Part2_IF",
        "DecisionList": [
            {
                "$type": "RPG.GameCore.AIStepperDecisionGroupConfig",
                "DecisionGroupName": "Phase1",
                "ConsiderAxisList": [{
                    "$type": "RPG.GameCore.CheckPredicateAxis",
                    "Predicate": {
                        "$type": "RPG.GameCore.ByCompareMonsterPhase",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity0"},
                        "CompareType": "Equal",
                        "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                    },
                    "SuccessScore": {"Value": 1}
                }],
                "DecisionList": [
                    {
                        "$type": "RPG.GameCore.AIDecisionConfig",
                        "DecisionName": "UseSkill08",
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
                                {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill08"}
                            ]
                        },
                        "ConsiderAxisList": [{
                            "$type": "RPG.GameCore.CheckPredicateAxis",
                            "Predicate": {
                                "$type": "RPG.GameCore.ByAnd",
                                "PredicateList": [
                                    {
                                        "$type": "RPG.GameCore.ByCompareDynamicValue",
                                        "DynamicKey": {"Value": "AIFlag"},
                                        "ContextScope": "TargetEntity",
                                        "CompareType": "Equal",
                                        "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                                    },
                                    {
                                        "$type": "RPG.GameCore.ByCompareDynamicValue",
                                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity0"},
                                        "DynamicKey": {"Value": "_Part3_Alive"},
                                        "ContextScope": "TargetEntity",
                                        "CompareType": "Equal",
                                        "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                                    },
                                    {
                                        "$type": "RPG.GameCore.ByContainBehaviorFlag",
                                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity3"},
                                        "Flag": "Break",
                                        "Inverse": true
                                    },
                                    {
                                        "$type": "RPG.GameCore.ByCompareDynamicValue",
                                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity3"},
                                        "DynamicKey": {"Value": "AML_Boss_00_Part_EnhancementLevel"},
                                        "CompareType": "LessEqual",
                                        "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                                    }
                                ]
                            },
                            "SuccessScore": {"Value": 0.5}
                        }]
                    },
                    {
                        "$type": "RPG.GameCore.AIDecisionConfig",
                        "DecisionName": "UseSkill08_2",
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
                                {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill10"}
                            ]
                        },
                        "ConsiderAxisList": [{
                            "$type": "RPG.GameCore.CheckPredicateAxis",
                            "Predicate": {
                                "$type": "RPG.GameCore.ByAnd",
                                "PredicateList": [
                                    {
                                        "$type": "RPG.GameCore.ByCompareDynamicValue",
                                        "DynamicKey": {"Value": "AIFlag"},
                                        "ContextScope": "TargetEntity",
                                        "CompareType": "Equal",
                                        "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                                    },
                                    {
                                        "$type": "RPG.GameCore.ByAny",
                                        "PredicateList": [
                                            {
                                                "$type": "RPG.GameCore.ByCompareDynamicValue",
                                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity0"},
                                                "DynamicKey": {"Value": "_Part3_Alive"},
                                                "ContextScope": "TargetEntity",
                                                "CompareType": "Equal",
                                                "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 0}}
                                            },
                                            {
                                                "$type": "RPG.GameCore.ByContainBehaviorFlag",
                                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity3"},
                                                "Flag": "Break"
                                            },
                                            {
                                                "$type": "RPG.GameCore.ByCompareDynamicValue",
                                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity3"},
                                                "DynamicKey": {"Value": "AML_Boss_00_Part_EnhancementLevel"},
                                                "CompareType": "Equal",
                                                "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 2}}
                                            }
                                        ]
                                    }
                                ]
                            },
                            "SuccessScore": {"Value": 0.5}
                        }]
                    }
                ]
            },
            {
                "$type": "RPG.GameCore.AIStepperDecisionGroupConfig",
                "DecisionGroupName": "Phase2",
                "ConsiderAxisList": [{
                    "$type": "RPG.GameCore.CheckPredicateAxis",
                    "Predicate": {
                        "$type": "RPG.GameCore.ByCompareMonsterPhase",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity0"},
                        "CompareType": "Equal",
                        "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 2}}
                    },
                    "SuccessScore": {"Value": 1}
                }],
                "DecisionList": [
                    {
                        "$type": "RPG.GameCore.AIDecisionConfig",
                        "DecisionName": "UseSkill09",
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
                                {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill09"}
                            ]
                        },
                        "ConsiderAxisList": [{
                            "$type": "RPG.GameCore.CheckPredicateAxis",
                            "Predicate": {
                                "$type": "RPG.GameCore.ByAnd",
                                "PredicateList": [
                                    {"$type": "RPG.GameCore.ByCompareDynamicValue", "DynamicKey": {"Value": "AIFlag"}, "ContextScope": "TargetEntity", "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}},
                                    {"$type": "RPG.GameCore.ByCompareDynamicValue", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity0"}, "DynamicKey": {"Value": "_Part1_Alive"}, "ContextScope": "TargetEntity", "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}},
                                    {"$type": "RPG.GameCore.ByContainBehaviorFlag", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity1"}, "Flag": "Break", "Inverse": true},
                                    {"$type": "RPG.GameCore.ByCompareDynamicValue", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity1"}, "DynamicKey": {"Value": "AML_Boss_00_Part_EnhancementLevel"}, "CompareType": "LessEqual", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}},
                                    {"$type": "RPG.GameCore.ByCompareDynamicValue", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity0"}, "DynamicKey": {"Value": "_Part3_Alive"}, "ContextScope": "TargetEntity", "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}},
                                    {"$type": "RPG.GameCore.ByContainBehaviorFlag", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity3"}, "Flag": "Break", "Inverse": true},
                                    {"$type": "RPG.GameCore.ByCompareDynamicValue", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity3"}, "DynamicKey": {"Value": "AML_Boss_00_Part_EnhancementLevel"}, "CompareType": "LessEqual", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}}
                                ]
                            },
                            "SuccessScore": {"Value": 0.5}
                        }]
                    },
                    {
                        "$type": "RPG.GameCore.AIDecisionConfig",
                        "DecisionName": "UseSkill09_1",
                        "RootTask": {
                            "$type": "RPG.GameCore.SequenceConfig",
                            "TaskList": [
                                {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill07"}
                            ]
                        },
                        "ConsiderAxisList": [{
                            "$type": "RPG.GameCore.CheckPredicateAxis",
                            "Predicate": {
                                "$type": "RPG.GameCore.ByAnd",
                                "PredicateList": [
                                    {"$type": "RPG.GameCore.ByCompareDynamicValue", "DynamicKey": {"Value": "AIFlag"}, "ContextScope": "TargetEntity", "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}},
                                    {"$type": "RPG.GameCore.ByCompareDynamicValue", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity0"}, "DynamicKey": {"Value": "_Part1_Alive"}, "ContextScope": "TargetEntity", "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}},
                                    {"$type": "RPG.GameCore.ByContainBehaviorFlag", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity1"}, "Flag": "Break", "Inverse": true},
                                    {"$type": "RPG.GameCore.ByCompareDynamicValue", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity1"}, "DynamicKey": {"Value": "AML_Boss_00_Part_EnhancementLevel"}, "CompareType": "LessEqual", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}},
                                    {
                                        "$type": "RPG.GameCore.ByAny",
                                        "PredicateList": [
                                            {"$type": "RPG.GameCore.ByCompareDynamicValue", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity0"}, "DynamicKey": {"Value": "_Part3_Alive"}, "ContextScope": "TargetEntity", "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 0}}},
                                            {"$type": "RPG.GameCore.ByContainBehaviorFlag", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity3"}, "Flag": "Break"},
                                            {"$type": "RPG.GameCore.ByCompareDynamicValue", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity3"}, "DynamicKey": {"Value": "AML_Boss_00_Part_EnhancementLevel"}, "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 2}}}
                                        ]
                                    }
                                ]
                            },
                            "SuccessScore": {"Value": 0.5}
                        }]
                    },
                    {
                        "$type": "RPG.GameCore.AIDecisionConfig",
                        "DecisionName": "UseSkill09_2",
                        "RootTask": {
                            "$type": "RPG.GameCore.SequenceConfig",
                            "TaskList": [
                                {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill08"}
                            ]
                        },
                        "ConsiderAxisList": [{
                            "$type": "RPG.GameCore.CheckPredicateAxis",
                            "Predicate": {
                                "$type": "RPG.GameCore.ByAnd",
                                "PredicateList": [
                                    {"$type": "RPG.GameCore.ByCompareDynamicValue", "DynamicKey": {"Value": "AIFlag"}, "ContextScope": "TargetEntity", "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}},
                                    {"$type": "RPG.GameCore.ByCompareDynamicValue", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity0"}, "DynamicKey": {"Value": "_Part3_Alive"}, "ContextScope": "TargetEntity", "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}},
                                    {"$type": "RPG.GameCore.ByContainBehaviorFlag", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity3"}, "Flag": "Break", "Inverse": true},
                                    {"$type": "RPG.GameCore.ByCompareDynamicValue", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity3"}, "DynamicKey": {"Value": "AML_Boss_00_Part_EnhancementLevel"}, "CompareType": "LessEqual", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}},
                                    {
                                        "$type": "RPG.GameCore.ByAny",
                                        "PredicateList": [
                                            {"$type": "RPG.GameCore.ByCompareDynamicValue", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity0"}, "DynamicKey": {"Value": "_Part1_Alive"}, "ContextScope": "TargetEntity", "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 0}}},
                                            {"$type": "RPG.GameCore.ByContainBehaviorFlag", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity1"}, "Flag": "Break"},
                                            {"$type": "RPG.GameCore.ByCompareDynamicValue", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity1"}, "DynamicKey": {"Value": "AML_Boss_00_Part_EnhancementLevel"}, "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 2}}}
                                        ]
                                    }
                                ]
                            },
                            "SuccessScore": {"Value": 0.5}
                        }]
                    },
                    {
                        "$type": "RPG.GameCore.AIDecisionConfig",
                        "DecisionName": "UseSkill09_3",
                        "RootTask": {
                            "$type": "RPG.GameCore.SequenceConfig",
                            "TaskList": [
                                {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill10"}
                            ]
                        },
                        "ConsiderAxisList": [{
                            "$type": "RPG.GameCore.CheckPredicateAxis",
                            "Predicate": {
                                "$type": "RPG.GameCore.ByAnd",
                                "PredicateList": [
                                    {"$type": "RPG.GameCore.ByCompareDynamicValue", "DynamicKey": {"Value": "AIFlag"}, "ContextScope": "TargetEntity", "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}},
                                    {
                                        "$type": "RPG.GameCore.ByAny",
                                        "PredicateList": [
                                            {"$type": "RPG.GameCore.ByCompareDynamicValue", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity0"}, "DynamicKey": {"Value": "_Part1_Alive"}, "ContextScope": "TargetEntity", "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 0}}},
                                            {"$type": "RPG.GameCore.ByContainBehaviorFlag", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity1"}, "Flag": "Break"},
                                            {"$type": "RPG.GameCore.ByCompareDynamicValue", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity1"}, "DynamicKey": {"Value": "AML_Boss_00_Part_EnhancementLevel"}, "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 2}}}
                                        ]
                                    },
                                    {
                                        "$type": "RPG.GameCore.ByAny",
                                        "PredicateList": [
                                            {"$type": "RPG.GameCore.ByCompareDynamicValue", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity0"}, "DynamicKey": {"Value": "_Part3_Alive"}, "ContextScope": "TargetEntity", "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 0}}},
                                            {"$type": "RPG.GameCore.ByContainBehaviorFlag", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity3"}, "Flag": "Break"},
                                            {"$type": "RPG.GameCore.ByCompareDynamicValue", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity3"}, "DynamicKey": {"Value": "AML_Boss_00_Part_EnhancementLevel"}, "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 2}}}
                                        ]
                                    }
                                ]
                            },
                            "SuccessScore": {"Value": 0.5}
                        }]
                    }
                ]
            }
        ]
    });

    let part2_cfg = json!({
        "SkillList": [
            {"Name": "Skill07", "EntryAbility": "AML_Part2_Skill07"},
            {"Name": "Skill08", "EntryAbility": "AML_Part2_Skill08"},
            {"Name": "Skill09", "EntryAbility": "AML_Part2_Skill09"},
            {"Name": "Skill10", "EntryAbility": "AML_Part2_Skill10"}
        ]
    });
    let (_, _, ai_json, _) = compile_synthetic_monster(
        801314501,
        &["Skill07", "Skill08", "Skill09", "Skill10"],
        &[],
        part2_cfg,
        aml_part2_ai,
    );

    let mut base = TurnSimulator::new();
    base.world.set_free_run_rng_seed(Some(910103));
    add_dummy_ally(&mut base, 1, "hero_a");
    add_dummy_enemy(&mut base, 10, "boss_core", 801501201);
    base.world
        .bundle_mut()
        .load_global_modifier_value("M_Test_Break", &json!({"BehaviorFlagList": ["Break"]}));
    for ab in [
        "AML_Part2_Skill07",
        "AML_Part2_Skill08",
        "AML_Part2_Skill09",
        "AML_Part2_Skill10",
    ] {
        base.world
            .bundle_mut()
            .load_ability_value(ab, &noop_skill_ability());
    }

    base.world
        .summon_blueprints
        .insert(801214601, mk_part_blueprint(801214601, "R_Hand"));
    base.world
        .summon_blueprints
        .insert(801314501, mk_part_blueprint(801314501, "Middle"));
    base.world
        .summon_blueprints
        .insert(801214701, mk_part_blueprint(801214701, "L_Hand"));

    // Mirror exact raw ConstructBodyPart sequence: R_Hand omits IdentifyType (-> 1),
    // Middle sets IdentifyType=2, L_Hand sets IdentifyType=3.
    let mut boss_ctx = ExecutionContext::new("boss_core", "AML_Init");
    base.world
        .execute_task(
            &json!({
                "$type": "RPG.GameCore.ConstructBodyPart",
                "PartName": "R_Hand",
                "MonsterID": {"IsDynamic": false, "FixedValue": {"Value": 801214601}},
                "TeamLocationOffset": -1
            }),
            &mut boss_ctx,
        )
        .unwrap();
    base.world
        .execute_task(
            &json!({
                "$type": "RPG.GameCore.ConstructBodyPart",
                "PartName": "Middle",
                "MonsterID": {"IsDynamic": false, "FixedValue": {"Value": 801314501}},
                "IdentifyType": 2,
                "TeamLocationOffset": 0
            }),
            &mut boss_ctx,
        )
        .unwrap();
    base.world
        .execute_task(
            &json!({
                "$type": "RPG.GameCore.ConstructBodyPart",
                "PartName": "L_Hand",
                "MonsterID": {"IsDynamic": false, "FixedValue": {"Value": 801214701}},
                "IdentifyType": 3,
                "TeamLocationOffset": 1
            }),
            &mut boss_ctx,
        )
        .unwrap();

    let p1 = resolve_target_alias(&base.world, "PartEntity1", &boss_ctx);
    let p2 = resolve_target_alias(&base.world, "PartEntity2", &boss_ctx);
    let p3 = resolve_target_alias(&base.world, "PartEntity3", &boss_ctx);
    assert_eq!(
        resolve_target_alias(&base.world, "PartEntity0", &boss_ctx),
        vec!["boss_core".to_string()]
    );
    assert_eq!(p1.len(), 1);
    assert_eq!(p2.len(), 1);
    assert_eq!(p3.len(), 1);
    let part1_name = p1[0].clone();
    let part2_name = p2[0].clone();
    let part3_name = p3[0].clone();
    assert_eq!(
        base.world
            .get_entity(&part1_name)
            .unwrap()
            .body_part_identify_type,
        Some(1)
    );
    assert_eq!(
        base.world
            .get_entity(&part2_name)
            .unwrap()
            .body_part_identify_type,
        Some(2)
    );
    assert_eq!(
        base.world
            .get_entity(&part3_name)
            .unwrap()
            .body_part_identify_type,
        Some(3)
    );

    // PartEntity0..3 must resolve identically from PartEntity2's own execution context.
    let part2_ctx = ExecutionContext::new(&part2_name, "Part2_AI");
    assert_eq!(
        resolve_target_alias(&base.world, "PartEntity0", &part2_ctx),
        vec!["boss_core".to_string()]
    );
    assert_eq!(
        resolve_target_alias(&base.world, "PartEntity1", &part2_ctx),
        vec![part1_name.clone()]
    );
    assert_eq!(
        resolve_target_alias(&base.world, "PartEntity2", &part2_ctx),
        vec![part2_name.clone()]
    );
    assert_eq!(
        resolve_target_alias(&base.world, "PartEntity3", &part2_ctx),
        vec![part3_name.clone()]
    );

    // Attach Part2 AI and initialize healthy alive flags on boss_core.
    base.set_enemy_ai_json(&part2_name, &ai_json).unwrap();
    base.world
        .entity_dynamics
        .insert(("boss_core".to_string(), dotnet_hash("_Part1_Alive")), 1.0);
    base.world
        .entity_dynamics
        .insert(("boss_core".to_string(), dotnet_hash("_Part3_Alive")), 1.0);
    base.world.entity_dynamics.insert(
        (
            part1_name.clone(),
            dotnet_hash("AML_Boss_00_Part_EnhancementLevel"),
        ),
        0.0,
    );
    base.world.entity_dynamics.insert(
        (
            part3_name.clone(),
            dotnet_hash("AML_Boss_00_Part_EnhancementLevel"),
        ),
        0.0,
    );

    // Phase 1 positive: _Part3_Alive=1, unbroken, Enh=0 -> Skill08 and AIFlag:=2.
    {
        let mut s = base.clone();
        assert_eq!(
            run_ai_turn_ability(&mut s, &part2_name),
            "AML_Part2_Skill08"
        );
        assert_eq!(
            s.world
                .entity_dynamics
                .get(&(part2_name.clone(), dotnet_hash("AIFlag")))
                .copied(),
            Some(2.0)
        );
    }

    // Phase 1 negative branches: flip each negative condition independently -> Skill10.
    {
        let mut s_dead = base.clone();
        s_dead
            .world
            .entity_dynamics
            .insert(("boss_core".to_string(), dotnet_hash("_Part3_Alive")), 0.0);
        assert_eq!(
            run_ai_turn_ability(&mut s_dead, &part2_name),
            "AML_Part2_Skill10"
        );
    }
    {
        let mut s_broken = base.clone();
        s_broken
            .world
            .grant_modifier_simple(&part3_name, "hero_a", "M_Test_Break")
            .unwrap();
        assert_eq!(
            run_ai_turn_ability(&mut s_broken, &part2_name),
            "AML_Part2_Skill10"
        );
    }
    {
        let mut s_enh2 = base.clone();
        s_enh2.world.entity_dynamics.insert(
            (
                part3_name.clone(),
                dotnet_hash("AML_Boss_00_Part_EnhancementLevel"),
            ),
            2.0,
        );
        assert_eq!(
            run_ai_turn_ability(&mut s_enh2, &part2_name),
            "AML_Part2_Skill10"
        );
    }

    // Phase 2: advance PartEntity0 to monster_phase=2 and check all 4 combinations.
    let mut p2_base = base.clone();
    p2_base
        .world
        .get_entity_mut("boss_core")
        .unwrap()
        .monster_phase = 2;

    // Both Part1 & Part3 eligible -> Skill09.
    {
        let mut s = p2_base.clone();
        assert_eq!(
            run_ai_turn_ability(&mut s, &part2_name),
            "AML_Part2_Skill09"
        );
    }
    // Only Part1 eligible (Part3 broken) -> Skill07.
    {
        let mut s = p2_base.clone();
        s.world
            .grant_modifier_simple(&part3_name, "hero_a", "M_Test_Break")
            .unwrap();
        assert_eq!(
            run_ai_turn_ability(&mut s, &part2_name),
            "AML_Part2_Skill07"
        );
    }
    // Only Part3 eligible (Part1 Enh=2) -> Skill08.
    {
        let mut s = p2_base.clone();
        s.world.entity_dynamics.insert(
            (
                part1_name.clone(),
                dotnet_hash("AML_Boss_00_Part_EnhancementLevel"),
            ),
            2.0,
        );
        assert_eq!(
            run_ai_turn_ability(&mut s, &part2_name),
            "AML_Part2_Skill08"
        );
    }
    // Neither eligible -> Skill10.
    {
        let mut s = p2_base.clone();
        s.world
            .entity_dynamics
            .insert(("boss_core".to_string(), dotnet_hash("_Part1_Alive")), 0.0);
        s.world
            .entity_dynamics
            .insert(("boss_core".to_string(), dotnet_hash("_Part3_Alive")), 0.0);
        assert_eq!(
            run_ai_turn_ability(&mut s, &part2_name),
            "AML_Part2_Skill10"
        );
    }

    // Respawn rebinding: kill old Part3 and re-run ConstructBodyPart(IdentifyType=3).
    // PartEntity3 MUST rebind to the new live entity (not the dead stale instance).
    {
        let mut s = base.clone();
        let mut kctx = ExecutionContext::new("hero_a", "KillPart3");
        s.world
            .execute_task(
                &json!({
                    "$type": "RPG.GameCore.ForceKill",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": part3_name}
                }),
                &mut kctx,
            )
            .unwrap();
        let mut rctx = ExecutionContext::new("boss_core", "RespawnPart3");
        s.world
            .execute_task(
                &json!({
                    "$type": "RPG.GameCore.ConstructBodyPart",
                    "PartName": "L_Hand",
                    "MonsterID": {"IsDynamic": false, "FixedValue": {"Value": 801214701}},
                    "IdentifyType": 3,
                    "TeamLocationOffset": 1
                }),
                &mut rctx,
            )
            .unwrap();
        let new_p3_from_boss = resolve_target_alias(&s.world, "PartEntity3", &rctx);
        let new_p3_from_p2 = resolve_target_alias(&s.world, "PartEntity3", &part2_ctx);
        assert_eq!(new_p3_from_boss.len(), 1);
        assert_eq!(new_p3_from_boss, new_p3_from_p2);
        assert_ne!(
            new_p3_from_boss[0], part3_name,
            "PartEntity3 must rebind to the newly constructed body part, not stale dead entity"
        );
        assert!(
            s.world.get_entity(&new_p3_from_boss[0]).unwrap().current_hp > 0.0,
            "rebound PartEntity3 must be alive"
        );
    }
}

// ---------------------------------------------------------------------------
// 4. Cat 1a, 1b, 1d compiler + runtime initial flag semantics:
//    LycanMecha (`Phase_Flag`), Huanlong (`AIFlag=0` + reset without ResetValue),
//    Vtuber_00 (`initial_ai_flag == 1` anti-regression), Dinosaur_01_IF (`AIFlag_IF`),
//    and Kafka `SummonIDList` -> `SummonEliteID_1..4` binding
// ---------------------------------------------------------------------------
#[test]
fn synthetic_compiler_initial_flags_and_summon_elite_binding() {
    // --- Subcase A: LycanMecha (no CustomValues, DynamicValues declares AIFlag & Phase_Flag,
    //     AI accepts only Phase_Flag in {1, 2}) ---
    {
        let char_cfg = json!({
            "DynamicValues": {
                "Floats": {
                    "1850673830": {"ReadInfo": {"Type": "None", "Index": 0}},
                    "-1499528664": {"ReadInfo": {"Type": "None", "Index": 0}}
                }
            },
            "SkillList": [
                {"Name": "Skill01", "EntryAbility": "Lycan_Skill01"},
                {"Name": "Skill02", "EntryAbility": "Lycan_Skill02"},
                {"Name": "Skill04", "EntryAbility": "Lycan_Skill04"},
                {"Name": "Skill05", "EntryAbility": "Lycan_Skill05"}
            ]
        });
        let mk_dec = |name: &str, af: i32, pf: i32, next_af: i32, sk: &str| {
            json!({
                "$type": "RPG.GameCore.AIDecisionConfig",
                "DecisionName": name,
                "RootTask": {
                    "$type": "RPG.GameCore.SequenceConfig",
                    "TaskList": [
                        {
                            "$type": "RPG.GameCore.DefineDynamicValue",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                            "DynamicKey": {"Value": "AIFlag"},
                            "ResetValue": {"IsDynamic": false, "FixedValue": {"Value": next_af}},
                            "ContextScope": "TargetEntity"
                        },
                        {"$type": "RPG.GameCore.UseSkill", "SkillName": sk}
                    ]
                },
                "ConsiderAxisList": [{
                    "$type": "RPG.GameCore.CheckPredicateAxis",
                    "Predicate": {
                        "$type": "RPG.GameCore.ByAnd",
                        "PredicateList": [
                            {"$type": "RPG.GameCore.ByCompareDynamicValue", "DynamicKey": {"Value": "AIFlag"}, "ContextScope": "TargetEntity", "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": af}}},
                            {"$type": "RPG.GameCore.ByCompareDynamicValue", "DynamicKey": {"Value": "Phase_Flag"}, "ContextScope": "TargetEntity", "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": pf}}}
                        ]
                    },
                    "SuccessScore": {"Value": 0.5}
                }]
            })
        };
        let ai_doc = json!({
            "AIName": "Synth_LycanMecha",
            "DecisionList": [
                mk_dec("UseSkill01", 1, 1, 2, "Skill01"),
                mk_dec("UseSkill02", 2, 1, 1, "Skill02"),
                mk_dec("UseSkill04", 4, 2, 5, "Skill04"),
                mk_dec("UseSkill05", 5, 2, 4, "Skill05")
            ]
        });
        let (compiled, initial_dynamics, ai_json, spec) = compile_synthetic_monster(
            2033010,
            &["Skill01", "Skill02", "Skill04", "Skill05"],
            &[],
            char_cfg,
            ai_doc,
        );
        assert_eq!(spec.initial_ai_flag, 1);
        assert_eq!(
            initial_dynamics.get(&dotnet_hash("Phase_Flag")).copied(),
            Some(1.0),
            "LycanMecha-like monster without CustomValues must initialize Phase_Flag=1"
        );

        let mut sim =
            load_compiled_monster_into_sim(910104, "lycan", &compiled, &initial_dynamics, &ai_json);
        assert_eq!(run_ai_turn_ability(&mut sim, "lycan"), "Lycan_Skill01");
        assert_eq!(run_ai_turn_ability(&mut sim, "lycan"), "Lycan_Skill02");

        // Enter Rage: Phase_Flag:=2, AIFlag:=4 -> Skill04 -> Skill05.
        sim.world
            .entity_dynamics
            .insert(("lycan".to_string(), dotnet_hash("Phase_Flag")), 2.0);
        sim.world
            .entity_dynamics
            .insert(("lycan".to_string(), dotnet_hash("AIFlag")), 4.0);
        assert_eq!(run_ai_turn_ability(&mut sim, "lycan"), "Lycan_Skill04");
        assert_eq!(run_ai_turn_ability(&mut sim, "lycan"), "Lycan_Skill05");

        // Exit Rage: Phase_Flag:=1, AIFlag:=1 -> Skill01 -> Skill02.
        sim.world
            .entity_dynamics
            .insert(("lycan".to_string(), dotnet_hash("Phase_Flag")), 1.0);
        sim.world
            .entity_dynamics
            .insert(("lycan".to_string(), dotnet_hash("AIFlag")), 1.0);
        assert_eq!(run_ai_turn_ability(&mut sim, "lycan"), "Lycan_Skill01");
        assert_eq!(run_ai_turn_ability(&mut sim, "lycan"), "Lycan_Skill02");
    }

    // --- Subcase B: Huanlong IF (omits AIFlag & Phase_Flag; Phase 1 opens at AIFlag==0 -> Skill08,
    //     then Phase_Flag==1 cycle 1..5 -> Skill01/02/01/03/07, DefineDynamicValue without ResetValue
    //     resets AIFlag -> 0 and transitions Phase_Flag -> 2) ---
    {
        let char_cfg = json!({
            "CustomValues": {"HardLevel": 1},
            "DynamicValues": {
                "Floats": {
                    "1850673830": {"ReadInfo": {"Type": "None", "Index": 0}},
                    "-1499528664": {"ReadInfo": {"Type": "None", "Index": 0}}
                }
            },
            "SkillList": [
                {"Name": "Skill01", "EntryAbility": "HL_Skill01"},
                {"Name": "Skill02", "EntryAbility": "HL_Skill02"},
                {"Name": "Skill03", "EntryAbility": "HL_Skill03"},
                {"Name": "Skill07", "EntryAbility": "HL_Skill07"},
                {"Name": "Skill08", "EntryAbility": "HL_Skill08"}
            ]
        });
        let mk_hl = |name: &str,
                     af: i32,
                     pf: Option<i32>,
                     next_af: Option<i32>,
                     set_pf: Option<i32>,
                     sk: &str| {
            let mut preds = vec![
                json!({"$type": "RPG.GameCore.ByCompareDynamicValue", "DynamicKey": {"Value": "AIFlag"}, "ContextScope": "TargetEntity", "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": af}}}),
                json!({"$type": "RPG.GameCore.ByCompareMonsterPhase", "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}}),
            ];
            if let Some(p) = pf {
                preds.push(json!({"$type": "RPG.GameCore.ByCompareDynamicValue", "DynamicKey": {"Value": "Phase_Flag"}, "ContextScope": "TargetEntity", "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": p}}}));
            }
            let mut def_af = json!({
                "$type": "RPG.GameCore.DefineDynamicValue",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                "DynamicKey": {"Value": "AIFlag"},
                "ContextScope": "TargetEntity"
            });
            if let Some(naf) = next_af {
                def_af["ResetValue"] = json!({"IsDynamic": false, "FixedValue": {"Value": naf}});
            }
            let mut tasks = vec![def_af];
            if let Some(npf) = set_pf {
                tasks.push(json!({
                    "$type": "RPG.GameCore.DefineDynamicValue",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                    "DynamicKey": {"Value": "Phase_Flag"},
                    "ResetValue": {"IsDynamic": false, "FixedValue": {"Value": npf}},
                    "ContextScope": "TargetEntity"
                }));
            }
            tasks.push(json!({"$type": "RPG.GameCore.UseSkill", "SkillName": sk}));
            json!({
                "$type": "RPG.GameCore.AIDecisionConfig",
                "DecisionName": name,
                "RootTask": {"$type": "RPG.GameCore.SequenceConfig", "TaskList": tasks},
                "ConsiderAxisList": [{
                    "$type": "RPG.GameCore.CheckPredicateAxis",
                    "Predicate": {"$type": "RPG.GameCore.ByAnd", "PredicateList": preds},
                    "SuccessScore": {"Value": 0.5}
                }]
            })
        };
        let ai_doc = json!({
            "AIName": "Synth_Huanlong_IF",
            "DecisionList": [
                mk_hl("Decision00", 0, None, Some(1), None, "Skill08"),
                mk_hl("Decision01", 1, Some(1), Some(2), None, "Skill01"),
                mk_hl("Decision02", 2, Some(1), Some(3), None, "Skill02"),
                mk_hl("Decision03", 3, Some(1), Some(4), None, "Skill01"),
                mk_hl("Decision04", 4, Some(1), Some(5), None, "Skill03"),
                mk_hl("Decision05", 5, Some(1), None, Some(2), "Skill07")
            ]
        });
        let (compiled, initial_dynamics, ai_json, spec) = compile_synthetic_monster(
            801502202,
            &["Skill01", "Skill02", "Skill03", "Skill07", "Skill08"],
            &[],
            char_cfg,
            ai_doc,
        );
        assert_eq!(
            spec.initial_ai_flag, 0,
            "Huanlong-like AI opening at AIFlag==0 must compile with initial_ai_flag=0"
        );
        assert_eq!(
            initial_dynamics.get(&dotnet_hash("Phase_Flag")).copied(),
            Some(1.0)
        );

        let mut sim = load_compiled_monster_into_sim(
            910105,
            "huanlong",
            &compiled,
            &initial_dynamics,
            &ai_json,
        );
        let seq: Vec<String> = (0..6)
            .map(|_| run_ai_turn_ability(&mut sim, "huanlong"))
            .collect();
        assert_eq!(
            seq,
            [
                "HL_Skill08",
                "HL_Skill01",
                "HL_Skill02",
                "HL_Skill01",
                "HL_Skill03",
                "HL_Skill07"
            ]
        );
        assert_eq!(
            sim.world
                .entity_dynamics
                .get(&("huanlong".to_string(), dotnet_hash("Phase_Flag")))
                .copied(),
            Some(2.0)
        );
    }

    // --- Subcase C: Vtuber_00 anti-regression (AIStepperDecisionGroupConfig has AIFlag in
    //     {-1, 0, 1, 2, 3} with Skill01 at AIFlag==1 and Skill02 at AIFlag==0).
    //     MUST keep initial_ai_flag == 1 so Turn 1 casts Skill01, NOT Skill02! ---
    {
        let char_cfg = json!({
            "DynamicValues": {
                "Floats": {"1850673830": {"ReadInfo": {"Type": "None", "Index": 0}}}
            },
            "SkillList": [
                {"Name": "Skill01", "EntryAbility": "VT_Skill01"},
                {"Name": "Skill02", "EntryAbility": "VT_Skill02"},
                {"Name": "Skill04", "EntryAbility": "VT_Skill04"}
            ]
        });
        let mk_vt = |name: &str, af: i32, next_af: i32, sk: &str| {
            json!({
                "$type": "RPG.GameCore.AIDecisionConfig",
                "DecisionName": name,
                "RootTask": {
                    "$type": "RPG.GameCore.SequenceConfig",
                    "TaskList": [
                        {
                            "$type": "RPG.GameCore.DefineDynamicValue",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                            "DynamicKey": {"Value": "AIFlag"},
                            "ResetValue": {"IsDynamic": false, "FixedValue": {"Value": next_af}},
                            "ContextScope": "TargetEntity"
                        },
                        {"$type": "RPG.GameCore.UseSkill", "SkillName": sk}
                    ]
                },
                "ConsiderAxisList": [{
                    "$type": "RPG.GameCore.CheckPredicateAxis",
                    "Predicate": {
                        "$type": "RPG.GameCore.ByCompareDynamicValue",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                        "DynamicKey": {"Value": "AIFlag"},
                        "ContextScope": "TargetEntity",
                        "CompareType": "Equal",
                        "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": af}}
                    },
                    "SuccessScore": {"Value": 1}
                }]
            })
        };
        let ai_doc = json!({
            "AIName": "Synth_Vtuber_00",
            "DecisionList": [{
                "$type": "RPG.GameCore.AIStepperDecisionGroupConfig",
                "DecisionGroupName": "phase01",
                "ConsiderAxisList": [{
                    "$type": "RPG.GameCore.CheckPredicateAxis",
                    "Predicate": {
                        "$type": "RPG.GameCore.ByCompareMonsterPhase",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                        "CompareType": "Equal",
                        "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                    },
                    "SuccessScore": {"Value": 1}
                }],
                "DecisionList": [
                    mk_vt("Skill02/03", 2, 3, "Skill02"),
                    mk_vt("Skill01", 1, 2, "Skill01"),
                    mk_vt("Skill01_neg", -1, 0, "Skill01"),
                    mk_vt("Skill02_zero", 0, 1, "Skill02"),
                    mk_vt("Skill04", 3, 1, "Skill04")
                ]
            }]
        });
        let (compiled, initial_dynamics, ai_json, spec) = compile_synthetic_monster(
            5014010,
            &["Skill01", "Skill02", "Skill04"],
            &[],
            char_cfg,
            ai_doc,
        );
        assert_eq!(
            spec.initial_ai_flag, 1,
            "Vtuber_00-like AI must NOT regress to initial_ai_flag=0"
        );
        let mut sim = load_compiled_monster_into_sim(
            910106,
            "vtuber",
            &compiled,
            &initial_dynamics,
            &ai_json,
        );
        assert_eq!(
            run_ai_turn_ability(&mut sim, "vtuber"),
            "VT_Skill01",
            "Vtuber_00 Turn 1 must execute Skill01 (AIFlag=1), not Skill02 (AIFlag=0)"
        );
    }

    // --- Subcase D: Dinosaur_01_IF (`AIFlag_IF` omitted from CustomValues, AI checks {1, 2}) ---
    {
        let char_cfg = json!({
            "CustomValues": {"MonsterAssistBuff_IF": 0},
            "DynamicValues": {
                "Floats": {
                    "1850673830": {"ReadInfo": {"Type": "None", "Index": 0}},
                    "-12051072": {"ReadInfo": {"Type": "None", "Index": 0}}
                }
            },
            "SkillList": [
                {"Name": "Skill01", "EntryAbility": "Dino01_Skill01"},
                {"Name": "Skill06", "EntryAbility": "Dino01_Skill06"},
                {"Name": "Skill07", "EntryAbility": "Dino01_Skill07"}
            ]
        });
        let ai_doc = json!({
            "AIName": "Synth_Dinosaur_01_IF",
            "DecisionList": [
                {
                    "$type": "RPG.GameCore.AIDecisionConfig",
                    "DecisionName": "UseSkill01",
                    "RootTask": {
                        "$type": "RPG.GameCore.SequenceConfig",
                        "TaskList": [
                            {"$type": "RPG.GameCore.DefineDynamicValue", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"}, "DynamicKey": {"Value": "AIFlag"}, "ResetValue": {"IsDynamic": false, "FixedValue": {"Value": 2}}, "ContextScope": "TargetEntity"},
                            {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill01"}
                        ]
                    },
                    "ConsiderAxisList": [{
                        "$type": "RPG.GameCore.CheckPredicateAxis",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByAnd",
                            "PredicateList": [
                                {"$type": "RPG.GameCore.ByCompareDynamicValue", "DynamicKey": {"Value": "AIFlag"}, "ContextScope": "TargetEntity", "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}},
                                {"$type": "RPG.GameCore.ByCompareDynamicValue", "DynamicKey": {"Value": "AIFlag_IF"}, "ContextScope": "TargetEntity", "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}}
                            ]
                        },
                        "SuccessScore": {"Value": 0.5}
                    }]
                },
                {
                    "$type": "RPG.GameCore.AIDecisionConfig",
                    "DecisionName": "UseSkill06",
                    "RootTask": {
                        "$type": "RPG.GameCore.SequenceConfig",
                        "TaskList": [
                            {"$type": "RPG.GameCore.DefineDynamicValue", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"}, "DynamicKey": {"Value": "AIFlag"}, "ResetValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}, "ContextScope": "TargetEntity"},
                            {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill06"}
                        ]
                    },
                    "ConsiderAxisList": [{
                        "$type": "RPG.GameCore.CheckPredicateAxis",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByAnd",
                            "PredicateList": [
                                {"$type": "RPG.GameCore.ByCompareDynamicValue", "DynamicKey": {"Value": "AIFlag"}, "ContextScope": "TargetEntity", "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 2}}},
                                {"$type": "RPG.GameCore.ByCompareDynamicValue", "DynamicKey": {"Value": "AIFlag_IF"}, "ContextScope": "TargetEntity", "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}}
                            ]
                        },
                        "SuccessScore": {"Value": 0.5}
                    }]
                },
                {
                    "$type": "RPG.GameCore.AIDecisionConfig",
                    "DecisionName": "UseSkill07",
                    "RootTask": {
                        "$type": "RPG.GameCore.SequenceConfig",
                        "TaskList": [{"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill07"}]
                    },
                    "ConsiderAxisList": [{
                        "$type": "RPG.GameCore.CheckPredicateAxis",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByAny",
                            "PredicateList": [
                                {"$type": "RPG.GameCore.ByCompareDynamicValue", "DynamicKey": {"Value": "AIFlag_IF"}, "ContextScope": "TargetEntity", "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 2}}},
                                {"$type": "RPG.GameCore.ByIsContainModifier", "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"}, "ModifierName": {"Value": "OneMore"}, "Inverse": true}
                            ]
                        },
                        "SuccessScore": {"Value": 0.5}
                    }]
                }
            ]
        });
        let (compiled, initial_dynamics, ai_json, spec) = compile_synthetic_monster(
            301301201,
            &["Skill01", "Skill06", "Skill07"],
            &[],
            char_cfg,
            ai_doc,
        );
        assert_eq!(spec.initial_ai_flag, 1);
        assert_eq!(
            initial_dynamics.get(&dotnet_hash("AIFlag_IF")).copied(),
            Some(1.0),
            "Dinosaur_01_IF must initialize AIFlag_IF=1 so OneMore turns stay eligible"
        );

        let mut sim = load_compiled_monster_into_sim(
            910107,
            "dino01",
            &compiled,
            &initial_dynamics,
            &ai_json,
        );
        sim.world
            .bundle_mut()
            .load_global_modifier_value("OneMore", &json!({}));
        sim.world
            .grant_modifier_simple("dino01", "dino01", "OneMore")
            .unwrap();
        let before = sim.turn_log.len();
        assert_eq!(run_ai_turn_ability(&mut sim, "dino01"), "Dino01_Skill01");
        let dino_turn1: Vec<&str> = sim.turn_log[before..]
            .iter()
            .filter(|t| t.actor_name == "dino01")
            .map(|t| t.ability_name.as_str())
            .collect();
        assert_eq!(
            dino_turn1,
            ["Dino01_Skill01", "Dino01_Skill06"],
            "With OneMore + AIFlag_IF=1, Dinosaur_01_IF executes Skill01 then Skill06 cleanly"
        );
    }

    // --- Subcase E: Kafka SummonIDList -> SummonEliteID_1..4 binding ---
    {
        let char_cfg = json!({
            "SkillList": [{"Name": "Skill01", "EntryAbility": "Kafka_Skill01"}]
        });
        let ai_doc = json!({"AIName": "Synth_Kafka", "DecisionList": []});
        let (_, initial_dynamics, _, _) = compile_synthetic_monster(
            200401401,
            &["Skill01"],
            &[800302201, 800301201, 300301401, 301301201],
            char_cfg,
            ai_doc,
        );
        for (key, expected) in [
            ("SummonEliteID_1", 800302201.0),
            ("SummonEliteID_2", 800301201.0),
            ("SummonEliteID_3", 300301401.0),
            ("SummonEliteID_4", 301301201.0),
        ] {
            assert_eq!(
                initial_dynamics.get(&dotnet_hash(key)).copied(),
                Some(expected),
                "Kafka SummonIDList must bind {key} = {expected}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 4b. Cat 1d edge: `DefineDynamicValue("AIFlag")` omitting `ResetValue`
//     (exact raw `Monster_W2_Huanlong_00_AI_IF.json` Skill07/Skill06 &
//     `Monster_W5_Vtuber_00_AI.json` pattern) MUST reset `AIFlag` to `0`
// ---------------------------------------------------------------------------
#[test]
fn synthetic_define_dynamic_value_without_reset_value_resets_aiflag_to_zero() {
    let char_cfg = json!({
        "DynamicValues": {
            "Floats": {
                "1850673830": {"ReadInfo": {"Type": "None", "Index": 0}},
                "-1499528664": {"ReadInfo": {"Type": "None", "Index": 0}}
            }
        },
        "SkillList": [
            {"Name": "Skill07", "EntryAbility": "Reset_Skill07"},
            {"Name": "Skill08", "EntryAbility": "Reset_Skill08"}
        ]
    });
    let ai_doc = json!({
        "AIName": "Synth_ResetAIFlag",
        "DecisionList": [
            {
                "$type": "RPG.GameCore.AIDecisionConfig",
                "DecisionName": "Decision00",
                "RootTask": {
                    "$type": "RPG.GameCore.SequenceConfig",
                    "TaskList": [
                        {
                            "$type": "RPG.GameCore.DefineDynamicValue",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                            "DynamicKey": {"Value": "AIFlag"},
                            "ResetValue": {"IsDynamic": false, "FixedValue": {"Value": 5}},
                            "ContextScope": "TargetEntity"
                        },
                        {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill08"}
                    ]
                },
                "ConsiderAxisList": [{
                    "$type": "RPG.GameCore.CheckPredicateAxis",
                    "Predicate": {
                        "$type": "RPG.GameCore.ByAnd",
                        "PredicateList": [
                            {"$type": "RPG.GameCore.ByCompareDynamicValue", "DynamicKey": {"Value": "AIFlag"}, "ContextScope": "TargetEntity", "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 0}}},
                            {"$type": "RPG.GameCore.ByCompareMonsterPhase", "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}}
                        ]
                    },
                    "SuccessScore": {"Value": 0.5}
                }]
            },
            {
                "$type": "RPG.GameCore.AIDecisionConfig",
                "DecisionName": "Decision05_ResetToZero",
                "RootTask": {
                    "$type": "RPG.GameCore.SequenceConfig",
                    "TaskList": [
                        {
                            "$type": "RPG.GameCore.DefineDynamicValue",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                            "DynamicKey": {"Value": "AIFlag"},
                            "ContextScope": "TargetEntity"
                        },
                        {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill07"}
                    ]
                },
                "ConsiderAxisList": [{
                    "$type": "RPG.GameCore.CheckPredicateAxis",
                    "Predicate": {
                        "$type": "RPG.GameCore.ByAnd",
                        "PredicateList": [
                            {"$type": "RPG.GameCore.ByCompareDynamicValue", "DynamicKey": {"Value": "AIFlag"}, "ContextScope": "TargetEntity", "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 5}}},
                            {"$type": "RPG.GameCore.ByCompareMonsterPhase", "CompareType": "Equal", "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}}
                        ]
                    },
                    "SuccessScore": {"Value": 0.5}
                }]
            }
        ]
    });

    let (compiled, initial_dynamics, ai_json, spec) =
        compile_synthetic_monster(801502299, &["Skill07", "Skill08"], &[], char_cfg, ai_doc);
    assert_eq!(spec.initial_ai_flag, 0);
    let mut sim = load_compiled_monster_into_sim(
        910108,
        "reset_boss",
        &compiled,
        &initial_dynamics,
        &ai_json,
    );

    // Turn 1: AIFlag=0 -> Skill08 (sets AIFlag=5).
    assert_eq!(run_ai_turn_ability(&mut sim, "reset_boss"), "Reset_Skill08");
    // Turn 2: AIFlag=5 -> Skill07 (DefineDynamicValue("AIFlag") without ResetValue -> resets AIFlag=0).
    assert_eq!(run_ai_turn_ability(&mut sim, "reset_boss"), "Reset_Skill07");
    assert_eq!(
        sim.world
            .entity_dynamics
            .get(&("reset_boss".to_string(), dotnet_hash("AIFlag")))
            .copied(),
        Some(0.0),
        "DefineDynamicValue(\"AIFlag\") omitting ResetValue must reset AIFlag to 0.0"
    );
    // Turn 3: back at AIFlag=0 -> Skill08 (NOT repeating Skill07!).
    assert_eq!(
        run_ai_turn_ability(&mut sim, "reset_boss"),
        "Reset_Skill08",
        "After AIFlag resets 5 -> 0, Turn 3 must cast Skill08, not stay stuck at AIFlag=5"
    );
}

// ---------------------------------------------------------------------------
// 5. Real-data TBGD 4.8.0 compiled AI contracts + Vtuber_00 anti-regression
// ---------------------------------------------------------------------------
#[test]
#[ignore = "requires TBGD 4.8.0"]
fn real_data_cat1_compiled_ai_contracts_and_vtuber_regression() {
    let root = resolve_tbgd_root().expect("TBGD 4.8.0 root not found; set HSR_AXIS_DATA");
    let index = AbilityIndex::load_with_cache(&root, None).unwrap();
    let mut loader = GameDataLoader::with_ability_index(root, index.into());
    let ability_index = loader.ability_index.clone().unwrap();

    // 1a: LycanMecha 2033010 in MoC 30107051 -> initial_ai_flag=1, Phase_Flag=1.
    let st_lycan = load_stage(&mut loader.tables, &ability_index, 30107051).unwrap();
    let lycan = st_lycan.waves[0]
        .monsters
        .iter()
        .find(|m| m.monster_id == 2033010)
        .expect("2033010 in 30107051 wave 1");
    let (_, _, lycan_dyn) = collect_monster_blueprint_extras(&mut loader.tables, lycan).unwrap();
    let lycan_ai: EnemyAISpec = serde_json::from_str(
        &compile_monster_ai_json(&mut loader.tables, &ability_index, lycan).unwrap(),
    )
    .unwrap();
    assert_eq!(lycan_ai.initial_ai_flag, 1);
    assert_eq!(
        lycan_dyn.get(&dotnet_hash("Phase_Flag")).copied(),
        Some(1.0),
        "LycanMecha 2033010 must initialize Phase_Flag=1"
    );

    // 1b: Kafka AS 200401401 in 420271 -> SummonEliteID_1..4 bound; Dinosaur_01_IF 301301201 -> AIFlag_IF=1.
    let st_kafka = load_stage(&mut loader.tables, &ability_index, 420271).unwrap();
    let kafka = &st_kafka.waves[0].monsters[0];
    assert_eq!(kafka.monster_id, 200401401);
    let (_, _, kafka_dyn) = collect_monster_blueprint_extras(&mut loader.tables, kafka).unwrap();
    for (k, id) in [
        ("SummonEliteID_1", 800302201.0),
        ("SummonEliteID_2", 800301201.0),
        ("SummonEliteID_3", 300301401.0),
        ("SummonEliteID_4", 301301201.0),
    ] {
        assert_eq!(
            kafka_dyn.get(&dotnet_hash(k)).copied(),
            Some(id),
            "Kafka 200401401 must bind {k}={id}"
        );
    }
    let dino01 = compile_monster(
        &mut loader.tables,
        &ability_index,
        301301201,
        60,
        None,
        None,
        false,
    )
    .unwrap();
    let (_, _, dino01_dyn) = collect_monster_blueprint_extras(&mut loader.tables, &dino01).unwrap();
    assert_eq!(
        dino01_dyn.get(&dotnet_hash("AIFlag_IF")).copied(),
        Some(1.0),
        "Dinosaur_01_IF 301301201 must initialize AIFlag_IF=1"
    );

    // 1d: Huanlong AS 801502202 in 420212 -> initial_ai_flag=0, Phase_Flag=1.
    let st_hl = load_stage(&mut loader.tables, &ability_index, 420212).unwrap();
    let hl = &st_hl.waves[0].monsters[0];
    assert_eq!(hl.monster_id, 801502202);
    let (_, _, hl_dyn) = collect_monster_blueprint_extras(&mut loader.tables, hl).unwrap();
    let hl_ai: EnemyAISpec = serde_json::from_str(
        &compile_monster_ai_json(&mut loader.tables, &ability_index, hl).unwrap(),
    )
    .unwrap();
    assert_eq!(
        hl_ai.initial_ai_flag, 0,
        "Huanlong AS 801502202 must compile with initial_ai_flag=0"
    );
    assert_eq!(
        hl_dyn.get(&dotnet_hash("Phase_Flag")).copied(),
        Some(1.0),
        "Huanlong AS 801502202 must initialize Phase_Flag=1"
    );

    // Anti-regression: Vtuber_00 5014010 in MoC 30120121 -> initial_ai_flag=1 (NOT 0).
    let st_vt = load_stage(&mut loader.tables, &ability_index, 30120121).unwrap();
    let vt = st_vt
        .waves
        .iter()
        .flat_map(|w| w.monsters.iter())
        .find(|m| m.monster_id == 5014010)
        .expect("5014010 in MoC 30120121");
    let vt_ai: EnemyAISpec = serde_json::from_str(
        &compile_monster_ai_json(&mut loader.tables, &ability_index, vt).unwrap(),
    )
    .unwrap();
    assert_eq!(
        vt_ai.initial_ai_flag, 1,
        "Vtuber_00 5014010 must keep initial_ai_flag=1"
    );
}

// ---------------------------------------------------------------------------
// 6. Real-data 1a: LycanMecha (`2033010`) in MoC `30107051` (G1017, Node 1, Lv 78)
// ---------------------------------------------------------------------------
#[test]
#[ignore = "requires TBGD 4.8.0"]
fn real_data_cat1_lycanmecha_moc_30107051() {
    let root = resolve_tbgd_root().expect("TBGD 4.8.0 root not found; set HSR_AXIS_DATA");
    let index = AbilityIndex::load_with_cache(&root, None).unwrap();
    let mut loader = GameDataLoader::with_ability_index(root, index.into());

    let input = BattleInput {
        avatars: starter_team(),
        stage_id: 30107051,
        endgame: Endgame::MemoryOfChaos(ChallengeOptions {
            group_id: 1017,
            tierce: false,
            selected_buff_id: None,
        }),
        active_knights: Vec::new(),
        challenge_history: Vec::new(),
        training: Some(Training::MaxAvailable),
        pre_battle: None,
        initial_bp: 3,
        max_turns: 120,
        elation_damage: true,
        manual_assist_ultra: false,
    };
    let seed = 910111;
    let mut session = Session::new(&input, &mut loader, seed).unwrap();

    let is_lycan_ai_skill = |ab: &str| {
        matches!(
            ab,
            "Monster_W2_LycanMecha_00_Skill01_Phase01"
                | "Monster_W2_LycanMecha_00_Skill02_Phase01"
                | "Monster_W2_LycanMecha_00_Skill04_Phase01"
                | "Monster_W2_LycanMecha_00_Skill05_Phase01"
        )
    };

    for _ in 0..80 {
        match session.advance() {
            Boundary::Decision(menu) => {
                let lycan_ai_turns: Vec<String> = session
                    .trace()
                    .turns
                    .iter()
                    .filter(|t| {
                        t.actor_name.contains("2033010") && is_lycan_ai_skill(&t.ability_name)
                    })
                    .map(|t| t.ability_name.clone())
                    .collect();
                if lycan_ai_turns.len() >= 2 {
                    break;
                }
                let step = pick_simple_command(&menu);
                session.submit(&step).unwrap();
            }
            Boundary::Terminal(_) => break,
            Boundary::Unknown(gap) => {
                panic!("MoC 30107051 hit unexpected Unknown gap: {gap:?}");
            }
            other => panic!("unexpected boundary: {other:?}"),
        }
    }

    let lycan_ai_turns: Vec<String> = session
        .trace()
        .turns
        .iter()
        .filter(|t| t.actor_name.contains("2033010") && is_lycan_ai_skill(&t.ability_name))
        .map(|t| t.ability_name.clone())
        .collect();
    assert!(
        lycan_ai_turns.len() >= 2,
        "expected >= 2 LycanMecha AI turns, observed {lycan_ai_turns:?}"
    );
    assert_eq!(
        lycan_ai_turns[0],
        "Monster_W2_LycanMecha_00_Skill01_Phase01"
    );
    assert!(
        matches!(
            lycan_ai_turns[1].as_str(),
            "Monster_W2_LycanMecha_00_Skill02_Phase01" | "Monster_W2_LycanMecha_00_Skill04_Phase01"
        ),
        "LycanMecha Turn 2 must be Skill02 (normal) or Skill04 (if Moon Rage triggered): {:?}",
        lycan_ai_turns
    );

    let (review, replay) = replay_axis(&input, &mut loader, session.prefix(), seed);
    assert_eq!(review.consumed, session.prefix().len());
    assert!(!matches!(review.outcome, Outcome::Unknown(_)));
    let replay = replay.expect("replay must succeed");
    assert_eq!(session.trace().random, replay.trace().random);
    assert_eq!(
        serde_json::to_value(session.snapshot()).unwrap(),
        serde_json::to_value(replay.snapshot()).unwrap()
    );
}

// ---------------------------------------------------------------------------
// 7. Real-data 1b: Kafka AS (`420271`, G3009 Buff `3111055`)
//    Distinct `800302201` & `800301201` summons + `SkillIF01` Predicate isolation
// ---------------------------------------------------------------------------
#[test]
#[ignore = "requires TBGD 4.8.0"]
fn real_data_cat1_kafka_as_420271() {
    let root = resolve_tbgd_root().expect("TBGD 4.8.0 root not found; set HSR_AXIS_DATA");
    let index = AbilityIndex::load_with_cache(&root, None).unwrap();
    let mut loader = GameDataLoader::with_ability_index(root, index.into());

    let input = BattleInput {
        avatars: starter_team(),
        stage_id: 420271,
        endgame: Endgame::ApocalypticShadow(ChallengeOptions {
            group_id: 3009,
            tierce: false,
            selected_buff_id: Some(3111055),
        }),
        active_knights: Vec::new(),
        challenge_history: Vec::new(),
        training: Some(Training::MaxAvailable),
        pre_battle: None,
        initial_bp: 3,
        max_turns: 120,
        elation_damage: true,
        manual_assist_ultra: false,
    };
    let seed = 910112;
    let mut session = Session::new(&input, &mut loader, seed).unwrap();
    let mut saw_distinct_summons = false;
    let mut saw_kafka_skill_if01 = false;
    let mut saw_elite01_post_if01_turn = false;

    for _ in 0..160 {
        match session.advance() {
            Boundary::Decision(menu) => {
                let snap = session.snapshot();
                let enemy_mids: Vec<i32> = snap
                    .units
                    .iter()
                    .filter(|u| u.entity.is_enemy && u.entity.current_hp > 0.0)
                    .map(|u| u.entity.monster_id)
                    .collect();
                if enemy_mids.contains(&800302201) && enemy_mids.contains(&800301201) {
                    let count_022 = enemy_mids.iter().filter(|&&id| id == 800302201).count();
                    assert_eq!(
                        count_022, 1,
                        "Kafka Phase 1 must summon distinct 800302201 + 800301201, not duplicate 800302201: {enemy_mids:?}"
                    );
                    saw_distinct_summons = true;
                }

                // 800302201 must NEVER carry Dinosaur00's assist buff.
                assert!(
                    !snap.modifiers.iter().any(|m| {
                        m.owner.contains("800302201")
                            && m.name == "Monster_W3_Dinosaur_00_MonsterAssistBuff"
                    }),
                    "800302201 must never receive Dinosaur00 assist buff from Kafka SkillIF01"
                );

                let turns = session.trace().turns;
                if let Some(if01_idx) = turns
                    .iter()
                    .position(|t| t.ability_name.contains("Kafka_00_SkillIF01"))
                {
                    saw_kafka_skill_if01 = true;
                    if turns[if01_idx + 1..]
                        .iter()
                        .any(|t| t.actor_name.contains("800302201"))
                    {
                        saw_elite01_post_if01_turn = true;
                        break;
                    }
                }

                let step = pick_simple_command(&menu);
                session.submit(&step).unwrap();
            }
            Boundary::Terminal(_) => break,
            Boundary::Unknown(gap) => {
                panic!("Kafka AS 420271 hit unexpected Unknown gap: {gap:?}");
            }
            other => panic!("unexpected boundary: {other:?}"),
        }
    }

    assert!(
        saw_distinct_summons,
        "expected Kafka AS 420271 Phase 1 to summon distinct 800302201 and 800301201"
    );
    assert!(
        saw_kafka_skill_if01 && saw_elite01_post_if01_turn,
        "expected Kafka SkillIF01 followed by a valid 800302201 AI turn (if01={saw_kafka_skill_if01}, post={saw_elite01_post_if01_turn})"
    );

    let (review, replay) = replay_axis(&input, &mut loader, session.prefix(), seed);
    assert_eq!(review.consumed, session.prefix().len());
    assert!(!matches!(review.outcome, Outcome::Unknown(_)));
    let replay = replay.expect("replay must succeed");
    assert_eq!(session.trace().random, replay.trace().random);
    assert_eq!(
        serde_json::to_value(session.snapshot()).unwrap(),
        serde_json::to_value(replay.snapshot()).unwrap()
    );
}

// ---------------------------------------------------------------------------
// 8. Real-data 1c: AML Boss AS (`420291`, G3010 Buff `3111046`)
//    Body parts `IdentifyType` 1/2/3 + `Part2` (`801314501`) Turn 1 `Skill08`
// ---------------------------------------------------------------------------
#[test]
#[ignore = "requires TBGD 4.8.0"]
fn real_data_cat1_aml_boss_as_420291() {
    let root = resolve_tbgd_root().expect("TBGD 4.8.0 root not found; set HSR_AXIS_DATA");
    let index = AbilityIndex::load_with_cache(&root, None).unwrap();
    let mut loader = GameDataLoader::with_ability_index(root, index.into());

    let input = BattleInput {
        avatars: starter_team(),
        stage_id: 420291,
        endgame: Endgame::ApocalypticShadow(ChallengeOptions {
            group_id: 3010,
            tierce: false,
            selected_buff_id: Some(3111046),
        }),
        active_knights: Vec::new(),
        challenge_history: Vec::new(),
        training: Some(Training::MaxAvailable),
        pre_battle: None,
        initial_bp: 3,
        max_turns: 120,
        elation_damage: true,
        manual_assist_ultra: false,
    };
    let seed = 910113;
    let mut session = Session::new(&input, &mut loader, seed).unwrap();

    let check_aml_parts = |session: &Session| {
        let snap = session.snapshot();
        let find_part = |mid: i32| {
            snap.units
                .iter()
                .find(|u| u.entity.monster_id == mid)
                .unwrap_or_else(|| panic!("expected AML body part {mid}"))
        };
        let p1 = find_part(801214601);
        let p2 = find_part(801314501);
        let p3 = find_part(801214701);
        assert_eq!(p1.entity.body_part_identify_type, Some(1));
        assert_eq!(p2.entity.body_part_identify_type, Some(2));
        assert_eq!(p3.entity.body_part_identify_type, Some(3));
        assert!(p1
            .entity
            .body_part_owner
            .as_deref()
            .is_some_and(|o| o.contains("801501201")));
        assert_eq!(p1.entity.body_part_owner, p2.entity.body_part_owner);
        assert_eq!(p2.entity.body_part_owner, p3.entity.body_part_owner);
    };

    let mut verified_parts = false;
    let mut hit_out_of_scope_random_config = false;
    for _ in 0..120 {
        match session.advance() {
            Boundary::Decision(menu) => {
                if !verified_parts {
                    check_aml_parts(&session);
                    verified_parts = true;
                }

                let part2_turns: Vec<String> = session
                    .trace()
                    .turns
                    .iter()
                    .filter(|t| t.actor_name.contains("801314501"))
                    .map(|t| t.ability_name.clone())
                    .collect();
                if !part2_turns.is_empty() {
                    break;
                }

                let step = pick_simple_command(&menu);
                session.submit(&step).unwrap();
            }
            Boundary::Terminal(_) => break,
            Boundary::Unknown(gap) => {
                // AML Part2 acts before speed-100 starter allies via OneMore:
                // Action 1 = Skill08 (AIFlag=1), Action 2 = Skill13 (AIFlag=2).
                // Skill13_Phase02 currently hits an unrelated out-of-scope RandomConfig gap;
                // verify Cat 1c succeeded completely (zero "no eligible enemy AI decision",
                // all 3 body parts bound, Action 1 Skill08 executed, and Action 2 entered Skill13).
                assert!(
                    !gap.detail.contains("no eligible enemy AI decision"),
                    "AML Boss AS 420291 must not fail with Cat 1 AI error: {gap:?}"
                );
                assert!(
                    gap.detail
                        .contains("Monster_AML_Boss_00_Part2_IF_Skill13_Phase02")
                        && gap.detail.contains("RandomConfig"),
                    "AML Boss AS 420291 hit unexpected non-RandomConfig Unknown gap: {gap:?}"
                );
                check_aml_parts(&session);
                verified_parts = true;
                hit_out_of_scope_random_config = true;
                break;
            }
            other => panic!("unexpected boundary: {other:?}"),
        }
    }

    assert!(verified_parts, "expected AML Boss parts 1/2/3 to spawn");
    let part2_turns: Vec<String> = session
        .trace()
        .turns
        .iter()
        .filter(|t| t.actor_name.contains("801314501"))
        .map(|t| t.ability_name.clone())
        .collect();
    assert!(
        !part2_turns.is_empty(),
        "expected >= 1 AML Part2 turn, observed {part2_turns:?}"
    );
    assert_eq!(
        part2_turns[0], "Monster_AML_Boss_00_Part2_IF_Skill08_Phase01",
        "AML Part2 Turn 1 with healthy Part3 must select Skill08"
    );

    if !hit_out_of_scope_random_config {
        let (review, replay) = replay_axis(&input, &mut loader, session.prefix(), seed);
        assert_eq!(review.consumed, session.prefix().len());
        assert!(!matches!(review.outcome, Outcome::Unknown(_)));
        let replay = replay.expect("replay must succeed");
        assert_eq!(session.trace().random, replay.trace().random);
        assert_eq!(
            serde_json::to_value(session.snapshot()).unwrap(),
            serde_json::to_value(replay.snapshot()).unwrap()
        );
    }
}

// ---------------------------------------------------------------------------
// 9. Real-data 1d: Huanlong AS (`420212`, G3006 Buff `3111038`)
//    Phase 1 exact skill sequence `Skill08 -> Skill01 -> Skill02 -> Skill01 -> Skill03 -> Skill07`
// ---------------------------------------------------------------------------
#[test]
#[ignore = "requires TBGD 4.8.0"]
fn real_data_cat1_huanlong_as_420212() {
    let root = resolve_tbgd_root().expect("TBGD 4.8.0 root not found; set HSR_AXIS_DATA");
    let index = AbilityIndex::load_with_cache(&root, None).unwrap();
    let mut loader = GameDataLoader::with_ability_index(root, index.into());

    let input = BattleInput {
        avatars: starter_team(),
        stage_id: 420212,
        endgame: Endgame::ApocalypticShadow(ChallengeOptions {
            group_id: 3006,
            tierce: false,
            selected_buff_id: Some(3111038),
        }),
        active_knights: Vec::new(),
        challenge_history: Vec::new(),
        training: Some(Training::MaxAvailable),
        pre_battle: None,
        initial_bp: 3,
        max_turns: 120,
        elation_damage: true,
        manual_assist_ultra: false,
    };
    let seed = 910114;
    let mut session = Session::new(&input, &mut loader, seed).unwrap();

    for _ in 0..160 {
        match session.advance() {
            Boundary::Decision(menu) => {
                let hl_turns: Vec<String> = session
                    .trace()
                    .turns
                    .iter()
                    .filter(|t| t.actor_name.contains("801502202"))
                    .map(|t| t.ability_name.clone())
                    .collect();
                if hl_turns.len() >= 7 {
                    break;
                }
                let step = pick_simple_command(&menu);
                session.submit(&step).unwrap();
            }
            Boundary::Terminal(_) => break,
            Boundary::Unknown(gap) => {
                panic!("Huanlong AS 420212 hit unexpected Unknown gap: {gap:?}");
            }
            other => panic!("unexpected boundary: {other:?}"),
        }
    }

    let hl_turns: Vec<String> = session
        .trace()
        .turns
        .iter()
        .filter(|t| t.actor_name.contains("801502202"))
        .map(|t| t.ability_name.clone())
        .collect();
    assert!(
        hl_turns.len() >= 7,
        "expected >= 7 Huanlong Phase 1 AI actions, observed {hl_turns:?}"
    );
    assert_eq!(
        hl_turns[..7],
        [
            "Monster_W2_Huanlong_00_IF_Skill08_Phase01",
            "Monster_W2_Huanlong_00_Skill01_Phase01",
            "Monster_W2_Huanlong_00_IF_Skill02_Phase01",
            "Monster_W2_Huanlong_00_Skill01_Phase01",
            "Monster_W2_Huanlong_00_IF_Skill03_Phase01",
            "Monster_W2_Huanlong_00_IF_Skill07_Phase01",
            "Monster_W2_Huanlong_00_IF_Skill08_Phase01",
        ],
        "Huanlong AS 420212 Phase 1 sequence must match raw Monster_W2_Huanlong_00_AI_IF.json (Skill07 resets AIFlag->0 for Skill08)"
    );

    let (review, replay) = replay_axis(&input, &mut loader, session.prefix(), seed);
    assert_eq!(review.consumed, session.prefix().len());
    assert!(!matches!(review.outcome, Outcome::Unknown(_)));
    let replay = replay.expect("replay must succeed");
    assert_eq!(session.trace().random, replay.trace().random);
    assert_eq!(
        serde_json::to_value(session.snapshot()).unwrap(),
        serde_json::to_value(replay.snapshot()).unwrap()
    );
}
