#[allow(dead_code)]
#[path = "fixtures/axis_sources.rs"]
mod axis_sources;

use hsr_data::GameDataLoader;
use hsr_kernel::{
    axis::{
        session::{replay_axis, Outcome},
        Avatar, BattleInput,
    },
    vm::predicates::PredicateWorld,
};
use serde_json::json;
use std::{collections::BTreeMap, path::PathBuf};

const MAX: &str = include_str!("../examples/axis480-peak-12-extreme-max.json");

#[test]
fn skill_tree_is_an_explicit_map_not_a_last_write_wins_list() {
    let mut avatar = json!(serde_json::from_str::<BattleInput>(MAX).unwrap().avatars[0]);
    avatar["skillTree"] = json!({"1506001":1});
    let raw = avatar.to_string();
    assert_eq!(json!(serde_json::from_str::<Avatar>(&raw).unwrap()), avatar);
    let duplicate = raw.replace("\"1506001\":1", "\"1506001\":1,\"1506001\":2");
    assert!(serde_json::from_str::<Avatar>(&duplicate)
        .unwrap_err()
        .to_string()
        .contains("duplicate skillTree"));
}

fn loader() -> GameDataLoader {
    let root = std::env::var_os("HSR_AXIS_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480"));
    GameDataLoader::new(root)
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
fn eagle_on_imaginary_wearer_keeps_wind_bonus_and_advances_only_after_ultimate() {
    use hsr_kernel::vm::target_alias::ExecutionContext;

    let mut loader = loader();
    let mut input: BattleInput = serde_json::from_str(MAX).unwrap();
    input.avatars.truncate(1);
    input.pre_battle = None;
    input.manual_assist_ultra = true;
    let owner = "UID_1506";
    let mut baseline = None;
    for pieces in [0, 2, 4] {
        for relic in &mut input.avatars[0].relics[..pieces] {
            relic.id = 61100 + relic.id % 10;
        }
        let (mut sim, setup) = input.build_with_summary(&mut loader, 71).unwrap();
        let sets = &setup.members[0].relic_sets;
        assert_eq!(sets.contains(&(110, 2)), pieces >= 2);
        assert_eq!(sets.contains(&(110, 4)), pieces == 4);
        let world = &mut sim.world;
        let hero = world.get_entity(owner).unwrap();
        assert_eq!(hero.element, "Imaginary");
        let boosts = (
            hero.base_dmg_boost,
            hero.base_elem_dmg_boost_for("Imaginary"),
        );
        assert_eq!(boosts, *baseline.get_or_insert(boosts));
        let wind = if pieces >= 2 { 0.10 } else { 0.0 };
        assert!((hero.base_elem_dmg_boost_for("Wind") - wind).abs() < 1e-8);
        let effects = world
            .modifier_engine
            .get_owner_modifier_uids(owner, Some("MRelic_110_Main"));
        assert_eq!(effects.len(), usize::from(pieces == 4));
        world.get_entity_mut(owner).unwrap().distance_remaining = 10000.0;
        for skill in ["BPSkill", "Ultra"] {
            let mut ctx = ExecutionContext::new(owner, "");
            ctx.current_skill_type = skill.into();
            world
                .dispatch_event_to_modifiers(&effects, "OnAfterSkillUse", &mut ctx)
                .unwrap();
            let expected = if pieces == 4 && skill == "Ultra" {
                7500.0
            } else {
                10000.0
            };
            assert_eq!(
                world.get_entity(owner).unwrap().distance_remaining,
                expected
            );
        }
    }
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
fn retraining_reuses_anchors_only_until_the_actual_next_actor_changes() {
    let mut loader = loader();
    let steps = &axis_sources::peak_verdict()[..8];
    let mut input: BattleInput = serde_json::from_str(MAX).unwrap();
    input.avatars[0].level = 70;
    input.avatars[0].promotion = Some(5);
    let (review, session) = replay_axis(&input, &mut loader, steps, 71);
    assert_eq!(review.consumed, steps.len());
    assert_eq!(session.unwrap().prefix(), steps);
    assert!(
        matches!(review.outcome, Outcome::Exhausted { next } if next.actor == "UID_1506" && next.spawn == 1 && next.occurrence == 8)
    );

    let mut input: BattleInput = serde_json::from_str(MAX).unwrap();
    for member in &mut input.avatars {
        member.level = 1;
        member.light_cone_level = 1;
    }
    let (review, _) = replay_axis(&input, &mut loader, steps, 71);
    assert_eq!(review.consumed, 1);
    assert!(
        matches!(review.outcome, Outcome::WrongAnchor { expected, actual }
        if expected == steps[1].anchor && actual.actor == "UID_1503" && actual.spawn == 4)
    );

    for member in &mut input.avatars {
        member.initial_energy_ratio = 0.125;
    }
    let (sim, summary) = input.build_with_summary(&mut loader, 71).unwrap();
    for (m, (initial, entry)) in
        summary
            .members
            .iter()
            .zip([(0., 4.), (20., 20.), (0., 5.), (22.5, 22.5)])
    {
        let e = sim.world.get_entity(&format!("UID_{}", m.id)).unwrap();
        assert_eq!((e.level, m.promotion, m.light_cone_promotion), (1, 0, 0));
        assert_eq!(
            (m.initial_energy, m.energy, e.energy),
            (initial, entry, entry)
        );
    }
    assert_eq!(
        sim.world.entity_dynamics.get_str("UID_1506", -516038353),
        Some(0.2)
    ); // 150604 Lv.1[2]
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
fn promotions_traces_and_equipment_bind_to_their_owners_before_entry() {
    let mut loader = loader();
    let mut input: BattleInput = serde_json::from_str(MAX).unwrap();
    let wolf = &mut input.avatars[0];
    wolf.level = 70;
    wolf.promotion = Some(5);
    wolf.light_cone_level = 20;
    wolf.light_cone_promotion = Some(1);
    wolf.rank = 5;
    let sparxie = &mut input.avatars[1];
    sparxie.level = 20;
    sparxie.promotion = Some(0);
    sparxie.light_cone_id = 23055;
    sparxie.light_cone_rank = 5;
    input.avatars[2].level = 74;
    input.avatars[3].level = 75;

    let (sim, setup) = input.build_with_summary(&mut loader, 71).unwrap();
    let m = &setup.members[0];
    assert_eq!((m.promotion, m.light_cone_promotion), (5, 1));
    assert_eq!(
        [1506001, 1506002, 1506101, 1506102, 1506103, 1506207, 1506208, 1506420]
            .map(|p| m.skill_tree[&p]),
        [5, 8, 1, 1, 0, 1, 0, 8]
    );
    assert_eq!(
        [150601, 150608, 150602, 150603, 150604, 150620, 150621, 150629]
            .map(|s| m.skill_levels[&s]),
        [6, 6, 10, 10, 10, 10, 10, 2]
    );
    assert_eq!(setup.members[1].skill_tree[&1501002], 1);
    assert_eq!(setup.members[2].skill_tree[&1511209], 0);
    assert_eq!(setup.members[3].skill_tree[&1503209], 1);
    assert_eq!(setup.members[3].skill_tree[&1503210], 0);
    let e = sim.world.get_entity("UID_1506").unwrap();
    assert_eq!(e.level, 70);
    assert!((e.base_white_hp - (427.68 + 7.128 * 69. + 116.16 + 7.92 * 19.)).abs() < 1e-8);
    let active = |name| {
        sim.world
            .modifier_engine
            .has_modifier("UID_1506", name, Some("UID_1506"))
    };
    assert!(active("MAvatar_SilverWolf999_00_Tree01"));
    assert!(!active("MAvatar_SilverWolf999_00_Tree03"));
    assert!(sim.world.is_skill_point_activated("UID_1506", "PointB2"));
    // Skill02, Skill41, SkillAha and PointB2: actual ConfigCharacter dynamic hashes.
    let dynamic = |hash| sim.world.entity_dynamics.get_str("UID_1506", hash).unwrap();
    assert_eq!(
        [-1847083384, -1092996203, 459946987, 318682872].map(dynamic),
        [1.6, 0.9, 999., 20.]
    );
    for (owner, ratio) in [("UID_1501", 0.44), ("UID_1503", 0.22)] {
        let gear = sim
            .world
            .modifier_engine
            .by_uid
            .values()
            .find(|m| m.name == "MEquip_23055_Main" && m.caster_id == owner)
            .unwrap();
        assert_eq!(gear.dynamic_values[&-1480010893], ratio);
    }

    input.training = None;
    let wolf = &mut input.avatars[0];
    wolf.promotion = Some(6);
    wolf.light_cone_promotion = Some(0);
    wolf.rank = 3;
    wolf.skill_tree = Some(BTreeMap::from([
        (1506002, 3),
        (1506420, 4),
        (1506201, 1),
        (1506202, 1),
    ]));
    input.avatars[1].apply_trace_stat_bonuses = false;
    let shared = input.avatars[2].relics[4].id;
    assert_eq!(shared, input.avatars[1].relics[4].id);
    input.avatars[1].relics[4].subs[1].steps += 1;
    let (other, second) = input.build_with_summary(&mut loader, 71).unwrap();
    let m = &second.members[0];
    assert_eq!((m.promotion, m.light_cone_promotion), (6, 0));
    assert_eq!(
        [150601, 150602, 150603, 150620, 150621, 150629].map(|s| m.skill_levels[&s]),
        [2, 5, 1, 5, 5, 2]
    );
    assert_eq!(second.members[1].skill_tree[&1501201], 0);
    assert_eq!(second.members[0].skill_tree[&1506101], 0);
    let other_e = other.world.get_entity("UID_1506").unwrap();
    assert!((other_e.base_white_hp - (484.704 + 7.128 * 69. + 52.8 + 7.92 * 19.)).abs() < 1e-8);
    assert!((other_e.base_speed - e.base_speed + 3.).abs() < 1e-8);
    assert!(!other.world.modifier_engine.has_modifier(
        "UID_1506",
        "MAvatar_SilverWolf999_00_Tree01",
        None
    ));
    assert!(!other.world.is_skill_point_activated("UID_1506", "PointB2"));
    let dynamic = |hash| {
        other
            .world
            .entity_dynamics
            .get_str("UID_1506", hash)
            .unwrap()
    };
    assert_eq!(
        [-1847083384, -1092996203, 459946987, 318682872].map(dynamic),
        [1.12, 0.63, 999., 0.]
    );
    for (owner, delta) in [("UID_1501", 0.0032400002), ("UID_1511", 0.)] {
        let before = sim.world.get_entity(owner).unwrap().base_crit_rate;
        let after = other.world.get_entity(owner).unwrap().base_crit_rate;
        assert!((after - before - delta).abs() < 1e-8);
    }

    for (patch, reason) in [
        (json!({"promotion":null}), "AvatarPromotionConfig"),
        (json!({"promotion":4}), "AvatarPromotionConfig"),
        (json!({"level":81}), "AvatarPromotionConfig"),
        (json!({"rank":7}), "rank"),
        (json!({"lightConeRank":0}), "rank"),
        (
            json!({"lightConePromotion":null}),
            "EquipmentPromotionConfig",
        ),
        (json!({"lightConePromotion":2}), "EquipmentPromotionConfig"),
        (json!({"lightConeLevel":0}), "EquipmentPromotionConfig"),
        (json!({"skillTree":{"1501001":1}}), "unknown skillTree"),
        (json!({"skillTree":{"1506001":0}}), "1506001"),
        (json!({"skillTree":{"1506002":11}}), "1506002"),
        (json!({"promotion":5,"skillTree":{"1506002":9}}), "1506002"),
        (
            json!({"skillTree":{"1506103":1,"1506208":1,"1506209":1}}),
            "1506209",
        ),
        (json!({"skillTree":{"1506206":1}}), "PrePoint"),
        (
            json!({"applyTraceStatBonuses":false}),
            "applyTraceStatBonuses",
        ),
    ] {
        let mut bad = input.clone();
        let mut first = json!(bad.avatars[0]);
        first
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        bad.avatars[0] = serde_json::from_value(first).unwrap();
        assert!(
            matches!(bad.build(&mut loader, 71), Err(e) if e.contains(reason)),
            "{patch}"
        );
    }
    input.training = Some(hsr_kernel::axis::Training::MaxAvailable);
    assert!(matches!(input.build(&mut loader, 71), Err(e) if e.contains("maxAvailable")));
    input.avatars[0].skill_tree = None;
    assert!(matches!(input.build(&mut loader, 71), Err(e) if e.contains("maxAvailable")));

    // A selected passive needs an actual definition, not just a trigger in the skill tree.
    input.avatars[1].apply_trace_stat_bonuses = true;
    let ability = "Avatar_SilverWolf999_00_SkillTree01";
    drop((sim, other)); // Both worlds share the loader's immutable definition snapshot.
    let index = std::sync::Arc::get_mut(loader.ability_index.as_mut().unwrap()).unwrap();
    assert!(index.abilities.remove(ability).is_some());
    assert!(matches!(input.build(&mut loader, 71), Err(e) if e.contains(ability)));
}
