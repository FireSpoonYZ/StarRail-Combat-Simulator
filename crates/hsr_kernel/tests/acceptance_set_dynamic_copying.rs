//! Isolated acceptance tests for `RPG.GameCore.SetDynamicValueByCopying`
//! across the ConfigAbility VM (direct tasks, compiled IR, modifiers, all 6
//! `TargetContextScope` values, `FromModifierName`/`ParamModifier`, custom keys,
//! `OnDynamicValueChange` listeners, and `can_suspend` retarget continuations)
//! and Enemy AI (static & dynamic root `AIFlag` propagation, grounded in
//! `Monster_W4_Hearse_00_AI_IF.json` on Apocalyptic Shadow Stage `420592`).
//!
//! All expectations are derived strictly from raw 4.8.0 game configs and public
//! `hsr_data` / `hsr_kernel` contracts. Zero blind-test setups or seeds are used.

use hsr_data::{
    compile_monster_ai_json, dotnet_hash, AbilityIndex, CompiledMonsterSkillSpec,
    CompiledMonsterSpec, ExcelTables, GameDataLoader, MemoryDataStore,
};
use hsr_kernel::{
    axis::{
        session::{replay_axis, Boundary, Outcome, Session, Step},
        Avatar, BattleInput, ChallengeOptions, Endgame, Training,
    },
    entity::{Entity, EntityId},
    priority_table::ActionKind,
    simulator::{
        strict::{Advance, Command, Decision, Window},
        ActorSkillSet, TurnSimulator,
    },
    vm::{
        executor::BattleWorld,
        random::{RandomKind, RandomPoint},
        target_alias::ExecutionContext,
    },
};
use rustc_hash::FxHashMap;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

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
    // Minimal non-blind 4-star starter team with matching-path 3-star LCs and zero relics.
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

fn nikadory_self_alias_json() -> Value {
    // Verbatim GlobalTargetAlias from Config/ConfigAbility/Monster/Monster_W4_Nikadory_00_Ability.json.
    json!({
        "$type": "RPG.GameCore.TargetSequence",
        "Sequence": [
            {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
            {
                "$type": "RPG.GameCore.TargetFilter",
                "Predicate": {
                    "$type": "RPG.GameCore.ByAny",
                    "PredicateList": [
                        {
                            "$type": "RPG.GameCore.ByCompareMonsterUniqueID",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                            "TargetMonsterUniqueID": {"IsDynamic": false, "FixedValue": {"Value": 401401}}
                        },
                        {
                            "$type": "RPG.GameCore.ByCompareMonsterID",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                            "TargetMonsterID": {"IsDynamic": false, "FixedValue": {"Value": 9004112}}
                        }
                    ]
                }
            }
        ]
    })
}

fn add_world_entity(world: &mut BattleWorld, id: u32, name: &str, is_enemy: bool) {
    let ent = Entity::new(EntityId(id), name, 100.0, 2000.0, is_enemy);
    world.add_entity(ent);
}

fn add_dummy_hero(sim: &mut TurnSimulator, id: u32, name: &str, speed: f64, spawn_seq: usize) {
    let mut hero = Entity::new(EntityId(id), name, speed, 5000.0, false);
    hero.avatar_id = 1001;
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
// 1. Basic cross-entity copy, float precision, direction, and compiled IR path
// ---------------------------------------------------------------------------
#[test]
fn copy_basic_cross_entity_and_direction() {
    let mut world = BattleWorld::new();
    add_world_entity(&mut world, 1, "src", true);
    add_world_entity(&mut world, 2, "dst", true);

    let h_src = dotnet_hash("SrcKey");
    let h_dst = dotnet_hash("DstKey");
    world.entity_dynamics.insert_str("src", h_src, 42.5);
    world.entity_dynamics.insert_str("dst", h_dst, 9.0);

    let task = json!({
        "$type": "RPG.GameCore.SetDynamicValueByCopying",
        "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
        "FromDynamicKey": {"Value": "SrcKey"},
        "ToTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
        "ToDynamicKey": {"Value": "DstKey"}
    });

    // Subcase A: direct execute_task
    let mut ctx = ExecutionContext::new("dst", "TestCopyDirect");
    ctx.param_entity_id = Some("src".into());
    world.execute_task(&task, &mut ctx).unwrap();

    assert_eq!(world.entity_dynamics.get_str("dst", h_dst), Some(42.5));
    assert_eq!(world.entity_dynamics.get_str("src", h_src), Some(42.5));
    assert_eq!(world.entity_dynamics.get_str("src", h_dst), None);
    assert_eq!(world.entity_dynamics.get_str("dst", h_src), None);

    // Subcase B: compiled ability IR via execute_ability
    world.entity_dynamics.insert_str("src", h_src, -17.75);
    world.entity_dynamics.insert_str("dst", h_dst, 3.0);
    world.bundle_mut().load_ability_value(
        "CompiledCopyAbility",
        &json!({
            "TargetInfo": {"TargetType": "Caster"},
            "OnStart": [task]
        }),
    );
    let mut ab_ctx = ExecutionContext::new("dst", "CompiledCopyAbility");
    ab_ctx.param_entity_id = Some("src".into());
    world
        .execute_ability("CompiledCopyAbility", ab_ctx, "OnStart")
        .unwrap();

    assert_eq!(world.entity_dynamics.get_str("dst", h_dst), Some(-17.75));
    assert_eq!(world.entity_dynamics.get_str("src", h_src), Some(-17.75));
    assert_eq!(world.entity_dynamics.get_str("src", h_dst), None);
    assert_eq!(world.entity_dynamics.get_str("dst", h_src), None);
}

// ---------------------------------------------------------------------------
// 2. Same-key copy MUST read from `FromTargetType`, never caller local/mod shadow
// Grounded in 256/876 same-key configs (Monster_W4_Hearse_00_AI_IF, RobinS)
// ---------------------------------------------------------------------------
#[test]
fn copy_same_key_does_not_bleed_caller_local_or_modifier_shadow() {
    let mut world = BattleWorld::new();
    add_world_entity(&mut world, 1, "src", true);
    add_world_entity(&mut world, 2, "dst", true);
    world
        .bundle_mut()
        .load_global_modifier_value("DstShadowMod", &json!({}));

    let h_x = dotnet_hash("X");
    world.entity_dynamics.insert_str("src", h_x, 3.0);
    world.entity_dynamics.insert_str("dst", h_x, 99.0);

    let uid = world
        .grant_modifier_simple("dst", "dst", "DstShadowMod")
        .unwrap()
        .expect("modifier uid");
    world
        .modifier_engine
        .get_modifier_mut(uid)
        .unwrap()
        .dynamic_values
        .insert(h_x, 88.0);

    let mut ctx = ExecutionContext::new("dst", "SameKeyAbility");
    ctx.modifier_owner_id = Some("dst".into());
    ctx.modifier_uid = Some(uid);
    ctx.param_entity_id = Some("src".into());
    ctx.local_dynamics.insert(h_x, 77.0);
    let mut tpl = FxHashMap::default();
    tpl.insert(h_x, 66.0);
    ctx.template_dynamics = Some(Arc::new(tpl));

    let task = json!({
        "$type": "RPG.GameCore.SetDynamicValueByCopying",
        "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
        "FromDynamicKey": {"Value": "X"},
        "ToTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
        "ToDynamicKey": {"Value": "X"},
        "TargetContextScope": "TargetEntity"
    });
    world.execute_task(&task, &mut ctx).unwrap();

    assert_eq!(world.entity_dynamics.get_str("dst", h_x), Some(3.0));
    assert_eq!(world.entity_dynamics.get_str("src", h_x), Some(3.0));
    // Dst modifier shadow remains isolated because TargetContextScope was TargetEntity.
    assert_eq!(
        world
            .modifier_engine
            .get_modifier(uid)
            .unwrap()
            .dynamic_values
            .get(&h_x)
            .copied(),
        Some(88.0)
    );
}

// ---------------------------------------------------------------------------
// 3. Missing source key yields 0.0 (no caster/level bleed); 0.0 & negative overwrite
// ---------------------------------------------------------------------------
#[test]
fn copy_missing_source_key_and_zero_negative_overwrite() {
    let mut world = BattleWorld::new();
    add_world_entity(&mut world, 1, "src", true);
    add_world_entity(&mut world, 2, "dst", true);
    add_world_entity(&mut world, 3, "caster", true);

    let h_k = dotnet_hash("K");
    let h_to = dotnet_hash("ToKey");
    let h_zero = dotnet_hash("Zero");
    let h_neg = dotnet_hash("Neg");
    let h_out = dotnet_hash("Out");

    // Seed decoys on dst, caster, and __LEVEL__ (src deliberately lacks K).
    world.entity_dynamics.insert_str("dst", h_k, 55.0);
    world.entity_dynamics.insert_str("caster", h_k, 55.0);
    world.entity_dynamics.insert_str("__LEVEL__", h_k, 55.0);
    world.entity_dynamics.insert_str("dst", h_to, 12.0);

    let mut ctx = ExecutionContext::new("caster", "MissingKeyAbility");
    ctx.param_entity_id = Some("src".into());
    ctx.modifier_owner_id = Some("dst".into());
    ctx.local_dynamics.insert(h_k, 55.0);

    let copy_missing = json!({
        "$type": "RPG.GameCore.SetDynamicValueByCopying",
        "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
        "FromDynamicKey": {"Value": "K"},
        "ToTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
        "ToDynamicKey": {"Value": "ToKey"}
    });
    world.execute_task(&copy_missing, &mut ctx).unwrap();
    assert_eq!(world.entity_dynamics.get_str("dst", h_to), Some(0.0));

    // Overwrite non-zero with explicit 0.0 and negative -3.25.
    world.entity_dynamics.insert_str("src", h_zero, 0.0);
    world.entity_dynamics.insert_str("src", h_neg, -3.25);
    world.entity_dynamics.insert_str("dst", h_out, 10.0);

    let copy_zero = json!({
        "$type": "RPG.GameCore.SetDynamicValueByCopying",
        "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
        "FromDynamicKey": {"Value": "Zero"},
        "ToTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
        "ToDynamicKey": {"Value": "Out"}
    });
    world.execute_task(&copy_zero, &mut ctx).unwrap();
    assert_eq!(world.entity_dynamics.get_str("dst", h_out), Some(0.0));

    let copy_neg = json!({
        "$type": "RPG.GameCore.SetDynamicValueByCopying",
        "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
        "FromDynamicKey": {"Value": "Neg"},
        "ToTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
        "ToDynamicKey": {"Value": "Out"}
    });
    world.execute_task(&copy_neg, &mut ctx).unwrap();
    assert_eq!(world.entity_dynamics.get_str("dst", h_out), Some(-3.25));
}

// ---------------------------------------------------------------------------
// 4. Empty `FromTargetType` MUST NOT silently fall back to `ctx.caster_id`
// ---------------------------------------------------------------------------
#[test]
fn copy_empty_from_target_does_not_fallback_to_caster() {
    let mut world = BattleWorld::new();
    add_world_entity(&mut world, 1, "caster", true);
    add_world_entity(&mut world, 2, "dst", true);

    let h_flag = dotnet_hash("AIFlag");
    let h_out = dotnet_hash("Out");
    world.entity_dynamics.insert_str("caster", h_flag, 5.0);
    world.entity_dynamics.insert_str("dst", h_out, 11.0);

    let task = json!({
        "$type": "RPG.GameCore.SetDynamicValueByCopying",
        "FromTargetType": {
            "$type": "RPG.GameCore.TargetSequence",
            "Sequence": [
                {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
                {
                    "$type": "RPG.GameCore.TargetFilter",
                    "Predicate": {
                        "$type": "RPG.GameCore.ByIsContainModifier",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                        "ModifierName": {"Value": "Modifier_Nobody_Has"}
                    }
                }
            ]
        },
        "FromDynamicKey": {"Value": "AIFlag"},
        "ToTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
        "ToDynamicKey": {"Value": "Out"}
    });

    let mut ctx = ExecutionContext::new("caster", "EmptyFromAbility");
    ctx.modifier_owner_id = Some("dst".into());
    world.execute_task(&task, &mut ctx).unwrap();

    let out_val = world.entity_dynamics.get_str("dst", h_out).unwrap_or(0.0);
    assert_ne!(
        out_val, 5.0,
        "empty FromTargetType must never fall back to caster_id"
    );
    assert!(
        out_val == 0.0 || out_val == 11.0,
        "expected 0.0 or unchanged 11.0, got {out_val}"
    );
    assert_eq!(world.entity_dynamics.get_str("caster", h_flag), Some(5.0));
}

// ---------------------------------------------------------------------------
// 5. `FromModifierName` isolation, missing modifier (no entity fallback), and
//    `"ParamModifier"` resolution via `ctx.callback_modifier_uid`
// Grounded in 460/876 `FromModifierName` & 18/876 `"ParamModifier"` raw configs
// ---------------------------------------------------------------------------
#[test]
fn copy_from_modifier_name_isolation_missing_modifier_and_param_modifier() {
    let mut world = BattleWorld::new();
    add_world_entity(&mut world, 1, "src", true);
    add_world_entity(&mut world, 2, "dst", true);
    for m in ["ModA", "M1", "M2"] {
        world.bundle_mut().load_global_modifier_value(m, &json!({}));
    }

    let h_mdf = dotnet_hash("MDF_Val");
    let h_delta = dotnet_hash("Delta");
    let h_out = dotnet_hash("Out");

    // Put decoy values on entity_dynamics to catch any entity fallback when FromModifierName is set.
    world.entity_dynamics.insert_str("src", h_mdf, 999.0);
    world.entity_dynamics.insert_str("src", h_delta, 888.0);
    world.entity_dynamics.insert_str("dst", h_out, 1.0);

    let uid_a = world
        .grant_modifier_simple("src", "src", "ModA")
        .unwrap()
        .unwrap();
    world
        .modifier_engine
        .get_modifier_mut(uid_a)
        .unwrap()
        .dynamic_values
        .insert(h_mdf, 7.5);

    let mut ctx = ExecutionContext::new("dst", "FromModTest");
    ctx.param_entity_id = Some("src".into());

    // Subcase A: Present modifier reads modifier's dynamic value (7.5, NOT 999.0).
    let copy_mod_a = json!({
        "$type": "RPG.GameCore.SetDynamicValueByCopying",
        "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
        "FromDynamicKey": {"Value": "MDF_Val"},
        "FromModifierName": {"Value": "ModA"},
        "ToTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
        "ToDynamicKey": {"Value": "Out"}
    });
    world.execute_task(&copy_mod_a, &mut ctx).unwrap();
    assert_eq!(world.entity_dynamics.get_str("dst", h_out), Some(7.5));

    // Subcase B: Missing named modifier writes 0.0 (MUST NOT fall back to src entity's 999.0).
    let copy_missing_mod = json!({
        "$type": "RPG.GameCore.SetDynamicValueByCopying",
        "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
        "FromDynamicKey": {"Value": "MDF_Val"},
        "FromModifierName": {"Value": "ModMissing"},
        "ToTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
        "ToDynamicKey": {"Value": "Out"}
    });
    world.execute_task(&copy_missing_mod, &mut ctx).unwrap();
    assert_eq!(world.entity_dynamics.get_str("dst", h_out), Some(0.0));

    // Subcase C: FromModifierName == "ParamModifier" resolves ctx.callback_modifier_uid.
    let uid_m1 = world
        .grant_modifier_simple("src", "src", "M1")
        .unwrap()
        .unwrap();
    let uid_m2 = world
        .grant_modifier_simple("src", "src", "M2")
        .unwrap()
        .unwrap();
    world
        .modifier_engine
        .get_modifier_mut(uid_m1)
        .unwrap()
        .dynamic_values
        .insert(h_delta, 2.0);
    world
        .modifier_engine
        .get_modifier_mut(uid_m2)
        .unwrap()
        .dynamic_values
        .insert(h_delta, 6.0);

    let copy_param_mod = json!({
        "$type": "RPG.GameCore.SetDynamicValueByCopying",
        "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
        "FromDynamicKey": {"Value": "Delta"},
        "FromModifierName": {"Value": "ParamModifier"},
        "ToTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
        "ToDynamicKey": {"Value": "Out"}
    });
    ctx.callback_modifier_uid = Some(uid_m2);
    world.execute_task(&copy_param_mod, &mut ctx).unwrap();
    assert_eq!(world.entity_dynamics.get_str("dst", h_out), Some(6.0));

    // Without callback_modifier_uid, ParamModifier must write 0.0 (never entity's 888.0).
    ctx.callback_modifier_uid = None;
    world.execute_task(&copy_param_mod, &mut ctx).unwrap();
    assert_eq!(world.entity_dynamics.get_str("dst", h_out), Some(0.0));
}

// ---------------------------------------------------------------------------
// 6. Custom key resolution (`{"Custom": true, "Key": "..."}`)
// Grounded in Config/ConfigGlobalTaskListTemplate/GlobalTaskListTemplate_Chess.json
// ---------------------------------------------------------------------------
#[test]
fn copy_custom_dynamic_key_chess_template_pattern() {
    let mut world = BattleWorld::new();
    add_world_entity(&mut world, 1, "caster", false);

    let h_real_src = dotnet_hash("RealLevelKey");
    let h_decoy_src = dotnet_hash("TP_DynamicValue_Origin_ActiveLevel");
    let h_real_dst = dotnet_hash("RealDestKey");
    let h_decoy_dst = dotnet_hash("TP_Dest_Slot");

    world
        .entity_dynamics
        .insert_str("__LEVEL__", h_real_src, 4.0);
    world
        .entity_dynamics
        .insert_str("__LEVEL__", h_decoy_src, 99.0);
    world
        .entity_dynamics
        .insert_str("__LEVEL__", h_decoy_dst, -1.0);

    let mut ctx = ExecutionContext::new("caster", "ChessTemplateAbility");
    ctx.custom_strings.insert(
        "TP_DynamicValue_Origin_ActiveLevel".into(),
        "RealLevelKey".into(),
    );
    ctx.custom_strings
        .insert("TP_Dest_Slot".into(), "RealDestKey".into());

    let task = json!({
        "$type": "RPG.GameCore.SetDynamicValueByCopying",
        "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "LevelEntity"},
        "FromDynamicKey": {"Custom": true, "Key": "TP_DynamicValue_Origin_ActiveLevel"},
        "ToTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "LevelEntity"},
        "ToDynamicKey": {"Custom": true, "Key": "TP_Dest_Slot"}
    });
    world.execute_task(&task, &mut ctx).unwrap();

    assert_eq!(
        world.entity_dynamics.get_str("__LEVEL__", h_real_dst),
        Some(4.0)
    );
    assert_eq!(
        world.entity_dynamics.get_str("__LEVEL__", h_decoy_dst),
        Some(-1.0)
    );
}

// ---------------------------------------------------------------------------
// 7. All 6 `TargetContextScope` values in raw 4.8.0 data + missing modifier_uid
// ---------------------------------------------------------------------------
#[test]
fn copy_all_six_target_context_scopes_and_missing_modifier_uid_safety() {
    let mut world = BattleWorld::new();
    add_world_entity(&mut world, 1, "caster", false);
    add_world_entity(&mut world, 2, "owner", true);
    add_world_entity(&mut world, 3, "src", true);
    world
        .bundle_mut()
        .load_global_modifier_value("ScopeMod", &json!({}));

    let h_val = dotnet_hash("Val");
    world.entity_dynamics.insert_str("src", h_val, 13.0);

    let uid = world
        .grant_modifier_simple("owner", "caster", "ScopeMod")
        .unwrap()
        .unwrap();

    let mut ctx = ExecutionContext::new("caster", "ScopeTestAbility");
    ctx.modifier_owner_id = Some("owner".into());
    ctx.modifier_uid = Some(uid);
    ctx.param_entity_id = Some("src".into());
    ctx.template_dynamics = Some(Arc::new(FxHashMap::default()));

    // 7a. ContextModifier (32x, e.g. MCommon_Windfury)
    let h_mod = dotnet_hash("K_Mod");
    world
        .execute_task(
            &json!({
                "$type": "RPG.GameCore.SetDynamicValueByCopying",
                "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                "FromDynamicKey": {"Value": "Val"},
                "ToDynamicKey": {"Value": "K_Mod"},
                "TargetContextScope": "ContextModifier"
            }),
            &mut ctx,
        )
        .unwrap();
    assert_eq!(
        world
            .modifier_engine
            .get_modifier(uid)
            .unwrap()
            .dynamic_values
            .get(&h_mod)
            .copied(),
        Some(13.0)
    );
    assert_eq!(world.entity_dynamics.get_str("owner", h_mod), None);
    assert_eq!(world.entity_dynamics.get_str("caster", h_mod), None);

    // 7b. ContextModifier with ctx.modifier_uid == None must NOT leak into entity_dynamics.
    let h_mod_none = dotnet_hash("K_ModNone");
    let mut ctx_no_mod = ctx.clone();
    ctx_no_mod.modifier_uid = None;
    world
        .execute_task(
            &json!({
                "$type": "RPG.GameCore.SetDynamicValueByCopying",
                "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                "FromDynamicKey": {"Value": "Val"},
                "ToTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                "ToDynamicKey": {"Value": "K_ModNone"},
                "TargetContextScope": "ContextModifier"
            }),
            &mut ctx_no_mod,
        )
        .unwrap();
    assert_eq!(world.entity_dynamics.get_str("owner", h_mod_none), None);
    assert_eq!(world.entity_dynamics.get_str("caster", h_mod_none), None);

    // 7c. ContextCaster (21x, e.g. Avatar_ElationBattle_*)
    let h_caster = dotnet_hash("K_Caster");
    world
        .execute_task(
            &json!({
                "$type": "RPG.GameCore.SetDynamicValueByCopying",
                "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                "FromDynamicKey": {"Value": "Val"},
                "ToDynamicKey": {"Value": "K_Caster"},
                "TargetContextScope": "ContextCaster"
            }),
            &mut ctx,
        )
        .unwrap();
    assert_eq!(
        world.entity_dynamics.get_str("caster", h_caster),
        Some(13.0)
    );
    assert_eq!(world.entity_dynamics.get_str("owner", h_caster), None);
    assert_eq!(
        world
            .modifier_engine
            .get_modifier(uid)
            .unwrap()
            .dynamic_values
            .get(&h_caster),
        None
    );

    // 7d. ContextOwner (1x, Activity_FateBoss_Ability.json MW2_Yanqing_00_FT_PassiveSkill)
    let h_owner = dotnet_hash("K_Owner");
    world
        .execute_task(
            &json!({
                "$type": "RPG.GameCore.SetDynamicValueByCopying",
                "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                "FromDynamicKey": {"Value": "Val"},
                "ToDynamicKey": {"Value": "K_Owner"},
                "TargetContextScope": "ContextOwner"
            }),
            &mut ctx,
        )
        .unwrap();
    assert_eq!(world.entity_dynamics.get_str("owner", h_owner), Some(13.0));
    assert_eq!(world.entity_dynamics.get_str("caster", h_owner), None);
    assert_eq!(
        world
            .modifier_engine
            .get_modifier(uid)
            .unwrap()
            .dynamic_values
            .get(&h_owner),
        None
    );

    // 7e. TargetEntity + ToTargetType: LevelEntity (2x, Monster_W5_Ripper / Witch)
    let h_level = dotnet_hash("K_Level");
    world
        .execute_task(
            &json!({
                "$type": "RPG.GameCore.SetDynamicValueByCopying",
                "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                "FromDynamicKey": {"Value": "Val"},
                "ToTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "LevelEntity"},
                "ToDynamicKey": {"Value": "K_Level"},
                "TargetContextScope": "TargetEntity"
            }),
            &mut ctx,
        )
        .unwrap();
    assert_eq!(
        world.entity_dynamics.get_str("__LEVEL__", h_level),
        Some(13.0)
    );
    assert_eq!(world.entity_dynamics.get_str("caster", h_level), None);
    assert_eq!(world.entity_dynamics.get_str("owner", h_level), None);

    // 7f. ContextAbility (6x, e.g. BattleEventAbility_ChallengePeakBattle.json)
    let h_ab = dotnet_hash("K_Ab");
    world
        .execute_task(
            &json!({
                "$type": "RPG.GameCore.SetDynamicValueByCopying",
                "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                "FromDynamicKey": {"Value": "Val"},
                "ToDynamicKey": {"Value": "K_Ab"},
                "TargetContextScope": "ContextAbility"
            }),
            &mut ctx,
        )
        .unwrap();
    assert_eq!(ctx.local_dynamics.get(&h_ab).copied(), Some(13.0));
    assert_eq!(
        world.get_equip_dynamic("caster", "ScopeTestAbility", h_ab),
        Some(13.0)
    );
    assert_eq!(
        world.get_equip_dynamic("owner", "ScopeTestAbility", h_ab),
        None
    );
    assert_eq!(world.entity_dynamics.get_str("caster", h_ab), None);
    assert_eq!(world.entity_dynamics.get_str("owner", h_ab), None);

    // 7g. ContextTaskTemplate (5x, GlobalTaskListTemplate.json DealSuperBreakDamage)
    let h_tpl = dotnet_hash("K_Tpl");
    world
        .execute_task(
            &json!({
                "$type": "RPG.GameCore.SetDynamicValueByCopying",
                "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                "FromDynamicKey": {"Value": "Val"},
                "ToDynamicKey": {"Value": "K_Tpl"},
                "TargetContextScope": "ContextTaskTemplate"
            }),
            &mut ctx,
        )
        .unwrap();
    assert_eq!(
        ctx.template_dynamics
            .as_ref()
            .and_then(|m| m.get(&h_tpl))
            .copied(),
        Some(13.0)
    );
    assert_eq!(world.entity_dynamics.get_str("caster", h_tpl), None);
    assert_eq!(world.entity_dynamics.get_str("owner", h_tpl), None);
}

// ---------------------------------------------------------------------------
// 8. Multi-target `ToTargetType`, `OnDynamicValueChange` listener firing, and
//    `can_suspend` retarget continuation parity
// Grounded in Avatar_RobinS_00_Ability.json `OnDynamicValueChange`
// ---------------------------------------------------------------------------
#[test]
fn copy_multi_target_dynamic_change_listener_and_can_suspend_parity() {
    // Subcase A: Multi-target ToTargetType writes to EVERY resolved target, never short-circuiting.
    let mut world = BattleWorld::new();
    add_world_entity(&mut world, 1, "src", true);
    add_world_entity(&mut world, 2, "owner", false);
    add_world_entity(&mut world, 3, "ally2", false);
    world
        .bundle_mut()
        .load_global_modifier_value("OwnerMod", &json!({}));

    let h_shared = dotnet_hash("Shared");
    world.entity_dynamics.insert_str("src", h_shared, 5.0);
    let uid = world
        .grant_modifier_simple("owner", "owner", "OwnerMod")
        .unwrap()
        .unwrap();

    let mut ctx = ExecutionContext::new("owner", "MultiCopy");
    ctx.modifier_owner_id = Some("owner".into());
    ctx.modifier_uid = Some(uid);
    ctx.param_entity_id = Some("src".into());
    world
        .execute_task(
            &json!({
                "$type": "RPG.GameCore.SetDynamicValueByCopying",
                "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                "FromDynamicKey": {"Value": "Shared"},
                "ToTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllTeamMember"},
                "ToDynamicKey": {"Value": "Shared"},
                "TargetContextScope": "TargetEntity"
            }),
            &mut ctx,
        )
        .unwrap();
    assert_eq!(world.entity_dynamics.get_str("owner", h_shared), Some(5.0));
    assert_eq!(world.entity_dynamics.get_str("ally2", h_shared), Some(5.0));

    // Subcase B & C: SetDynamicValueByCopying triggers OnDynamicValueChange whose callback runs
    // a random Retarget(AllEnemy, ByRandom=true, MaxNumber=1), verifying BOTH listener firing
    // AND can_suspend pause/resume parity with direct unpaused execution.
    let h_hyper = dotnet_hash("HyperValue");
    let h_watched = dotnet_hash("Watched");
    let build_sim = || {
        let mut sim = TurnSimulator::new();
        sim.world.set_free_run_rng_seed(Some(20268));
        sim.world.bundle_mut().load_global_modifier_value(
            "WatchHyperMod",
            &json!({
                "OnDynamicValueChange": [{
                    "Key": {"Hash": h_hyper},
                    "ContextScope": "ContextOwner",
                    "Ranges": [{
                        "Min": {"IsDynamic": false, "FixedValue": {"Value": 5.0}},
                        "Max": {"IsDynamic": false, "FixedValue": {"Value": 100.0}},
                        "OnEnterRange": [
                            {
                                "$type": "RPG.GameCore.SetDynamicValue",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                                "DynamicKey": {"Value": "Watched"},
                                "Value": {"IsDynamic": false, "FixedValue": {"Value": 1.0}},
                                "ContextScope": "TargetEntity"
                            },
                            {
                                "$type": "RPG.GameCore.Retarget",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllEnemy"},
                                "ByRandom": true,
                                "MaxNumber": {"IsDynamic": false, "FixedValue": {"Value": 1}},
                                "TaskList": [{
                                    "$type": "RPG.GameCore.SetDynamicEntityParam",
                                    "ReadTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                                    "ParamTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                                    "DynamicKey": "watch_pick"
                                }]
                            }
                        ]
                    }]
                }]
            }),
        );

        let mut hero = Entity::new(EntityId(1), "hero", 200.0, 5000.0, false);
        hero.avatar_id = 1001;
        hero.max_energy = 100.0;
        let mut skills = ActorSkillSet::ally("hero_copy_basic", "hero_copy_basic", "hero_ult");
        skills
            .skill_target_infos
            .insert("Skill01".into(), json!({"TargetType": "EnemySelect"}));
        skills
            .skill_target_infos
            .insert("Skill02".into(), json!({"TargetType": "EnemySelect"}));
        skills
            .skill_target_infos
            .insert("Skill03".into(), json!({"TargetType": "AllEnemy"}));
        sim.world.bundle_mut().load_ability_value(
            "hero_copy_basic",
            &json!({
                "TargetInfo": {"TargetType": "SkillTargetEntityList"},
                "OnStart": [{
                    "$type": "RPG.GameCore.SetDynamicValueByCopying",
                    "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                    "FromDynamicKey": {"Value": "HyperValue"},
                    "ToTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                    "ToDynamicKey": {"Value": "HyperValue"},
                    "TargetContextScope": "TargetEntity"
                }]
            }),
        );
        sim.world
            .bundle_mut()
            .load_ability_value("hero_ult", &json!({"OnStart": []}));
        sim.add_entity(hero, skills);
        sim.set_entity_spawn_seq("hero", 1);

        let e1 = Entity::new(EntityId(2), "enemy_a", 50.0, 2000.0, true);
        let e2 = Entity::new(EntityId(3), "enemy_b", 40.0, 2000.0, true);
        sim.add_entity(e1, ActorSkillSet::enemy(Vec::new()));
        sim.add_entity(e2, ActorSkillSet::enemy(Vec::new()));
        sim.set_entity_spawn_seq("enemy_a", 2);
        sim.set_entity_spawn_seq("enemy_b", 3);

        // Seed hero at 0.0 BEFORE granting watcher so transition 0 -> 5 enters [5, 100].
        sim.world.entity_dynamics.insert_str("hero", h_hyper, 0.0);
        sim.world
            .entity_dynamics
            .insert_str("enemy_a", h_hyper, 5.0);
        sim.world
            .grant_modifier_simple("hero", "hero", "WatchHyperMod")
            .unwrap();
        sim
    };

    // Direct unpaused run
    let mut direct = build_sim();
    let dec = match direct.advance_strict(5).unwrap() {
        Advance::Decision(d) => d,
        other => panic!("expected hero Decision, got {other:?}"),
    };
    assert_eq!(dec.anchor.window, Window::Primary);
    direct
        .submit_strict(
            &dec.anchor,
            &Command::Cast {
                actor: "hero".into(),
                kind: ActionKind::Basic,
                skill_key: "Skill01".into(),
                targets: vec!["enemy_a".into()],
            },
        )
        .unwrap();
    let _ = direct.advance_strict(5).unwrap();
    assert_eq!(
        direct.world.entity_dynamics.get_str("hero", h_hyper),
        Some(5.0)
    );
    assert_eq!(
        direct.world.entity_dynamics.get_str("hero", h_watched),
        Some(1.0)
    );
    let direct_pick =
        direct.world.dynamic_entity_params[&("hero".into(), "watch_pick".into())].clone();
    assert_eq!(direct_pick.len(), 1);
    assert_eq!(direct.world.random_cursor(), 1);

    // Paused retarget run MUST suspend inside OnDynamicValueChange triggered by SetDynamicValueByCopying
    // and match direct unpaused run bit-for-bit on resume(None).
    let mut paused = build_sim();
    paused.world.pause_retargets(true).unwrap();
    let pdec = match paused.advance_strict(5).unwrap() {
        Advance::Decision(d) => d,
        other => panic!("expected hero Decision, got {other:?}"),
    };
    paused
        .submit_strict(
            &pdec.anchor,
            &Command::Cast {
                actor: "hero".into(),
                kind: ActionKind::Basic,
                skill_key: "Skill01".into(),
                targets: vec!["enemy_a".into()],
            },
        )
        .unwrap();
    let pt: RandomPoint = match paused.advance_strict(5).unwrap() {
        Advance::Chance(c) => c,
        other => {
            panic!("expected suspended Retarget Chance inside OnDynamicValueChange, got {other:?}")
        }
    };
    assert_eq!(pt.id.kind, RandomKind::Retarget);
    assert_eq!(pt.candidates.len(), 2);
    let receipt = paused
        .resume_strict(&pt.id, None)
        .unwrap()
        .expect("resuming player cast should return completion receipt");
    assert!(receipt.completed);
    let _ = paused.advance_strict(5).unwrap();

    assert_eq!(
        paused.world.dynamic_entity_params[&("hero".into(), "watch_pick".into())],
        direct_pick
    );
    assert_eq!(paused.world.random_cursor(), direct.world.random_cursor());
    assert_eq!(
        paused.world.entity_dynamics.get_str("hero", h_watched),
        Some(1.0)
    );
}

// ---------------------------------------------------------------------------
// 9. Enemy AI Hearse-Nikadory Phase 2 `AIFlag` copy (flat root, dynamic root,
//    and source-order interleaving with `DefineDynamicValue`)
// Grounded in Config/ConfigAI/Monster_W4_Hearse_00_AI_IF.json
// ---------------------------------------------------------------------------
fn compile_hearse_phase2_ai(dec0_root_task: Value) -> String {
    let cfg_path = "Config/ConfigCharacter/Monster/Synthetic_Hearse_Config.json";
    let ai_path = "Config/ConfigAI/Synthetic_Hearse_AI.json";
    let mut store = MemoryDataStore::new();
    store.insert_json(
        cfg_path,
        json!({
            "SkillList": [
                {"Name": "Skill01", "TargetInfo": {"TargetType": "AllEnemy"}, "EntryAbility": "Synth_Hearse_Skill01"},
                {"Name": "Skill03", "TargetInfo": {"TargetType": "AllEnemy"}, "EntryAbility": "Synth_Hearse_Skill03"},
                {"Name": "Skill04", "TargetInfo": {"TargetType": "AllTeamMember"}, "EntryAbility": "Synth_Hearse_Skill04"}
            ],
            "CustomValues": {"AIFlag": 1}
        }),
    );
    store.insert_json(
        ai_path,
        json!({
            "DecisionList": [
                {
                    "$type": "RPG.GameCore.AIDecisionConfig",
                    "DecisionName": "UseSkill01",
                    "RootTask": dec0_root_task,
                    "ConsiderAxisList": [{
                        "$type": "RPG.GameCore.CheckPredicateAxis",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByIsContainModifier",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                            "ModifierName": {"Value": "OneMore"},
                            "Inverse": true
                        },
                        "SuccessScore": {"Value": 0.5}
                    }]
                },
                {
                    "$type": "RPG.GameCore.AIDecisionConfig",
                    "DecisionName": "UseSkill04",
                    "RootTask": {
                        "$type": "RPG.GameCore.SequenceConfig",
                        "TaskList": [{"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill04"}]
                    },
                    "ConsiderAxisList": [{
                        "$type": "RPG.GameCore.CheckPredicateAxis",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByAnd",
                            "PredicateList": [
                                {
                                    "$type": "RPG.GameCore.ByIsContainModifier",
                                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                                    "ModifierName": {"Value": "OneMore"}
                                },
                                {
                                    "$type": "RPG.GameCore.ByAny",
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
                                            "DynamicKey": {"Value": "AIFlag"},
                                            "ContextScope": "TargetEntity",
                                            "CompareType": "Equal",
                                            "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 2}}
                                        }
                                    ]
                                }
                            ]
                        },
                        "SuccessScore": {"Value": 0.5}
                    }]
                },
                {
                    "$type": "RPG.GameCore.AIDecisionConfig",
                    "DecisionName": "UseSkill03",
                    "RootTask": {
                        "$type": "RPG.GameCore.SequenceConfig",
                        "TaskList": [{"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill03"}]
                    },
                    "ConsiderAxisList": [{
                        "$type": "RPG.GameCore.CheckPredicateAxis",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByAnd",
                            "PredicateList": [
                                {
                                    "$type": "RPG.GameCore.ByIsContainModifier",
                                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                                    "ModifierName": {"Value": "OneMore"}
                                },
                                {
                                    "$type": "RPG.GameCore.ByCompareDynamicValue",
                                    "DynamicKey": {"Value": "AIFlag"},
                                    "ContextScope": "TargetEntity",
                                    "CompareType": "Equal",
                                    "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 3}}
                                }
                            ]
                        },
                        "SuccessScore": {"Value": 0.5}
                    }]
                }
            ]
        }),
    );

    let mut tables = ExcelTables::from_memory(store);
    let mut index = AbilityIndex::default();
    for ab in [
        "Synth_Hearse_Skill01",
        "Synth_Hearse_Skill03",
        "Synth_Hearse_Skill04",
        "Synth_Hearse_Passive",
    ] {
        index.abilities.insert(ab.into(), json!({"OnStart": []}));
    }
    let mut skills_by_key = FxHashMap::default();
    for (idx_i, k) in ["Skill01", "Skill03", "Skill04"].into_iter().enumerate() {
        skills_by_key.insert(
            k.into(),
            CompiledMonsterSkillSpec {
                skill_id: 40140210 + idx_i as i64,
                trigger_key: k.into(),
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
    }
    let monster = CompiledMonsterSpec {
        monster_id: 401402102,
        monster_template_id: 4014021,
        name: "SyntheticHearse".into(),
        rank: "BigBoss".into(),
        level: 80,
        hard_level_group: 1,
        elite_group: 0,
        initial_delay_ratio: 1.0,
        initial_distance: 10000.0,
        stance_count: 1,
        hp: 5000.0,
        raw_hp: 5000.0,
        atk: 100.0,
        def_: 100.0,
        speed: 110.0,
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
        ability_list: vec!["Synth_Hearse_Passive".into()],
        battle_events: Vec::new(),
        custom_value_tags: Vec::new(),
        override_ai_skill_sequence: Vec::new(),
    };
    let ai_str = compile_monster_ai_json(&mut tables, &index, &monster).unwrap();
    let ai_val: Value = serde_json::from_str(&ai_str).unwrap();
    assert_eq!(ai_val["has_one_more"], false);
    ai_str
}

fn run_hearse_scenario(
    ai_json: &str,
    nikadory_flag: f64,
    hearse_initial_flag: i32,
) -> (f64, i32, f64, Vec<String>) {
    let mut sim = TurnSimulator::new();
    sim.world.set_free_run_rng_seed(Some(20261));
    sim.world
        .bundle_mut()
        .load_global_target_alias_value("Monster_W4_Nikadory_00_Self", &nikadory_self_alias_json());
    // Verbatim OneMore & OneMorePerTurn semantics from GlobalModifier_Common_Specific.json.
    sim.world.bundle_mut().load_global_modifier_value(
        "OneMore",
        &json!({
            "LifeTime": 1,
            "LifeStepMoment": "ActionPhaseEnd",
            "BehaviorFlagList": ["OneMore", "LifeStepImmediately"],
            "Stacking": "Merge"
        }),
    );
    sim.world.bundle_mut().load_global_modifier_value(
        "OneMorePerTurn",
        &json!({
            "LifeStepMoment": "ModifierPhase1End",
            "BehaviorFlagList": ["OneMoreCount"],
            "_CallbackList": [{
                "Event": "OnPhase1",
                "CallbackConfig": [{
                    "$type": "RPG.GameCore.AddModifier",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                    "ModifierName": {"Value": "OneMore"}
                }]
            }]
        }),
    );
    sim.world.bundle_mut().load_ability_value(
        "Synth_Hearse_Skill01",
        &json!({
            "TargetInfo": {"TargetType": "AllEnemy"},
            "OnStart": [{
                "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                "Key": {"Value": "UsedSkill01"},
                "AddValue": {"IsDynamic": false, "FixedValue": {"Value": 1}},
                "ContextScope": "TargetEntity"
            }]
        }),
    );
    sim.world.bundle_mut().load_ability_value(
        "Synth_Hearse_Skill03",
        &json!({
            "TargetInfo": {"TargetType": "AllEnemy"},
            "OnStart": [{
                "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                "Key": {"Value": "UsedSkill03"},
                "AddValue": {"IsDynamic": false, "FixedValue": {"Value": 1}},
                "ContextScope": "TargetEntity"
            }]
        }),
    );
    sim.world.bundle_mut().load_ability_value(
        "Synth_Hearse_Skill04",
        &json!({
            "TargetInfo": {"TargetType": "AllTeamMember"},
            "OnStart": [{
                "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                "Key": {"Value": "UsedSkill04"},
                "AddValue": {"IsDynamic": false, "FixedValue": {"Value": 1}},
                "ContextScope": "TargetEntity"
            }]
        }),
    );

    let mut nikadory = Entity::new(EntityId(1), "nikadory", 50.0, 5000.0, true);
    nikadory.monster_id = 401401302;
    nikadory.monster_template_id = 401401;
    nikadory.monster_phase = 2;
    nikadory.max_phase = 2;
    sim.add_entity(nikadory, ActorSkillSet::enemy(Vec::new()));
    sim.set_entity_spawn_seq("nikadory", 1);

    let mut hearse = Entity::new(EntityId(2), "hearse", 110.0, 5000.0, true);
    hearse.monster_id = 401402102;
    hearse.monster_template_id = 4014021;
    sim.add_entity(hearse, ActorSkillSet::enemy(Vec::new()));
    sim.set_entity_spawn_seq("hearse", 2);

    add_dummy_hero(&mut sim, 3, "hero", 100.0, 3);

    let h_flag = dotnet_hash("AIFlag");
    sim.world
        .entity_dynamics
        .insert_str("nikadory", h_flag, nikadory_flag);
    sim.set_enemy_ai_json("hearse", ai_json).unwrap();
    sim.world
        .entity_dynamics
        .insert_str("hearse", h_flag, hearse_initial_flag as f64);
    sim.enemy_ai_states.get_mut("hearse").unwrap().ai_flag = hearse_initial_flag;

    // Turn 1 (AV ~90.9): Hearse has no OneMore -> runs UseSkill01 (copies Nikadory's AIFlag).
    let dec = match sim.advance_strict(10).unwrap() {
        Advance::Decision(d) => d,
        other => panic!("expected hero Decision after Hearse Turn 1, got {other:?}"),
    };
    assert_eq!(dec.anchor.actor, "hero");
    let hearse_dyn = sim
        .world
        .entity_dynamics
        .get_str("hearse", h_flag)
        .unwrap_or(-1.0);
    let hearse_state_flag = sim.enemy_ai_states["hearse"].ai_flag;
    let nikadory_dyn = sim
        .world
        .entity_dynamics
        .get_str("nikadory", h_flag)
        .unwrap_or(-1.0);
    assert_eq!(
        sim.world
            .entity_dynamics
            .get_str("hearse", dotnet_hash("UsedSkill01")),
        Some(1.0)
    );
    assert_eq!(
        sim.world
            .entity_dynamics
            .get_str("hearse", dotnet_hash("UsedSkill03")),
        None
    );
    assert_eq!(
        sim.world
            .entity_dynamics
            .get_str("hearse", dotnet_hash("UsedSkill04")),
        None
    );

    // Grant OneMorePerTurn (matching MMonster_W4_Hearse_00_IF_Passive) so Turn 2 Action 1
    // receives OneMore at OnPhase1 and branches strictly on the AIFlag copied on Turn 1.
    sim.world
        .grant_modifier_simple("hearse", "hearse", "OneMorePerTurn")
        .unwrap();
    sim.submit_strict(
        &dec.anchor,
        &Command::Cast {
            actor: "hero".into(),
            kind: ActionKind::Basic,
            skill_key: "Skill01".into(),
            targets: vec!["hearse".into()],
        },
    )
    .unwrap();
    // Advance until Hearse completes Turn 2 (Action 1: Skill03/04 under OneMore, Action 2: Skill01).
    let dec2 = match sim.advance_strict(10).unwrap() {
        Advance::Decision(d) => d,
        other => panic!("expected hero Decision after Hearse Turn 2, got {other:?}"),
    };
    assert_eq!(dec2.anchor.actor, "hero");

    let mut used = Vec::new();
    for (name, key) in [
        ("Skill01", "UsedSkill01"),
        ("Skill03", "UsedSkill03"),
        ("Skill04", "UsedSkill04"),
    ] {
        if sim
            .world
            .entity_dynamics
            .get_str("hearse", dotnet_hash(key))
            .unwrap_or(0.0)
            > 0.5
        {
            used.push(name.to_string());
        }
    }
    (hearse_dyn, hearse_state_flag, nikadory_dyn, used)
}

#[test]
fn enemy_ai_static_and_dynamic_root_copy_aiflag_hearse_pattern() {
    let copy_aiflag = json!({
        "$type": "RPG.GameCore.SetDynamicValueByCopying",
        "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Monster_W4_Nikadory_00_Self"},
        "FromDynamicKey": {"Value": "AIFlag"},
        "ToDynamicKey": {"Value": "AIFlag"}
    });

    // Case A & B: Exact flat root structure from Monster_W4_Hearse_00_AI_IF.json Phase 2.
    let flat_ai = compile_hearse_phase2_ai(json!({
        "$type": "RPG.GameCore.SequenceConfig",
        "TaskList": [
            copy_aiflag,
            {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill01"}
        ]
    }));

    let (hd, hs, nd, used) = run_hearse_scenario(&flat_ai, 3.0, 1);
    assert_eq!(hd, 3.0);
    assert_eq!(hs, 3);
    assert_eq!(nd, 3.0);
    assert_eq!(used, ["Skill01", "Skill03"]);

    let (hd, hs, nd, used) = run_hearse_scenario(&flat_ai, 2.0, 3);
    assert_eq!(hd, 2.0);
    assert_eq!(hs, 2);
    assert_eq!(nd, 2.0);
    assert_eq!(used, ["Skill01", "Skill04"]);

    // Case C: Dynamic root (wrapped in PredicateTaskList).
    let dynamic_ai = compile_hearse_phase2_ai(json!({
        "$type": "RPG.GameCore.SequenceConfig",
        "TaskList": [{
            "$type": "RPG.GameCore.PredicateTaskList",
            "Predicate": {
                "$type": "RPG.GameCore.ByCompareMonsterPhase",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Monster_W4_Nikadory_00_Self"},
                "CompareType": "Equal",
                "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 2}}
            },
            "SuccessTaskList": [
                copy_aiflag,
                {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill01"}
            ]
        }]
    }));

    let (hd, hs, nd, used) = run_hearse_scenario(&dynamic_ai, 3.0, 1);
    assert_eq!(hd, 3.0);
    assert_eq!(hs, 3);
    assert_eq!(nd, 3.0);
    assert_eq!(used, ["Skill01", "Skill03"]);

    let (hd, hs, nd, used) = run_hearse_scenario(&dynamic_ai, 2.0, 3);
    assert_eq!(hd, 2.0);
    assert_eq!(hs, 2);
    assert_eq!(nd, 2.0);
    assert_eq!(used, ["Skill01", "Skill04"]);

    // Case D: Source-order interleaving with DefineDynamicValue on AIFlag.
    let define_flag_2 = json!({
        "$type": "RPG.GameCore.DefineDynamicValue",
        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
        "DynamicKey": {"Value": "AIFlag"},
        "ResetValue": {"IsDynamic": false, "FixedValue": {"Value": 2}},
        "ContextScope": "TargetEntity"
    });
    let def_then_copy_ai = compile_hearse_phase2_ai(json!({
        "$type": "RPG.GameCore.SequenceConfig",
        "TaskList": [
            define_flag_2,
            copy_aiflag,
            {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill01"}
        ]
    }));
    let (hd, hs, _, used) = run_hearse_scenario(&def_then_copy_ai, 3.0, 1);
    assert_eq!(hd, 3.0);
    assert_eq!(hs, 3);
    assert_eq!(used, ["Skill01", "Skill03"]);

    let copy_then_def_ai = compile_hearse_phase2_ai(json!({
        "$type": "RPG.GameCore.SequenceConfig",
        "TaskList": [
            copy_aiflag,
            define_flag_2,
            {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill01"}
        ]
    }));
    let (hd, hs, _, used) = run_hearse_scenario(&copy_then_def_ai, 3.0, 1);
    assert_eq!(hd, 2.0);
    assert_eq!(hs, 2);
    assert_eq!(used, ["Skill01", "Skill04"]);
}

// ---------------------------------------------------------------------------
// 10. Real-data Stage 420592 (AS Nikadory 401401302 + Hearse 401402102)
// ---------------------------------------------------------------------------
#[test]
#[ignore = "requires TBGD 4.8.0"]
fn stage_420592_real_data_hearse_compile_phase2_and_minimal_smoke() {
    let root = resolve_tbgd_root().expect("TBGD 4.8.0 root required");
    let index = AbilityIndex::load_with_cache(&root, None).expect("load AbilityIndex");
    let mut loader = GameDataLoader::with_ability_index(root, index.into());

    let stage = loader.load_stage(420592).expect("load stage 420592");
    assert!(
        stage.waves[0]
            .monsters
            .iter()
            .any(|m| m.monster_id == 401401302),
        "stage 420592 wave 0 must contain Nikadory 401401302"
    );
    let hearse = stage
        .summon_monsters
        .get(&401402102)
        .or_else(|| {
            stage
                .waves
                .iter()
                .find_map(|w| w.summon_monsters.get(&401402102))
        })
        .expect("stage 420592 must include summon 401402102 (Hearse)");

    let idx = loader.ability_index.as_ref().unwrap().clone();
    let ai_json =
        compile_monster_ai_json(&mut loader.tables, &idx, hearse).expect("compile 401402102 AI");
    let ai_val: Value = serde_json::from_str(&ai_json).unwrap();
    let phase2_dec = ai_val["decisions"]
        .as_array()
        .expect("compiled decisions array")
        .iter()
        .find(|d| {
            d["root_task"]
                .to_string()
                .contains("RPG.GameCore.SetDynamicValueByCopying")
        })
        .expect("compiled Hearse AI must preserve Phase 2 SetDynamicValueByCopying root_task");
    assert_eq!(phase2_dec["decision_name"], "UseSkill01");
    assert_eq!(
        ai_val["skills_by_key"]["Skill01"]["entry_ability"],
        "Monster_W4_Hearse_00_IF_Skill01_Phase01"
    );
    assert_eq!(
        ai_val["skills_by_key"]["Skill03"]["entry_ability"],
        "Monster_W4_Hearse_00_IF_Skill03_Phase01"
    );
    assert_eq!(
        ai_val["skills_by_key"]["Skill04"]["entry_ability"],
        "Monster_W4_Hearse_00_IF_Skill04_Phase01"
    );

    // Controlled Phase 2 TurnSimulator with real compiled 401402102 AI + real
    // Monster_W4_Nikadory_00_Self GlobalTargetAlias from AbilityIndex.
    let real_nikadory_alias = idx
        .get_global_target_alias("Monster_W4_Nikadory_00_Self")
        .expect("AbilityIndex must contain Monster_W4_Nikadory_00_Self");

    for (nikadory_flag, hearse_start, expected_second_skill) in [
        (3.0, 1i32, "Monster_W4_Hearse_00_IF_Skill03_Phase01"),
        (2.0, 3i32, "Monster_W4_Hearse_00_IF_Skill04_Phase01"),
    ] {
        let mut sim = TurnSimulator::new();
        sim.world.set_free_run_rng_seed(Some(20260420));
        sim.world
            .bundle_mut()
            .load_global_target_alias_value("Monster_W4_Nikadory_00_Self", real_nikadory_alias);
        // Load real OneMore & OneMorePerTurn definitions from AbilityIndex (GlobalModifier_Common_Specific).
        for mname in ["OneMore", "OneMorePerTurn"] {
            let mdef = idx
                .get_global_modifier(mname)
                .unwrap_or_else(|| panic!("AbilityIndex must contain {mname}"));
            sim.world
                .bundle_mut()
                .load_global_modifier_value(mname, mdef);
        }
        // Register instrumentation entry stubs for Hearse's real IF entry abilities so we
        // observe exact skill dispatch driven by the real compiled Phase 2 AI.
        for (ab_name, target_ty, tag_key) in [
            (
                "Monster_W4_Hearse_00_IF_Skill01_Phase01",
                "Caster",
                "CastSk01",
            ),
            (
                "Monster_W4_Hearse_00_IF_Skill03_Phase01",
                "AllEnemy",
                "CastSk03",
            ),
            (
                "Monster_W4_Hearse_00_IF_Skill04_Phase01",
                "Caster",
                "CastSk04",
            ),
        ] {
            sim.world.bundle_mut().load_ability_value(
                ab_name,
                &json!({
                    "TargetInfo": {"TargetType": target_ty},
                    "OnStart": [{
                        "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                        "Key": {"Value": tag_key},
                        "AddValue": {"IsDynamic": false, "FixedValue": {"Value": 1}},
                        "ContextScope": "TargetEntity"
                    }]
                }),
            );
        }

        let mut nikadory = Entity::new(EntityId(1), "Monster_401401302", 50.0, 5000.0, true);
        nikadory.monster_id = 401401302;
        nikadory.monster_template_id = 401401;
        nikadory.monster_phase = 2;
        nikadory.max_phase = 2;
        sim.add_entity(nikadory, ActorSkillSet::enemy(Vec::new()));
        sim.set_entity_spawn_seq("Monster_401401302", 1);

        let mut hearse_ent = Entity::new(EntityId(2), "Monster_401402102", 110.0, 5000.0, true);
        hearse_ent.monster_id = 401402102;
        hearse_ent.monster_template_id = 4014021;
        sim.add_entity(hearse_ent, ActorSkillSet::enemy(Vec::new()));
        sim.set_entity_spawn_seq("Monster_401402102", 2);

        add_dummy_hero(&mut sim, 3, "hero", 100.0, 3);

        let h_flag = dotnet_hash("AIFlag");
        sim.world
            .entity_dynamics
            .insert_str("Monster_401401302", h_flag, nikadory_flag);
        sim.set_enemy_ai_json("Monster_401402102", &ai_json)
            .unwrap();
        sim.world
            .entity_dynamics
            .insert_str("Monster_401402102", h_flag, hearse_start as f64);
        sim.enemy_ai_states
            .get_mut("Monster_401402102")
            .unwrap()
            .ai_flag = hearse_start;

        // Turn 1: Hearse has no OneMore -> UseSkill01 copies Nikadory's AIFlag and casts Skill01.
        let dec1 = match sim.advance_strict(10).unwrap() {
            Advance::Decision(d) => d,
            other => panic!("expected hero Decision after Hearse Turn 1, got {other:?}"),
        };
        assert_eq!(dec1.anchor.actor, "hero");
        assert_eq!(
            sim.world
                .entity_dynamics
                .get_str("Monster_401402102", h_flag),
            Some(nikadory_flag)
        );
        assert_eq!(
            sim.enemy_ai_states["Monster_401402102"].ai_flag,
            nikadory_flag as i32
        );
        assert_eq!(
            sim.world
                .entity_dynamics
                .get_str("Monster_401402102", dotnet_hash("CastSk01")),
            Some(1.0)
        );

        // Turn 2: With real OneMorePerTurn active, OnPhase1 grants OneMore -> Action 1 branches
        // strictly on the copied AIFlag (Skill03 for 3, Skill04 for 2), then Action 2 runs Skill01.
        sim.world
            .grant_modifier_simple("Monster_401402102", "Monster_401402102", "OneMorePerTurn")
            .unwrap();
        sim.submit_strict(
            &dec1.anchor,
            &Command::Cast {
                actor: "hero".into(),
                kind: ActionKind::Basic,
                skill_key: "Skill01".into(),
                targets: vec!["Monster_401402102".into()],
            },
        )
        .unwrap();
        let dec2 = match sim.advance_strict(10).unwrap() {
            Advance::Decision(d) => d,
            other => panic!("expected hero Decision after Hearse Turn 2, got {other:?}"),
        };
        assert_eq!(dec2.anchor.actor, "hero");
        assert_eq!(
            sim.world
                .entity_dynamics
                .get_str("Monster_401402102", dotnet_hash("CastSk01")),
            Some(2.0)
        );
        let expect_sk03 = if expected_second_skill == "Monster_W4_Hearse_00_IF_Skill03_Phase01" {
            Some(1.0)
        } else {
            None
        };
        let expect_sk04 = if expected_second_skill == "Monster_W4_Hearse_00_IF_Skill04_Phase01" {
            Some(1.0)
        } else {
            None
        };
        assert_eq!(
            sim.world
                .entity_dynamics
                .get_str("Monster_401402102", dotnet_hash("CastSk03")),
            expect_sk03
        );
        assert_eq!(
            sim.world
                .entity_dynamics
                .get_str("Monster_401402102", dotnet_hash("CastSk04")),
            expect_sk04
        );
    }

    // Minimal non-blind Session smoke on Stage 420592 (AS Group 3024, Buff 3111083).
    let input = BattleInput {
        avatars: minimal_non_blind_starter_team(),
        stage_id: 420592,
        endgame: Endgame::ApocalypticShadow(ChallengeOptions {
            group_id: 3024,
            tierce: false,
            selected_buff_id: Some(3111083),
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
    let seed = 20260420;
    let mut session = Session::new(&input, &mut loader, seed).expect("init stage 420592");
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
                panic!("unexpected Unknown on stage 420592: {}", gap.detail)
            }
            other => panic!("unexpected boundary on stage 420592: {other:?}"),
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
