#[allow(dead_code)]
#[path = "fixtures/axis_sources.rs"]
mod axis_sources;

use hsr_data::{AbilityIndex, GameDataLoader};
use hsr_kernel::{
    axis::{
        session::{replay_axis, Outcome},
        BattleInput,
    },
    entity::{Entity, EntityId},
    vm::{target_alias::ExecutionContext, world::BattleWorld},
};
use serde_json::json;

#[track_caller]
fn near(actual: f64, expected: f64) {
    assert!((actual - expected).abs() < 1e-8, "{actual} != {expected}");
}

#[test]
fn split_and_break_use_the_hit_targets_defense_before_shred() {
    let mut world = BattleWorld::new();
    world.set_free_run_rng_seed(Some(71));
    world.record_break_damage = true;
    world.add_entity(Entity::new(EntityId(1), "hero", 100.0, 1000.0, false));
    for (id, name, defense) in [(2, "body", 1200.0), (3, "part", 800.0)] {
        let mut enemy = Entity::new(EntityId(id), name, 100.0, 100_000.0, true);
        enemy.monster_id = id as i32;
        enemy.level = 120;
        enemy.base_def = defense;
        enemy.max_toughness = 60.0;
        enemy.current_toughness = 60.0;
        world.add_entity(enemy);
    }
    world.hp_shared_groups.insert("part".into(), "body".into());
    let ability = r#"{
        "Modifiers":{"share":{
            "Properties":{"DefenceAddedRatio":{"FixedValue":{"Value":-0.25}}},
            "_CallbackList":[{"Event":"OnBeforeBeingHitAll","CallbackConfig":[{
                "$type":"RPG.GameCore.HitDamageSplit", "SplitTarget":{"Alias":"AllDarkTeam"},
                "SelfSplitRatio":0.5, "TargetSplitRatio":0.5
            }]}]
        }}
    }"#;
    world
        .bundle_mut()
        .load_ability_json("split", ability)
        .unwrap();
    world
        .grant_modifier_simple("body", "body", "share")
        .unwrap();
    let mut ctx = ExecutionContext::new("hero", "split");
    ctx.ability_target_ids = vec!["body".into()];
    let attack = json!({
        "$type":"RPG.GameCore.DamageByAttackProperty", "TargetType":{"Alias":"AbilityTargetEntity"},
        "AttackProperty":{"DamagePercentage":1.0, "DamageType":"Fire"}
    });
    world.execute_task(&attack, &mut ctx).unwrap();
    assert_eq!(world.damage_log.len(), 2);
    let primary = &world.damage_log[0].breakdown;
    near(primary.def_shred, 0.25);
    near(primary.def_mult, 1000.0 / (1000.0 + 1200.0 * 0.75));
    let secondary = &world.damage_log[1].breakdown;
    near(secondary.def_mult, 1000.0 / (1000.0 + 800.0));
    near(
        100_000.0 - world.get_entity("body").unwrap().current_hp,
        primary.final_damage + secondary.final_damage,
    );
    let trigger = json!({
        "$type":"RPG.GameCore.TriggerBreak", "TargetType":{"Alias":"AbilityTargetEntity"}
    });
    world.execute_task(&trigger, &mut ctx).unwrap();
    let hit = world.damage_log.last().unwrap();
    assert_eq!(hit.ability_name, "WeaknessBreak");
    near(hit.breakdown.def_mult, 1000.0 / (1000.0 + 1200.0 * 0.75));
    ctx.ability_target_ids = vec!["part".into()];
    let hp = world.get_entity("part").unwrap().current_hp;
    let countdown = json!({
        "$type":"RPG.GameCore.TriggerStanceCountDown", "TargetType":{"Alias":"AbilityTargetEntity"}
    });
    world.execute_task(&countdown, &mut ctx).unwrap();
    // AvatarBreakDamage[120], Quantum, 60 stance, target-level source.
    near(
        hp - world.get_entity("part").unwrap().current_hp,
        9261.387 * 0.5 * 1400.0 / (1400.0 + 800.0) * 0.9,
    );
}

#[test]
fn removing_extra_sp_capacity_clamps_only_the_overflow_and_notifies_watchers() {
    use hsr_kernel::vm::target_alias::TargetWorld;

    let mut world = BattleWorld::new();
    let mut hero = Entity::new(EntityId(1), "hero", 100.0, 1000.0, false);
    hero.uses_special_sp = true;
    hero.energy = 60.0;
    world.add_entity(hero);
    let ability = r#"{"Modifiers": {
        "base": {
            "Properties": {"MaxExtraSpecialSP":{"FixedValue":{"Value":240}}},
            "OnAbilityPropertyChange": [{"Property":"CurExtraSpecialSP","Ranges":[{"OnChange":[{
                "$type":"RPG.GameCore.SetDynamicValueByChangeValue", "DynamicKey":"delta"
            }]}]}]
        },
        "ascended": {"Properties":{"MaxExtraSpecialSP":{"FixedValue":{"Value":699}}}}
    }}"#;
    world
        .bundle_mut()
        .load_ability_json("cap", ability)
        .unwrap();
    let base = world
        .grant_modifier_simple("hero", "hero", "base")
        .unwrap()
        .unwrap();
    for (before, after) in [(140.0, 140.0), (285.0, 240.0)] {
        let uid = world
            .grant_modifier_simple("hero", "hero", "ascended")
            .unwrap()
            .unwrap();
        let set = json!({
            "$type":"RPG.GameCore.ModifyProperty", "Property":"CurExtraSpecialSP",
            "ModifyFunction":"Set", "ModifyValue": before
        });
        world
            .execute_task(&set, &mut ExecutionContext::new("hero", "cap"))
            .unwrap();
        near(world.read_property("hero", "CurExtraSpecialSP"), before);
        world.destroy_modifier_with_lifecycle(uid).unwrap();
        near(world.read_property("hero", "CurExtraSpecialSP"), after);
        near(world.read_property("hero", "CurrentSpecialSP"), 60.0);
    }
    near(
        world.entity_dynamic_value("hero", hsr_data::dotnet_hash("delta")),
        -45.0,
    );
    // As with ModifyProperty, no positive configured maximum means no upper bound.
    world.destroy_modifier_with_lifecycle(base).unwrap();
    near(world.read_property("hero", "CurExtraSpecialSP"), 240.0);
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large Rust test stack"]
fn peak_30512022_defense_and_silver_wolf_multipliers() {
    let root = std::env::var_os("HSR_AXIS_DATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480")
        });
    let index = AbilityIndex::load_with_cache(&root, None).unwrap();
    let mut loader = GameDataLoader::with_ability_index(root, index.into());
    let input: BattleInput =
        serde_json::from_str(include_str!("../examples/axis480-peak-12-extreme-max.json")).unwrap();
    let axis = &axis_sources::peak_verdict()[..8];
    let (summary, session) = replay_axis(&input, &mut loader, axis, 71);
    assert!(
        matches!(summary.outcome, Outcome::Exhausted { .. }),
        "{summary:?}"
    );
    let session = session.unwrap();
    let snapshot = session.snapshot();
    let trace = session.trace();
    // dde48a7: all three MonsterTemplateConfig rows × HardLevelGroup[3,120].
    let defense = 210.0 * 5.714286;
    for unit in &snapshot.units {
        if unit.entity.is_enemy {
            assert_eq!(unit.entity.level, 120);
            near(unit.entity.base_def, defense);
        }
    }
    assert!(trace
        .damage
        .iter()
        .any(|h| h.actor == "UID_1511" && h.skill_type == "FollowUp"));
    for hit in &trace.damage {
        let expected = if hit.attack_type == "TrueDamage" {
            1.0
        } else {
            1000.0 / (1000.0 + defense * (1.0 - hit.def_shred).max(0.0))
        };
        near(hit.def_mult, expected);
    }
    let basic = trace
        .damage
        .iter()
        .find(|h| h.ability == "Avatar_Sparxie_00_Skill01_Phase02")
        .unwrap();
    near(basic.res_mult, 1.0 - 0.20 + 0.15 + 0.60); // 3033096: ByAttackType.Normal
    let salvo = trace.turns.last().unwrap();
    let hit = &trace.damage[salvo.dmg_log_start];
    assert_eq!(hit.ability, "Avatar_SilverWolf999_00_Skill11_Phase02");
    assert_eq!(hit.attack_type, "ElationDamage");
    near(hit.res_mult, 1.0 + 0.15);
    near(hit.base, 7535.107 * (2.4 / 100.0) * (1.0 + 2.0 * 0.15)); // 150608 lv6
    near(hit.def_shred, 0.20 + 0.20 + 0.16); // 23057, set 129, 23065
    near(hit.vuln_mult, 1.0 + 0.22 + 0.20); // 23055, rank 150601
    near(hit.elation_point_num, 40.0 + 60.0); // Echo, including Pearl's temporary E2 grant
    near(hit.punchline_mult, 1.0 + 5.0 * 100.0 / 340.0);
    let wolf = snapshot
        .units
        .iter()
        .find(|u| u.entity.avatar_id == 1506)
        .unwrap()
        .entity;
    // 1506101 at 180.332 speed, Pearl E1, sets 130 & 133, Nihilux skill.
    let elation = wolf.base_elation + (0.50 + 20.0 * 0.02) + 0.60 + 0.10 + 0.16 + 0.20;
    near(
        hit.dmg_boost,
        (1.0 + elation) * (1.0 + 0.15 + 0.15) * hit.punchline_mult,
    );
    // One of the initial 161 hidden points crosses 100% CR; 150604 converts the rest.
    near(
        hit.crit,
        1.0 + wolf.base_crit_dmg + 0.32 + 0.80 + 0.12 + 0.40 + 160.0 * 0.007999999,
    );
    // Removal of 120 temporary punchlines does not reverse hidden score; E2 spends 120.
    near(snapshot.elation_points, 49.0);
    near(wolf.energy + wolf.extra_special_sp, 164.0);
    assert!(snapshot.modifiers.iter().any(|m| m.owner == wolf.name
        && m.name == "MAvatar_SilverWolf999_00_Rank02_SumScore"
        && m.layer == 44));
    println!(
        "first={hit:?} salvo_damage={} cursor={}",
        salvo.damage_dealt, snapshot.random_cursor
    );
}
