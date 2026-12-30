use super::{
    tests::{data_480, seeded},
    *,
};
use crate::entity::{Entity, EntityId};
use serde_json::json;

fn encounter() -> BattleWorld {
    let mut world = seeded();
    world.strict_unknown_tasks = true;
    for (i, name) in ["actor", "a", "b", "c"].into_iter().enumerate() {
        world.add_entity(Entity::new(
            EntityId(i as u32 + 1),
            name,
            100.,
            1000.,
            i != 0,
        ));
    }
    world
}

fn values(point: &RandomPoint) -> Vec<&str> {
    point.candidates.iter().map(|c| c.value.as_str()).collect()
}

#[test]
fn signed_random_config_uses_newly_covered_intervals_not_clipped_weights() {
    let ctx = ExecutionContext::new("actor", "config");
    let task = json!({"OddsList":[4,-2,3],"TaskList":[[],[],[]]});
    for (roll, selected) in [(0., 0), (0.79, 0), (0.8, 2), (0.99, 2)] {
        let mut world = seeded();
        world.set_random_script(vec![roll]).unwrap();
        assert_eq!(
            world.pick_random_config(&task, &ctx, false),
            Ok(Some(selected))
        );
        let event = &world.random_events()[0];
        assert_eq!(
            event
                .candidates
                .iter()
                .map(|c| c.probability)
                .collect::<Vec<_>>(),
            [0.8, 0., 0.2]
        );
        assert!(serde_json::to_value(event)
            .unwrap()
            .get("continuous")
            .is_none());
        world.finish_random_controls().unwrap();
    }
    let mut world = seeded();
    world.pause_random_configs(true).unwrap();
    let peak = json!({"OddsList":[-0.035,1.035], "RandomUnique":true, "TaskList":[[],[]]});
    assert_eq!(world.pick_random_config(&peak, &ctx, true), Ok(None));
    let point = world.pending_random().unwrap();
    assert_eq!(values(&point), ["0", "1"]);
    assert_eq!(
        (
            point.candidates[0].probability,
            point.candidates[1].probability
        ),
        (0., 1.)
    );
    assert!(world.resolve_random(&point.id, Some("0")).is_err());
    assert_eq!(world.pending_random().as_ref(), Some(&point));
    assert_eq!(world.random_cursor(), 0);
    assert_eq!(world.resolve_random(&point.id, None), Ok(1));
    assert_eq!(world.random_cursor(), 1);
    for (key, value) in [("RandomMaskKey", json!("mask")), ("RandomCount", json!(2))] {
        let mut bad = peak.clone();
        bad[key] = value;
        assert!(seeded().pick_random_config(&bad, &ctx, false).is_err());
    }
    assert!(seeded()
        .draw_weighted(
            &ctx,
            RandomKind::EnemyTarget,
            vec![("a".into(), -1.), ("b".into(), 2.)],
            false
        )
        .is_err());
}

#[test]
fn retarget_without_max_number_finishes_shuffle_before_visiting_each_target_once() {
    let mut world = encounter();
    let ctx = ExecutionContext::new("actor", "visit");
    let visit = json!({"$type":"RPG.GameCore.Retarget", "ByRandom":true, "TargetType":{"Alias":"AllEnemy"},
        "TaskList":[{"$type":"RPG.GameCore.ModifyActionDelay", "TargetType":{"Alias":"ParamEntity"}, "AddNormalizedValue":-1}]});
    world
        .bundle_mut()
        .load_ability_value("visit", &json!({"OnStart":[visit]}));
    let mut direct = world.clone();
    direct
        .execute_ability("visit", ctx.clone(), "OnStart")
        .unwrap();
    world.pause_retargets(true).unwrap();
    let mut rest = world
        .execute_resumable_ability("visit", ctx, "OnStart")
        .unwrap();
    let first = world.pending_random().unwrap();
    assert_eq!(values(&first), ["a", "b", "c"]);
    assert!(first.candidates.iter().all(|c| c.probability == 1. / 3.));
    let mut forced = world.clone();
    let mut tail = rest.clone();
    forced
        .resume_ability(&mut tail, &first.id, Some("a"))
        .unwrap();
    let second = forced.pending_random().unwrap();
    assert_eq!(values(&second), ["c", "b"]);
    assert_eq!((second.cursor, second.id.occurrence), (1, 1));
    assert!(forced.ready_queue.is_empty());
    assert!(forced.resume_ability(&mut tail, &first.id, None).is_err());
    assert!(forced
        .resume_ability(&mut tail, &second.id, Some("a"))
        .is_err());
    assert_eq!(forced.pending_random().as_ref(), Some(&second));
    forced
        .resume_ability(&mut tail, &second.id, Some("c"))
        .unwrap();
    assert!(tail.is_none());
    assert_eq!(forced.ready_queue, ["b", "c", "a"]);
    assert_eq!(forced.random_cursor(), 2);
    assert_eq!(world.pending_random().as_ref(), Some(&first));
    for event in direct.random_events() {
        world.resume_ability(&mut rest, &event.id, None).unwrap();
    }
    assert!(rest.is_none());
    assert_eq!(world.ready_queue, direct.ready_queue);
    assert_eq!(world.random_events(), direct.random_events());
    assert_eq!(world.task_count, direct.task_count);
}

#[test]
fn set_dynamic_value_by_random_checks_ties_even_singletons_and_invalid_bounds() {
    let mut ctx = ExecutionContext::new("actor", "range");
    let mut world = encounter();
    let mut range = json!({"$type":"RPG.GameCore.SetDynamicValueByRandom", "DynamicKey":{"Hash":11},
        "IsInt":true, "Min":-1.5, "Max":2.5});
    world.set_random_script(vec![0., 0.999, 0.75]).unwrap();
    for expected in [-2., 1.] {
        world.execute_task(&range, &mut ctx).unwrap();
        assert_eq!(world.entity_dynamics.get_str("actor", 11), Some(expected));
    }
    assert_eq!(world.random_events()[0].candidates.len(), 4);
    range["Min"] = json!(1.9);
    range["Max"] = json!(2.1);
    world.execute_task(&range, &mut ctx).unwrap();
    assert_eq!(world.random_events()[2].candidates.len(), 1);
    assert_eq!(world.entity_dynamics.get_str("actor", 11), Some(2.));
    world.finish_random_controls().unwrap();
    range["Max"] = json!(1.9);
    world.execute_task(&range, &mut ctx).unwrap();
    assert_eq!(world.entity_dynamics.get_str("actor", 11), Some(0.));
    assert_eq!(world.random_cursor(), 3);
    for (key, value) in [
        ("Max", json!(1e8)),
        ("Min", Value::Null),
        ("Max", json!(true)),
        ("DynamicKey", json!("")),
        ("Min", json!({"IsDynamic":true, "DynamicKey":{"Hash":-12}})),
        ("ContextScope", json!("ContextModifier")),
        ("IsInt", json!(1)),
    ] {
        let mut bad = range.clone();
        bad[key] = value;
        let mut branch = world.clone();
        assert!(branch.execute_task(&bad, &mut ctx.clone()).is_err());
        assert_eq!(branch.random_cursor(), 3);
    }
}

#[test]
fn continuous_range_observes_one_sample_but_never_exposes_discrete_probability() {
    let mut world = encounter();
    let range = json!({"$type":"RPG.GameCore.SetDynamicValueByRandom", "DynamicKey":{"Hash":11},
        "Min":{}, "Max":{"FixedValue":{"Value":4}}});
    let run =
        |w: &mut BattleWorld| w.execute_task(&range, &mut ExecutionContext::new("actor", "range"));
    let mut natural = world.clone();
    run(&mut natural).unwrap();
    let event = &natural.random_events()[0];
    let sample = event.continuous.as_ref().unwrap();
    assert!(sample.valid());
    assert_eq!(event.selected_candidate(), None);
    assert_eq!(event.source, RandomSource::Natural);
    assert_eq!(event.candidates[0].probability, 0.);
    assert_eq!(
        natural.entity_dynamics.get_str("actor", 11),
        Some(sample.value)
    );
    let mut forced = world.clone();
    forced.force_random(event.id.clone(), "2".into()).unwrap();
    assert!(run(&mut forced).unwrap_err().contains("cannot force"));
    assert_eq!(forced.random_cursor(), 0);
    world.set_random_script(vec![0.25]).unwrap();
    let mut paused = world.clone();
    paused.pause_random_configs(true).unwrap();
    assert!(run(&mut paused)
        .unwrap_err()
        .contains("not exactly enumerable"));
    assert_eq!(
        (paused.random_cursor(), paused.remaining_random_script()),
        (0, Some(1))
    );
    assert!(paused.pending_random().is_none());
    run(&mut world).unwrap();
    let event = &world.random_events()[0];
    assert_eq!(event.continuous.as_ref().unwrap().value, 1.);
    assert_eq!(event.source, RandomSource::Script);
    world.finish_random_controls().unwrap();
    assert!(world.require_natural_rng().is_err());
}

#[test]
#[ignore = "needs dde48a7 HSR_AXIS_DATA"]
fn aventurine_480_coin_uses_exclusive_dynamic_upper_bound_and_writes_the_live_modifier() {
    let file = data_480("Config/ConfigAbility/Avatar/Avatar_Aventurine_00_Ability.json");
    const COIN: &str = "MAvatar_Aventurine_00_Skill03_CoinAdd";
    const ENERGY: &str = "MAvatar_Aventurine_Passive_ShieldEnergy";
    let mut world = encounter();
    world
        .bundle_mut()
        .load_global_modifier_value(COIN, &file["GlobalModifiers"][COIN]);
    let charge = &file["GlobalModifiers"][ENERGY];
    world
        .bundle_mut()
        .load_global_modifier_value(ENERGY, &json!({"MaxLayer":charge["MaxLayer"]}));
    let add = &file["AbilityList"][6]["OnStart"][4];
    assert_eq!(add["ModifierName"]["Value"], COIN);
    world
        .bundle_mut()
        .load_ability_value("coin", &json!({"OnStart":[add]}));
    let ctx = ExecutionContext::new("actor", "coin");
    // Avatar_Aventurine_00_Config:271-275, 130403 Lv.10 ParamList[0] = 7; Max adds 1.
    world.entity_dynamics.insert_str("actor", 1661083993, 7.);
    let mut direct = world.clone();
    direct
        .execute_ability("coin", ctx.clone(), "OnStart")
        .unwrap();
    world.pause_random_configs(true).unwrap();
    let mut rest = world
        .execute_resumable_ability("coin", ctx, "OnStart")
        .unwrap();
    let point = world.pending_random().unwrap();
    assert_eq!(point.id.kind, RandomKind::SetDynamicValueByRandom);
    assert_eq!(values(&point), ["1", "2", "3", "4", "5", "6", "7"]);
    assert!(point.candidates.iter().all(|c| c.probability == 1. / 7.));
    assert!(world
        .resume_ability(&mut rest, &point.id, Some("8"))
        .is_err());
    assert_eq!(world.random_cursor(), 0);
    assert!(world.modifier_engine.has_modifier("actor", COIN, None));
    assert!(!world.modifier_engine.has_modifier("actor", ENERGY, None));
    let coin = |w: &BattleWorld| {
        assert!(!w.modifier_engine.has_modifier("actor", COIN, None));
        let uid = w
            .modifier_engine
            .owner_modifier_uids_slice("actor", Some(ENERGY))[0];
        w.modifier_engine.get_modifier(uid).unwrap().layer
    };
    for choice in ["1", "7"] {
        let mut branch = world.clone();
        branch
            .resume_ability(&mut rest.clone(), &point.id, Some(choice))
            .unwrap();
        assert_eq!(coin(&branch), choice.parse::<i32>().unwrap());
        assert_eq!(branch.entity_dynamics.get_str("actor", -150346945), None);
    }
    world.resume_ability(&mut rest, &point.id, None).unwrap();
    assert!(rest.is_none());
    assert_eq!(coin(&world), coin(&direct));
    assert_eq!(world.random_events(), direct.random_events());
    assert_eq!(world.task_count, direct.task_count);
}

#[test]
fn random_select_in_target_list_preserves_slot_identity_and_the_parameter() {
    let mut world = encounter();
    let mut ctx = ExecutionContext::new("actor", "slots");
    ctx.param_entity_id = Some("c".into());
    let pick = json!({"$type":"RPG.GameCore.RandomSelectInTargetList"});
    for bad in [vec![], vec!["stale".into()]] {
        ctx.ability_target_ids = bad;
        let mut branch = world.clone();
        assert!(branch.execute_task(&pick, &mut ctx).is_err());
        assert_eq!(branch.random_cursor(), 0);
    }
    ctx.ability_target_ids = vec!["a".into(), "a".into(), "b".into()];
    world.set_random_script(vec![0.5, 0.9, 0.2]).unwrap();
    world.execute_task(&pick, &mut ctx).unwrap();
    assert_eq!(ctx.ability_target_selection, Some(1));
    assert_eq!(ctx.current_ability_targets(), ["a"]);
    assert_eq!(
        world.random_events()[0].selected_candidate().unwrap().value,
        "1:a"
    );
    world.execute_task(&pick, &mut ctx).unwrap();
    assert_eq!(ctx.current_ability_targets(), ["b"]);
    assert_eq!(ctx.owner_ability_targets(), ["a", "a", "b"]);
    // In a nested visitor the temporary target is c, but wire 2207 just chose b.
    let mut visit = ctx.clone();
    visit.ability_owner_targets = Some(std::mem::replace(
        &mut visit.ability_target_ids,
        vec!["c".into()],
    ));
    world.get_entity_mut("b").unwrap().current_hp = 0.;
    world.sync_views_fast();
    let alive = json!({"$type":"RPG.GameCore.ByTargetAliveState", "TargetType":{"Alias":"AbilityTargetEntity"}});
    let compiled = crate::vm::ir::CompiledPredNode::from_json(Some(&alive));
    assert!(!crate::vm::predicates::eval_predicate(&world, Some(&alive), &visit).unwrap());
    assert!(!crate::vm::predicates::eval_compiled_pred_node(&world, &compiled, &visit).unwrap());
    assert_eq!(ctx.param_entity_id.as_deref(), Some("c"));
    ctx.ability_target_ids = vec!["c".into()];
    world.execute_task(&pick, &mut ctx).unwrap();
    assert_eq!(ctx.current_ability_targets(), ["c"]);
    assert_eq!(world.random_cursor(), 3);
    world.finish_random_controls().unwrap();
}

#[test]
#[ignore = "needs dde48a7 HSR_AXIS_DATA"]
fn welt_480_bounce_keeps_owner_list_and_restores_outer_selection_after_inner_draw() {
    let file = data_480("Config/ConfigAbility/Avatar/Avatar_Welt_00_Ability.json");
    let phase = &file["AbilityList"][3];
    assert_eq!(phase["Name"], "Avatar_Welt_00_Skill02_Phase02");
    let mut bounce = phase["OnStart"][8].clone();
    let tasks = &mut bounce["TemplateParamSequences"]["ParamTaskList"]["TaskList"];
    let pick = tasks[0].clone();
    assert_eq!(pick["$type"], "RPG.GameCore.RandomSelectInTargetList");
    let mark = |alias, key| {
        json!({"$type":"RPG.GameCore.SetDynamicValue", "ContextScope":"TargetEntity",
        "TargetType":{"Alias":alias}, "DynamicKey":{"Hash":key}, "Value":1})
    };
    *tasks = json!([
        pick,
        mark("ParamEntity", 1),
        mark("AbilityTargetEntity", 2),
        mark("AbilityTargetGroup", 3)
    ]);
    let mut world = encounter();
    let globals = data_480("Config/ConfigGlobalTaskListTemplate/GlobalTaskListTemplate.json");
    let template = globals["TaskListTemplate"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["Name"] == "Bounce_SelectTarget")
        .unwrap();
    world
        .bundle_mut()
        .load_global_template_value("Bounce_SelectTarget", template);
    world.bundle_mut().load_ability_value(
        "visit",
        &json!({"OnStart":[pick, bounce, mark("AbilityTargetEntity", 4)]}),
    );
    let mut ctx = ExecutionContext::new("actor", "visit");
    ctx.ability_target_ids = vec!["b".into(), "a".into()];
    let mut direct = world.clone();
    direct
        .execute_ability("visit", ctx.clone(), "OnStart")
        .unwrap();
    world.pause_bounces(true).unwrap();
    world.pause_retargets(true).unwrap();
    let mut rest = world
        .execute_resumable_ability("visit", ctx, "OnStart")
        .unwrap();
    let mut fork = world.clone();
    let mut tail = rest.clone();
    for (kind, pool, choice) in [
        (RandomKind::RandomSelectInTargetList, vec!["b", "a"], "a"),
        (RandomKind::Bounce, vec!["a", "b", "c"], "c"),
        (RandomKind::RandomSelectInTargetList, vec!["b", "a"], "b"),
    ] {
        let p = fork.pending_random().unwrap();
        assert_eq!(p.id.kind, kind);
        assert_eq!(values(&p), pool);
        assert!(fork.resume_ability(&mut tail, &p.id, Some("bad")).is_err());
        assert_eq!(fork.pending_random().as_ref(), Some(&p));
        fork.resume_ability(&mut tail, &p.id, Some(choice)).unwrap();
    }
    assert!(tail.is_none());
    let marked = |w: &BattleWorld, key| {
        ["a", "b", "c"]
            .into_iter()
            .filter(|name| w.entity_dynamics.get_str(name, key) == Some(1.))
            .collect::<Vec<_>>()
    };
    assert_eq!(marked(&fork, 1), ["c"]);
    assert_eq!(marked(&fork, 2), ["b"]);
    assert_eq!(marked(&fork, 3), ["a", "b"]);
    assert_eq!(marked(&fork, 4), ["a"]);
    assert_eq!(world.random_cursor(), 0);
    for ev in direct.random_events() {
        world.resume_ability(&mut rest, &ev.id, None).unwrap();
    }
    assert!(rest.is_none());
    assert_eq!(world.task_count, direct.task_count);
    assert_eq!(world.random_events(), direct.random_events());
    for key in 1..=4 {
        assert_eq!(marked(&world, key), marked(&direct, key));
    }
}

#[test]
fn add_modifier_chance_options_accept_implemented_lifecycle_and_ui_fields_only() {
    let mut world = encounter();
    world.get_entity_mut("a").unwrap().base_effect_res = 0.5;
    world.bundle_mut().load_global_modifier_value(
        "slow",
        &json!({
            "StatusType": "Debuff",
            "BehaviorFlagList": ["STAT_SpeedDown"],
            "Stacking": "ReplaceByCaster"
        }),
    );
    let mut ctx = ExecutionContext::new("actor", "cast");
    ctx.ability_target_ids = vec!["a".into()];
    let mut task = json!({
        "$type": "RPG.GameCore.AddModifier",
        "TaskEnabled": true,
        "TargetType": {"Alias": "AbilityTargetEntity"},
        "ModifierName": {"Value": "slow"},
        "ReferenceModifierName": "slow",
        "Chance": 1.0,
        "LifeTime": 2,
        "LifeStepImmediately": true,
        "MaxLayer": 5,
        "LayerAddWhenStack": 2,
        "DynamicStrings": {"note": "v"},
        "IsShowUIMessageFromModel": true,
        "IsShowUIMessageOnUpdate": true,
        "ShowUIMessageDelayTime": 0.1,
        "ShowUIMessageInternalTime": 0.5,
        "ShowUIMessageCanMerge": true,
        "CustomUIModelAttachPointName": "Top",
        "CustomOffset": {"X": 0.0, "Y": 1.0, "Z": 0.0},
        "ForceVisible": true,
        "UseFixedPosition": false,
        "ScreenSpaceFloatMsg": true,
        "RefreshBuffUIDelayTime": 0.2,
        "InheritIconPosFromModifier": "slow"
    });
    let mut ok_world = world.clone();
    ok_world.set_random_script(vec![0.2]).unwrap();
    ok_world.execute_task(&task, &mut ctx.clone()).unwrap();
    ok_world.finish_random_controls().unwrap();
    let uid = ok_world
        .modifier_engine
        .owner_modifier_uids_slice("a", Some("slow"))[0];
    assert_eq!(ok_world.modifier_engine.get_modifier(uid).unwrap().layer, 2);
    assert!((ok_world.random_events()[0].candidates[0].probability - 0.5).abs() < 1e-12);

    let mut count_only = task.clone();
    count_only.as_object_mut().unwrap().remove("LayerAddWhenStack");
    count_only["Count"] = json!(3);
    let mut count_world = world.clone();
    count_world.set_random_script(vec![0.1]).unwrap();
    count_world
        .execute_task(&count_only, &mut ctx.clone())
        .unwrap();
    count_world.finish_random_controls().unwrap();
    let uid = count_world
        .modifier_engine
        .owner_modifier_uids_slice("a", Some("slow"))[0];
    assert_eq!(
        count_world.modifier_engine.get_modifier(uid).unwrap().layer,
        3
    );

    for (key, value) in [
        ("Count", json!(1)),
        ("LifeStepImmediately", json!(1)),
        ("DynamicStrings", json!(["bad"])),
        ("MaxTargetCount", json!(1)),
        ("InheritCaster", json!("TargetSelf")),
        ("AsSubModifier", json!(true)),
        ("IsSilenceAddAndStack", json!(true)),
    ] {
        let mut bad = task.clone();
        bad[key] = value;
        let mut branch = world.clone();
        assert!(branch
            .execute_task(&bad, &mut ctx.clone())
            .unwrap_err()
            .contains("chance options"));
        assert_eq!(branch.random_cursor(), 0);
    }
    task["StackingFlag"] = json!("Other");
    assert!(world
        .clone()
        .execute_task(&task, &mut ctx)
        .unwrap_err()
        .contains("chance options"));
}

#[test]
fn add_modifier_hit_and_resistance_rules_match_evidenced_flags_and_boundaries() {
    let mut world = encounter();
    world.get_entity_mut("actor").unwrap().base_effect_hit_rate = 0.2;
    world.get_entity_mut("a").unwrap().base_effect_res = 0.5;
    let defs = [
        ("self_mark", json!({})),
        ("attack", json!({"StatusType": "Debuff", "BehaviorFlagList": ["STAT_AttackDown"]})),
        ("speed", json!({"StatusType": "Debuff", "BehaviorFlagList": ["STAT_SpeedDown"]})),
        ("weak", json!({"StatusType": "Debuff", "BehaviorFlagList": ["STAT_AttachWeakness"]})),
        ("fatigue", json!({"StatusType": "Debuff", "BehaviorFlagList": ["STAT_Fatigue"]})),
        ("shock", json!({"StatusType": "Debuff", "BehaviorFlagList": ["STAT_DOT", "STAT_DOT_Electric"]})),
        ("bleed", json!({"StatusType": "Debuff", "BehaviorFlagList": ["STAT_DOT", "STAT_DOT_Bleed"]})),
        ("flavor", json!({"StatusType": "Debuff", "BehaviorFlagList": ["STAT_DOT", "KeepOnDeathrattle"]})),
        ("burn", json!({"StatusType": "Debuff", "BehaviorFlagList": ["STAT_DOT", "STAT_DOT_Burn"]})),
        ("frozen", json!({"StatusType": "Debuff", "BehaviorFlagList": ["DisableAction", "STAT_CTRL_Frozen_Effect", "STAT_CTRL_Frozen", "STAT_CTRL"]})),
        ("confine", json!({"StatusType": "Debuff", "BehaviorFlagList": ["STAT_CTRL", "STAT_Confine", "DisableAction", "STAT_SpeedDown", "AvatarBreak"]})),
        ("plain_non_debuff", json!({"BehaviorFlagList": []})),
        ("unknown_flag", json!({"StatusType": "Debuff", "BehaviorFlagList": ["STAT_UnknownCustom"]})),
    ];
    for (name, def) in defs {
        world.bundle_mut().load_global_modifier_value(name, &def);
    }
    let ctx = ExecutionContext::new("actor", "cast");

    let mut marker = world.clone();
    marker.pause_modifier_chances(true).unwrap();
    assert_eq!(marker.pick_modifier_chance(&ctx, "actor", "self_mark", 0.33, true), Ok(None));
    assert_eq!(marker.pending_random().unwrap().candidates[0].probability, 0.33);
    assert!(world.clone().pick_modifier_chance(&ctx, "a", "self_mark", 0.33, true).is_err());

    // Unrelated debuff_resist on target does not block non-matching debuffs.
    world
        .get_entity_mut("a")
        .unwrap()
        .debuff_resist
        .insert("STAT_CTRL_Frozen".into(), 1.0);
    for name in ["attack", "speed", "weak", "fatigue", "shock", "bleed", "flavor", "burn"] {
        let mut branch = world.clone();
        branch.pause_modifier_chances(true).unwrap();
        assert!(branch
            .pick_modifier_chance(&ctx, "a", name, 1.0, true)
            .unwrap()
            .is_none());
        let p = branch.pending_random().unwrap().candidates[0].probability;
        assert!((p - 0.6).abs() < 1e-12, "{name} expected 0.6, got {p}");
    }
    // Matching 1.0 debuff_resist deterministically resists without drawing RNG.
    assert_eq!(
        world.pick_modifier_chance(&ctx, "a", "frozen", 1.0, true),
        Ok(Some(false))
    );
    assert_eq!(world.random_cursor(), 0);

    // Single matching partial debuff_resist multiplies hit probability by (1 - flag_res).
    world
        .get_entity_mut("a")
        .unwrap()
        .debuff_resist
        .insert("STAT_CTRL_Frozen".into(), 0.5);
    let mut partial = world.clone();
    partial.pause_modifier_chances(true).unwrap();
    assert!(partial
        .pick_modifier_chance(&ctx, "a", "frozen", 1.0, true)
        .unwrap()
        .is_none());
    assert!((partial.pending_random().unwrap().candidates[0].probability - 0.3).abs() < 1e-12);

    // Confine without matching resist uses standard EHR * (1 - EffRes).
    let mut confine_w = world.clone();
    confine_w.pause_modifier_chances(true).unwrap();
    assert!(confine_w
        .pick_modifier_chance(&ctx, "a", "confine", 1.0, true)
        .unwrap()
        .is_none());
    assert!((confine_w.pending_random().unwrap().candidates[0].probability - 0.6).abs() < 1e-12);

    // The largest matching resistance wins; a negative specific resistance is clamped to zero.
    let mut multi = world.clone();
    multi
        .get_entity_mut("a")
        .unwrap()
        .debuff_resist
        .insert("STAT_CTRL".into(), 0.7);
    multi.pause_modifier_chances(true).unwrap();
    assert_eq!(multi.pick_modifier_chance(&ctx, "a", "frozen", 1.0, true), Ok(None));
    assert!((multi.pending_random().unwrap().candidates[0].probability - 0.18).abs() < 1e-12);

    let mut neg = world.clone();
    neg.get_entity_mut("a")
        .unwrap()
        .debuff_resist
        .insert("STAT_SpeedDown".into(), -0.1);
    neg.pause_modifier_chances(true).unwrap();
    assert_eq!(neg.pick_modifier_chance(&ctx, "a", "speed", 1.0, true), Ok(None));
    assert_eq!(neg.pending_random().unwrap().candidates[0].probability, 0.6);

    for flag in ["Endurance", "EnduranceLogicOnly"] {
        let mut guarded = world.clone();
        guarded
            .bundle_mut()
            .load_global_modifier_value("end", &json!({"BehaviorFlagList": [flag]}));
        guarded.grant_modifier_simple("a", "a", "end").unwrap();
        assert_eq!(guarded.pick_modifier_chance(&ctx, "a", "confine", 1.0, true), Ok(Some(false)));
        assert_eq!(guarded.random_cursor(), 0);
    }
    assert_eq!(world.pick_modifier_chance(&ctx, "actor", "speed", 1.0, true), Ok(Some(true)));
    assert!(world.clone()
        .pick_modifier_chance(&ctx, "a", "plain_non_debuff", 1.0, true)
        .unwrap_err()
        .contains("resistance rule"));
    world.pause_modifier_chances(true).unwrap();
    assert_eq!(world.pick_modifier_chance(&ctx, "a", "unknown_flag", 1.0, true), Ok(None));
    assert_eq!(world.pending_random().unwrap().candidates[0].probability, 0.6);
}
