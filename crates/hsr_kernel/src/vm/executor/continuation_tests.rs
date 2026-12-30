use super::*;
use crate::entity::{Entity, EntityId};
use serde_json::json;

fn actor() -> BattleWorld {
    let mut world = BattleWorld::new();
    world.add_entity(Entity::new(EntityId(1), "actor", 100.0, 1000.0, false));
    world.set_free_run_rng_seed(Some(71));
    world.strict_unknown_tasks = true;
    world
}

fn add(key: i32, value: i32) -> Value {
    json!({"$type":"RPG.GameCore.SetDynamicValueByAddValue", "DynamicKey":{"Hash":key}, "AddValue":value})
}

fn copy_local(key: i32) -> Value {
    json!({"$type":"RPG.GameCore.SetDynamicValue", "DynamicKey":{"Hash":key},
           "Value":{"IsDynamic":true, "DynamicKey":{"Hash":77}}})
}

fn local(value: i32) -> Value {
    json!({"$type":"RPG.GameCore.SetDynamicValue", "DynamicKey":{"Hash":77},
           "ContextScope":"ContextTaskTemplate", "Value":value})
}

fn draw() -> Value {
    json!({"$type":"RPG.GameCore.RandomConfig", "OddsList":[3,25],
           "TaskList":[local(4), [local(7)]]})
}

fn fixture() -> BattleWorld {
    let mut world = actor();
    world.bundle_mut().load_ability_value(
        "parent",
        &json!({"OnStart":[
            local(19), add(1,1),
            {"$type":"RPG.GameCore.TriggerAbility", "AbilityName":"child"},
            copy_local(5), add(6,1)
        ]}),
    );
    world.bundle_mut().load_ability_value("child", &json!({"OnStart":[
        {"$type":"RPG.GameCore.SequenceConfig", "TaskList":[
            add(2,1),
            {"$type":"RPG.GameCore.PredicateTaskList",
             "Predicate":{"$type":"RPG.GameCore.ByCompareBP", "CompareType":"GreaterEqual", "CompareValue":1},
             "SuccessTaskList":[local(3), draw(), copy_local(3)]},
            copy_local(4)
        ]}
    ]}));
    world
}

fn fields(world: &BattleWorld) -> Vec<Option<f64>> {
    (1..=6)
        .map(|key| world.entity_dynamics.get_str("actor", key))
        .collect()
}

fn finished(world: &BattleWorld) {
    assert!(world.pending_random().is_none());
    assert_eq!((world.attack_scope_depth, world.task_depth), (0, 0));
    assert!(world.task_path.is_empty());
    assert_eq!(world.attack_seq, 1);
}

#[test]
fn flagged_lifetimes_and_wrapped_projectile_resume_only_their_own_targets() {
    let mut world = actor();
    world.add_entity(Entity::new(EntityId(2), "other", 100., 1000., true));
    let mut ids = Vec::new();
    for (name, flag, owner) in [
        ("shock", "STAT_DOT_Electric", "actor"), ("shock2", "STAT_DOT_Electric", "actor"),
        ("burn", "STAT_DOT_Burn", "actor"), ("remote", "STAT_DOT_Electric", "other"),
    ] {
        world.bundle_mut().load_global_modifier_value(name, &json!({
            "BehaviorFlagList":[flag], "LifeTime":{"FixedValue":{"Value":2}}
        }));
        ids.push(world.grant_modifier_simple(owner, "actor", name).unwrap().unwrap());
    }
    world.bundle_mut().load_ability_value("wrapper", &json!({"OnStart":[
        {"$type":"RPG.GameCore.SetModifierValueByBehaviorFlag", "TargetType":{"Alias":"Caster"},
         "ModifierBehaviorFlags":["STAT_DOT_Electric"],"ModifyFunction":"Add","ValueType":"LifeTime","Value":2},
        {"$type":"RPG.GameCore.CreateTeamFormationSnapshot","Team":"TeamLight"},
        {"$type":"RPG.GameCore.AttachPreshowDamageTypeForSkill","SkillNameList":["Skill01"]},
        {"$type":"RPG.GameCore.RestoreTeamFormationSnapshot","Team":"TeamLight"},
        {"$type":"RPG.GameCore.TaskConfig"},
        {"$type":"RPG.GameCore.MakeSuccess","Task":{"$type":"RPG.GameCore.FireProjectile",
            "OnProjectileHit":[add(1,1), draw(), add(2,1)]}},
        add(3,1)
    ]}));
    world.pause_random_configs(true).unwrap();
    let mut pending = world.execute_resumable_ability("wrapper", ExecutionContext::new("actor","wrapper"), "OnStart").unwrap();
    let p = world.pending_random().unwrap();
    assert_eq!(fields(&world)[..3], [Some(1.), None, None]);
    world.resume_ability(&mut pending, &p.id, None).unwrap();
    assert_eq!(fields(&world)[..3], [Some(1.); 3]);
    assert_eq!(ids.iter().map(|&uid| world.modifier_engine.get_modifier(uid).unwrap().life_time)
        .collect::<Vec<_>>(), [Some(4.), Some(4.), Some(2.), Some(2.)]);
    finished(&world);
    let bad = json!({"$type":"RPG.GameCore.MakeSuccess","Task":{"$type":"RPG.GameCore.UnknownMechanic"}});
    assert!(world.execute_task(&bad, &mut ExecutionContext::new("actor","wrapper")).is_err());
}

#[test]
fn fork_nested_raw_and_compiled_tails_without_replaying_prefix() {
    let mut world = fixture();
    world.pause_random_configs(true).unwrap();
    let ctx = ExecutionContext::new("actor", "parent");
    let mut paused = world
        .execute_resumable_ability("parent", ctx.clone(), "OnStart")
        .unwrap();
    let point = world.pending_random().unwrap();
    assert_eq!(point.id.path, [2, 0, 1, 1]);
    assert_eq!(
        (
            point.cursor,
            world.random_cursor(),
            world.attack_scope_depth
        ),
        (0, 0, 2)
    );
    assert_eq!(fields(&world), [Some(1.), Some(1.), None, None, None, None]);
    let prefix = world.task_count;
    assert!(world
        .resume_ability(&mut paused, &point.id, Some("2"))
        .is_err());
    assert_eq!(world.task_count, prefix);
    assert_eq!(world.pending_random(), Some(point.clone()));
    assert!(world.first_task_error().is_none());
    let fork = |value: &str| {
        let mut branch = world.clone();
        let mut continuation = paused.clone();
        branch
            .resume_ability(&mut continuation, &point.id, Some(value))
            .unwrap();
        assert!(continuation.is_none());
        finished(&branch);
        assert_eq!(branch.task_count, prefix + 5);
        let chosen = if value == "0" { Some(4.) } else { Some(7.) };
        assert_eq!(
            fields(&branch),
            [Some(1.), Some(1.), chosen, chosen, Some(19.), Some(1.)]
        );
        branch.random_events()
    };
    let grand = fork("0");
    let minor = fork("1");
    assert_ne!(grand, minor);
    assert_eq!(minor, fork("1"));
    assert_eq!(grand, fork("0"));
    assert_eq!(world.random_cursor(), 0);
    world.resume_ability(&mut paused, &point.id, None).unwrap();
    finished(&world);
    let mut direct = fixture();
    direct.execute_ability("parent", ctx, "OnStart").unwrap();
    assert_eq!(fields(&world), fields(&direct));
    assert_eq!(world.task_count, direct.task_count);
    assert_eq!(world.random_events(), direct.random_events());
}

#[test]
fn repeated_pause_keeps_on_add_then_on_start_and_absolute_task_path() {
    let mut world = actor();
    world.bundle_mut().load_ability_value(
        "chain",
        &json!({
            "OnAdd":[add(1,1), draw(), add(2,1), draw()],
            "OnStart":[copy_local(3), add(4,1), draw(), copy_local(5)]
        }),
    );
    let ctx = ExecutionContext::new("actor", "chain");
    let mut direct = world.clone();
    direct
        .execute_ability("chain", ctx.clone(), "OnStart")
        .unwrap();
    world.pause_random_configs(true).unwrap();
    let mut paused = world
        .execute_resumable_ability("chain", ctx, "OnStart")
        .unwrap();
    for (cursor, index) in [1, 3, 2].into_iter().enumerate() {
        let point = world.pending_random().unwrap();
        assert_eq!(point.id.path, [index]);
        assert_eq!(point.cursor, cursor as u64);
        world.resume_ability(&mut paused, &point.id, None).unwrap();
    }
    assert!(paused.is_none());
    finished(&world);
    assert_eq!(fields(&world), fields(&direct));
    assert_eq!(world.random_events(), direct.random_events());
    assert_eq!(world.task_count, direct.task_count);
}

#[test]
fn synchronous_ancestor_is_a_gap_and_failed_resume_unwinds() {
    let mut unsupported = actor();
    unsupported.bundle_mut().load_ability_value(
        "delayed",
        &json!({"OnStart":[
            {"$type":"RPG.GameCore.PerformDelayExecute", "TaskList":[draw()]}, add(1,1)
        ]}),
    );
    unsupported.pause_random_configs(true).unwrap();
    let ctx = ExecutionContext::new("actor", "delayed");
    let error = unsupported
        .execute_ability("delayed", ctx, "OnStart")
        .unwrap_err();
    assert!(error.contains("unsupported random continuation"));
    assert_eq!(unsupported.random_error(), Some(error));
    assert_eq!(unsupported.random_cursor(), 0);
    assert_eq!(fields(&unsupported)[0], None);
    finished(&unsupported);

    let mut world = fixture();
    world.bundle_mut().load_ability_value(
        "child",
        &json!({"OnStart":[
            {"$type":"RPG.GameCore.RandomConfig", "OddsList":[1,1],
             "TaskList":[{"$type":"MissingTask"}, []]}
        ]}),
    );
    world.pause_random_configs(true).unwrap();
    let ctx = ExecutionContext::new("actor", "parent");
    let mut paused = world
        .execute_resumable_ability("parent", ctx, "OnStart")
        .unwrap();
    let point = world.pending_random().unwrap();
    let error = world
        .resume_ability(&mut paused, &point.id, Some("0"))
        .unwrap_err();
    assert!(
        error.contains("MissingTask")
            && error.contains("ability=child")
            && error.contains("path=[2, 0]"),
        "{error}"
    );
    assert!(paused.is_none());
    assert_eq!(fields(&world)[5], None);
    assert_eq!(world.first_task_error(), Some(error.as_str()));
    finished(&world);
}

#[test]
fn ignored_inner_failure_retains_first_context_and_path_per_world() {
    let mut world = actor();
    let mut clean = world.clone();
    let mut ctx = ExecutionContext::new("actor", "hook");
    ctx.modifier_owner_id = Some("owner".into());
    let bad = json!({"$type":"RPG.GameCore.RandomConfig", "TaskList":[[],[]]});
    let _ = world.execute_tasks(
        &[
            add(1, 1),
            json!({"$type":"RPG.GameCore.SequenceConfig", "TaskList":[bad]}),
        ],
        &mut ctx,
    );
    let _ = world.execute_task(&json!({"$type":"LaterFailure"}), &mut ctx);
    let first = world.first_task_error().unwrap();
    assert!(
        first.contains("missing TaskList or OddsList")
            && first.contains("ability=hook, caster=actor, owner=owner")
            && first.contains("path=[1, 0]"),
        "{first}"
    );
    assert_eq!(world.clone().first_task_error(), Some(first));
    clean.strict_unknown_tasks = false;
    assert!(clean.execute_task(&bad, &mut ctx).is_err());
    assert!(clean.first_task_error().is_none());
}

#[test]
fn nested_template_scope_and_condition_loop_resume_in_place() {
    let mut world = actor();
    let copy_x = |key| {
        json!({"$type":"RPG.GameCore.SetDynamicValue", "DynamicKey":{"Hash":key},
           "Value":{"IsDynamic":true, "DynamicKey":{"Value":"x"}}})
    };
    world.bundle_mut().load_ability_value("cast", &json!({"OnStart":[
        {"$type":"RPG.GameCore.IncludeTaskListTemplate", "Name":"outer", "DynamicValues":{"x":5}},
        copy_x(5)
    ]}));
    world.bundle_mut().load_global_template_value("outer", &json!([
        {"$type":"RPG.GameCore.IncludeTaskListTemplate", "Name":"inner", "DynamicValues":{"x":7},
         "ParamTarget":{"Alias":"Caster"}, "TemplateParamSequences":{"body":{"TaskList":[
           {"$type":"RPG.GameCore.ConditionLoopExecuteTaskListWithInterval", "MaxLoopCount":5,
            "Predicate":{"$type":"RPG.GameCore.ByCompareBP", "CompareType":"Greater", "CompareValue":1},
            "TaskList":[add(1,1),draw(),{"$type":"RPG.GameCore.ModifyTeamBoostPoint", "AddValue":-1}, add(2,1)]}
         ]}}},
        copy_x(4)
    ]));
    world.bundle_mut().load_global_template_value("inner", &json!([
        {"$type":"RPG.GameCore.TaskTemplateFetchParamSequence", "ParamName":"body"},
        copy_x(3),
        {"$type":"RPG.GameCore.LoopExecuteTaskList", "MaxLoopCount":2, "TaskList":[draw(),add(6,1)]}
    ]));
    let mut ctx = ExecutionContext::new("actor", "cast");
    ctx.local_dynamics.insert(dotnet_hash("x"), 9.);
    let mut direct = world.clone();
    direct
        .execute_ability("cast", ctx.clone(), "OnStart")
        .unwrap();
    world.pause_random_configs(true).unwrap();
    let mut paused = world
        .execute_resumable_ability("cast", ctx, "OnStart")
        .unwrap();
    for cursor in 0..4 {
        let point = world.pending_random().unwrap();
        assert_eq!(point.cursor, cursor);
        assert_eq!(point.id.occurrence, cursor % 2);
        world.resume_ability(&mut paused, &point.id, None).unwrap();
    }
    finished(&world);
    assert_eq!(fields(&world), [2., 2., 7., 5., 9., 2.].map(Some));
    assert_eq!(fields(&world), fields(&direct));
    assert_eq!(world.random_events(), direct.random_events());
    assert_eq!(world.task_count, direct.task_count);
}

#[test]
fn bounce_rechecks_live_targets_after_each_hit_and_skips_a_singleton_draw() {
    use crate::vm::random::RandomKind;
    let mut world = actor();
    world.get_entity_mut("actor").unwrap().base_atk = 1_000.;
    for (id, name) in [(2, "a"), (3, "b"), (4, "c")] {
        world.add_entity(Entity::new(EntityId(id), name, 100., 1., true));
    }
    let task = json!({"$type":"GLOABNLLLEL", "TargetType":{"Alias":"AllEnemy"},
        "ByRandom":true, "IncludeLimbo":true, "MaxNumber":1,
        "TaskList":[add(3,1), {"$type":"RPG.GameCore.DamageByAttackProperty", "TargetType":{"Alias":"ParamEntity"},
           "AttackProperty":{"DamageProperty":"Attack","DamagePercentage":1.0}}, add(4,1)],
        "FailedTaskList":[add(1,1)]});
    world.bundle_mut().load_ability_value("series", &json!({"OnStart":[
        {"$type":"RPG.GameCore.LoopExecuteTaskList", "MaxLoopCount":3, "TaskList":[task]}, add(2,1)
    ]}));
    world.pause_bounces(true).unwrap();
    world.pause_crits(true).unwrap();
    let mut paused = world
        .execute_resumable_ability(
            "series",
            ExecutionContext::new("actor", "series"),
            "OnStart",
        )
        .unwrap();
    let first = world.pending_random().unwrap();
    assert_eq!(first.candidates.len(), 3);
    world
        .resume_ability(&mut paused, &first.id, Some("b"))
        .unwrap();
    let hit = world.pending_random().unwrap();
    assert_eq!(hit.id.kind, RandomKind::Crit);
    assert_eq!(hit.id.target.as_deref(), Some("b"));
    assert!(world.damage_log.is_empty());
    assert_eq!(fields(&world)[2..4], [Some(1.), None]);
    world
        .resume_ability(&mut paused, &hit.id, Some("true"))
        .unwrap();
    let second = world.pending_random().unwrap();
    assert_eq!(
        second
            .candidates
            .iter()
            .map(|c| (c.value.as_str(), c.probability))
            .collect::<Vec<_>>(),
        [("a", 0.5), ("c", 0.5)]
    );
    assert!(world
        .resume_ability(&mut paused, &second.id, Some("b"))
        .is_err());
    assert_eq!(world.pending_random(), Some(second.clone()));
    assert_eq!(world.random_cursor(), 2);
    world
        .resume_ability(&mut paused, &second.id, Some("a"))
        .unwrap();
    for target in ["a", "c"] {
        let hit = world.pending_random().unwrap();
        assert_eq!(hit.id.kind, RandomKind::Crit);
        assert_eq!(hit.id.target.as_deref(), Some(target));
        world
            .resume_ability(&mut paused, &hit.id, Some("false"))
            .unwrap();
    }
    assert_eq!(world.random_cursor(), 5);
    assert_eq!(world.damage_log.len(), 3);
    assert_eq!(fields(&world)[..4], [None, Some(1.), Some(3.), Some(3.)]);
    assert!(world
        .entities
        .iter()
        .filter(|e| e.is_enemy)
        .all(|e| e.current_hp == 0.));
    finished(&world);
}

#[test]
fn limbo_retry_keeps_the_retry_context_without_leaking_it_into_the_caller() {
    let mut world = actor();
    for (id, name) in [(2, "a"), (3, "b")] {
        let mut enemy = Entity::new(EntityId(id), name, 100., 1000., true);
        enemy.current_hp = 0.;
        enemy.in_deathrattle_limbo = true;
        world.add_entity(enemy);
    }
    let task = json!({"$type":"GLOABNLLLEL", "TargetType":{"Alias":"TemplateParamEntityList"},
        "ByRandom":true, "IncludeLimbo":true, "MaxNumber":1,
        "TaskList":[local(4), draw(), {"$type":"RPG.GameCore.SetDynamicValue", "TargetType":{"Alias":"ParamEntity"},
          "ContextScope":"TargetEntity", "DynamicKey":{"Hash":2}, "Value":1}],
        "FailedTaskList":[add(1,1)]});
    world
        .bundle_mut()
        .load_ability_value("limbo", &json!({"OnStart":[local(9), task, copy_local(3)]}));
    let mut ctx = ExecutionContext::new("actor", "limbo");
    ctx.template_param_targets = vec!["a".into(), "b".into()];
    world.pause_bounces(true).unwrap();
    world.pause_random_configs(true).unwrap();
    let mut paused = world
        .execute_resumable_ability("limbo", ctx, "OnStart")
        .unwrap();
    let point = world.pending_random().unwrap();
    assert_eq!(point.candidates.len(), 2);
    assert!(!world.include_limbo && !world.include_phase_limbo);
    world
        .resume_ability(&mut paused, &point.id, Some("b"))
        .unwrap();
    let nested = world.pending_random().unwrap();
    assert_eq!(nested.id.target.as_deref(), Some("b"));
    assert!(!world.include_limbo && !world.include_phase_limbo);
    world
        .resume_ability(&mut paused, &nested.id, Some("1"))
        .unwrap();
    assert_eq!(world.entity_dynamics.get_str("b", 2), Some(1.));
    assert_eq!(world.entity_dynamics.get_str("a", 2), None);
    assert_eq!(fields(&world)[..3], [None, None, Some(9.)]);
    finished(&world);
}

fn root_480() -> std::path::PathBuf {
    std::env::var_os("HSR_AXIS_DATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480")
        })
}

fn data_480(file: &str) -> Value {
    serde_json::from_slice(&std::fs::read(root_480().join(file)).unwrap()).unwrap()
}

fn avatar_480(name: &str) -> BattleWorld {
    let data = data_480(&format!(
        "Config/ConfigAbility/Avatar/Avatar_{name}_00_Ability.json"
    ));
    let mut world = actor();
    world.add_entity(Entity::new(EntityId(2), "target", 100.0, 1000.0, true));
    load_480(&mut world, &data);
    world
}

fn load_480(world: &mut BattleWorld, data: &Value) {
    for ability in data["AbilityList"].as_array().unwrap() {
        world
            .bundle_mut()
            .load_ability_value(ability["Name"].as_str().unwrap(), ability);
    }
    for template in data["GlobalTemplates"].as_array().unwrap() {
        world
            .bundle_mut()
            .load_global_template_value(template["Name"].as_str().unwrap(), template);
    }
    for (name, modifier) in data["GlobalModifiers"].as_object().unwrap() {
        world
            .bundle_mut()
            .load_global_modifier_value(name, modifier);
    }
}

#[test]
#[ignore = "needs dde48a7 HSR_AXIS_DATA"]
fn silverwolf_480_insert_reports_missing_initial_box_weights() {
    let mut world = avatar_480("SilverWolf999");
    let ability = "Avatar_SilverWolf999_00_Item_Insert";
    world.pause_random_configs(true).unwrap();
    let error = world
        .execute_resumable_ability(ability, ExecutionContext::new("actor", ability), "OnStart")
        .unwrap_err();
    assert!(
        error.contains("-419053556") && error.contains(ability),
        "{error}"
    );
    assert_eq!(world.random_error(), Some(error));
    assert_eq!(world.random_cursor(), 0);
    finished(&world);
}

fn bind_e2_dynamics(world: &mut BattleWorld, id: i64, name: &str) -> FxHashMap<i64, i64> {
    let config = data_480(&format!(
        "Config/ConfigCharacter/Avatar/Avatar_{name}_00_Config.json"
    ));
    let mut tables = hsr_data::ExcelTables::new(root_480());
    tables.ensure_avatar_trees().unwrap();
    let tree = tables.avatar_tree_points.as_ref().unwrap()[&(id, 0)]
        .iter()
        .map(|(&key, row)| (key, row["MaxLevel"].as_i64().unwrap()))
        .collect();
    let (mut trained, _) =
        hsr_data::parse_skill_tree_overrides(&mut tables, id, &tree, false).unwrap();
    let avatar = tables.get_avatar_config(id, false).unwrap().unwrap();
    for skill in avatar["SkillList"].as_array().unwrap() {
        trained.entry(skill.to_string()).or_insert(1);
    }
    let levels =
        hsr_data::compute_effective_skill_levels(&mut tables, id, 2, Some(&trained), false)
            .unwrap();
    let dynamics = hsr_data::resolve_avatar_dynamic_floats(
        &mut tables,
        id,
        &config,
        2,
        &levels,
        false,
        &FxHashSet::default(),
    )
    .unwrap();
    for (key, value) in dynamics {
        world.entity_dynamics.insert_str("actor", key, value);
    }
    levels
}

#[test]
#[ignore = "needs dde48a7 HSR_AXIS_DATA"]
fn silverwolf_480_insert_forks_after_bp_and_score_adjust_the_initial_weights() {
    let mut world = avatar_480("SilverWolf999");
    // Item1 includes this global camera template; the real index retains its empty pruned body.
    let file = "Config/ConfigAbility/BattleEvent/EvolveBuild_01_Weapon_S2.json";
    let mut index = hsr_data::AbilityIndex::default();
    index.ingest_json_value(file, &data_480(file));
    let name = "VS_PFM_CameraShakeMiddle";
    let camera = &index.global_templates[name];
    assert!(camera.is_empty());
    world.bundle_mut().load_global_template_slice(name, camera);
    let levels = bind_e2_dynamics(&mut world, 1506, "SilverWolf999");
    assert_eq!(levels[&150608], 6);
    let weights = |w: &BattleWorld| {
        [-419053556, -419154903, -419121078].map(|k| w.entity_dynamics.get_str("actor", k).unwrap())
    };
    assert_eq!(weights(&world), [1., 1., 1.]);
    let ability = "Avatar_SilverWolf999_00_Item_Insert";
    let ctx = ExecutionContext::new("actor", ability);
    world.get_entity_mut("actor").unwrap().base_crit_rate = 0.;
    // RollItemIndex: BP <= 1 boosts item 2; CurScore < Skill11[5] boosts item 3.
    for (bp, score, expected) in [(1, 0., [1., 10., 10.]), (3, 60., [1., 1., 1.])] {
        let mut start = world.clone();
        start.sp.current_sp = bp;
        start
            .entity_dynamics
            .insert_str("actor", dotnet_hash("CurScore"), score);
        let mut direct = start.clone();
        start.pause_random_configs(true).unwrap();
        let mut paused = start
            .execute_resumable_ability(ability, ctx.clone(), "OnStart")
            .unwrap();
        let point = start.pending_random().unwrap();
        assert_eq!(weights(&start), expected);
        let total: f64 = expected.iter().sum();
        assert_eq!(
            point
                .candidates
                .iter()
                .map(|c| c.probability)
                .collect::<Vec<_>>(),
            expected.map(|w| w / total)
        );
        for (i, choice) in ["0", "1", "2"].into_iter().enumerate() {
            let mut fork = start.clone();
            let mut continuation = paused.clone();
            fork.resume_ability(&mut continuation, &point.id, Some(choice))
                .unwrap();
            assert!(continuation.is_none());
            assert_eq!(
                fork.entity_dynamics
                    .get_str("actor", dotnet_hash("CurrentItem")),
                Some((i + 1) as f64)
            );
            let mut next = [1., 1., 1.];
            next[i] = expected[i] * 0.01;
            assert_eq!(weights(&fork), next);
            finished(&fork);
        }
        assert_eq!(start.random_cursor(), 0);
        start.resume_ability(&mut paused, &point.id, None).unwrap();
        direct
            .execute_ability(ability, ctx.clone(), "OnStart")
            .unwrap();
        assert_eq!(weights(&start), weights(&direct));
        assert_eq!(start.random_events(), direct.random_events());
        assert_eq!(start.task_count, direct.task_count);
    }
}

fn bounce_world_480(name: &str) -> BattleWorld {
    let mut world = avatar_480(name);
    let data = data_480("Config/ConfigGlobalTaskListTemplate/GlobalTaskListTemplate.json");
    let template = data["TaskListTemplate"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["Name"] == "Bounce_SelectTarget")
        .unwrap();
    world
        .bundle_mut()
        .load_global_template_value("Bounce_SelectTarget", template);
    world.add_entity(Entity::new(EntityId(3), "left", 100., 1000., true));
    world.add_entity(Entity::new(EntityId(4), "right", 100., 1000., true));
    for name in ["target", "left", "right"] {
        world.get_entity_mut(name).unwrap().is_infinite_hp = true;
    }
    world.get_entity_mut("actor").unwrap().base_crit_rate = 0.;
    world
}

#[test]
#[ignore = "needs dde48a7 HSR_AXIS_DATA"]
fn silverwolf_480_skill11_resumes_bounces_then_rolls_an_item_once() {
    use crate::vm::random::RandomKind;
    let mut world = bounce_world_480("SilverWolf999");
    bind_e2_dynamics(&mut world, 1506, "SilverWolf999");
    world.current_skill_name = "Skill11".into();
    let ability = "Avatar_SilverWolf999_00_Skill11_Entry";
    let mut ctx = ExecutionContext::new("actor", ability);
    ctx.skill_target_ids = vec!["target".into(), "left".into(), "right".into()];
    let mut direct = world.clone();
    world.pause_bounces(true).unwrap();
    world.pause_random_configs(true).unwrap();
    let mut paused = world
        .execute_resumable_ability(ability, ctx.clone(), "OnStart")
        .unwrap();
    let count = |w: &BattleWorld, key| {
        w.entity_dynamics
            .get_str("actor", dotnet_hash(key))
            .unwrap()
    };
    // Avatar_SilverWolf999_00_Ability:14511 uses ceil(total shots / total items).
    assert_eq!(crate::expr::HASH_CEIL, -514975797);
    let shots = 100_usize.div_ceil(3);
    assert_eq!(count(&world, "Skill11_Shoot_TotalCount"), 100.);
    for i in 0..shots {
        let point = world.pending_random().unwrap();
        assert_eq!(point.id.kind, RandomKind::Bounce);
        assert_eq!(point.cursor, i as u64);
        assert_eq!(count(&world, "Skill11_Shoot_LeftCount"), (100 - i) as f64);
        world.resume_ability(&mut paused, &point.id, None).unwrap();
    }
    let roll = world.pending_random().unwrap();
    assert_eq!(roll.id.kind, RandomKind::RandomConfig);
    assert_eq!(world.damage_log.len(), shots);
    assert_eq!(count(&world, "Skill11_Shoot_LeftCount"), 66.);
    assert_eq!(count(&world, "Skill11_Item_LeftCount"), 3.);
    assert!(world.pending_use_skill_one_more.is_empty());
    for (choice, mapped) in [("0", "Skill12"), ("1", "Skill13"), ("2", "Skill14")] {
        let mut branch = world.clone();
        let mut end = paused.clone();
        branch
            .resume_ability(&mut end, &roll.id, Some(choice))
            .unwrap();
        assert_eq!(count(&branch, "Skill11_Item_LeftCount"), 2.);
        assert_eq!(
            branch.control_skill_mapping[&("actor".into(), "ControlSkill01".into())],
            mapped
        );
        assert_eq!(branch.damage_log.len(), shots);
        assert_eq!(branch.pending_use_skill_one_more["actor"].len(), 1);
        assert!(branch.scheduler.continuous_action_hold());
        finished(&branch);
    }
    world.resume_ability(&mut paused, &roll.id, None).unwrap();
    direct.execute_ability(ability, ctx, "OnStart").unwrap();
    assert_eq!(world.random_events(), direct.random_events());
    assert_eq!(world.task_count, direct.task_count);
    assert_eq!(world.control_skill_mapping, direct.control_skill_mapping);
    assert_eq!(
        world.pending_use_skill_one_more,
        direct.pending_use_skill_one_more
    );
}

#[test]
#[ignore = "needs dde48a7 HSR_AXIS_DATA"]
fn sparxie_480_twenty_bounces_resume_at_each_filtered_target_pool() {
    let mut world = bounce_world_480("Sparxie");
    let levels = bind_e2_dynamics(&mut world, 1501, "Sparxie");
    // Before the party's AvatarExtraSkillLevel, SkillAha is 1. It is not Skill04.
    assert_eq!((levels[&150120], levels[&150129]), (10, 1));
    assert_eq!(
        [136753734, -574691960, -155196268, 1574540189]
            .map(|key| world.entity_dynamics.get_str("actor", key)),
        [0.25, 0.5, 20., 2.].map(Some),
    );
    let ability = "Avatar_Sparxie_00_Skill04_Phase01";
    let mut ctx = ExecutionContext::new("actor", ability);
    ctx.skill_target_ids = vec!["target".into(), "left".into(), "right".into()];
    let mut direct = world.clone();
    world.pause_bounces(true).unwrap();
    let mut paused = world
        .execute_resumable_ability(ability, ctx.clone(), "OnStart")
        .unwrap();
    assert_eq!(world.damage_log.len(), 3);
    for shot in 0..20 {
        let point = world.pending_random().unwrap();
        assert_eq!(point.id.kind, crate::vm::random::RandomKind::Bounce);
        assert_eq!(point.id.occurrence, shot);
        assert_eq!(point.cursor, shot);
        assert_eq!(point.candidates.len(), 3);
        assert!(point.candidates.iter().all(|c| c.probability == 1. / 3.));
        if shot == 7 {
            for choice in ["left", "right", "target"] {
                let mut fork = world.clone();
                let mut continuation = paused.clone();
                fork.resume_ability(&mut continuation, &point.id, Some(choice))
                    .unwrap();
                assert_eq!(fork.damage_log.len(), 11);
                assert_eq!(fork.damage_log.last().unwrap().target_id, choice);
                assert_eq!(fork.pending_random().unwrap().cursor, 8);
            }
            assert_eq!(world.damage_log.len(), 10);
            assert_eq!(world.random_cursor(), 7);
        }
        world.resume_ability(&mut paused, &point.id, None).unwrap();
        assert_eq!(world.damage_log.len(), 4 + shot as usize);
    }
    assert!(paused.is_none());
    finished(&world);
    direct.execute_ability(ability, ctx, "OnStart").unwrap();
    assert_eq!(world.random_events(), direct.random_events());
    assert_eq!(world.task_count, direct.task_count);
    let hits = |w: &BattleWorld| {
        w.damage_log
            .iter()
            .map(|hit| (hit.target_id.clone(), hit.breakdown.final_damage))
            .collect::<Vec<_>>()
    };
    assert_eq!(hits(&world), hits(&direct));
}

#[test]
#[ignore = "needs dde48a7 HSR_AXIS_DATA"]
fn sparxie_480_skill_forks_after_taunt_before_prize() {
    let mut world = avatar_480("Sparxie");
    // Avatar_Sparxie_00_Config: Skill02 ParamList[1..4] at 150102 Lv10.
    for (hash, value) in [(610649425, 28.), (865794299, 3.), (-1166314553, 7.)] {
        world.entity_dynamics.insert_str("actor", hash, value);
    }
    let passive = "Avatar_Sparxie_00_PassiveSkill01";
    world
        .execute_ability(passive, ExecutionContext::new("actor", passive), "OnStart")
        .unwrap();
    let first = "Avatar_Sparxie_00_Skill02_Phase01";
    let mut ctx = ExecutionContext::new("actor", first);
    ctx.skill_target_ids.push("target".into());
    let mut direct = world.clone();
    world.pause_random_configs(true).unwrap();
    let mut paused = world
        .execute_resumable_ability(first, ctx.clone(), "OnStart")
        .unwrap();
    let point = world.pending_random().unwrap();
    assert_eq!(point.id.ability, "Avatar_Sparxie_00_Skill02_Phase02");
    assert_eq!(point.candidates[0].probability, 3. / 28.);
    assert_eq!(world.random_cursor(), 0);
    let taunt = |w: &BattleWorld| {
        w.modifier_engine
            .get_owner_modifier_uids("actor", Some("MAvatar_Sparxie_00_Skill02_Taunt"))
    };
    assert_eq!(taunt(&world).len(), 1);
    assert!(world.modifier_engine.has_modifier(
        "target",
        "MAvatar_Sparxie_00_Skill02_Taunt_Sub",
        Some("actor")
    ));
    assert_eq!(
        world.control_skill_mapping[&("actor".into(), "ControlSkill02".into())],
        "Skill21"
    );
    let pool = |w: &BattleWorld| {
        [1534702343, -361545546, -84723498].map(|key| w.entity_dynamics.get_str("actor", key))
    };
    assert_eq!(pool(&world), [Some(3.), Some(25.), None]);
    for (choice, grand, minor) in [("1", 3., 24.), ("0", 2., 25.)] {
        let mut branch = world.clone();
        let mut continuation = paused.clone();
        branch
            .resume_ability(&mut continuation, &point.id, Some(choice))
            .unwrap();
        assert!(continuation.is_none());
        assert_eq!(branch.attack_scope_depth, 0);
        assert_eq!(branch.random_cursor(), 1);
        assert_eq!(taunt(&branch), taunt(&world));
        assert_eq!(pool(&branch), [Some(grand), Some(minor), Some(1.)]);
    }
    assert_eq!(pool(&world), [Some(3.), Some(25.), None]);
    world.resume_ability(&mut paused, &point.id, None).unwrap();
    direct.execute_ability(first, ctx, "OnStart").unwrap();
    assert_eq!(pool(&world), pool(&direct));
    assert_eq!(world.task_count, direct.task_count);
    assert_eq!(world.random_events(), direct.random_events());
    assert_eq!(
        world.merged_attack_scope_active,
        direct.merged_attack_scope_active
    );
}

#[test]
fn modifier_callbacks_and_children_share_locals_without_changing_the_caller() {
    for with_callbacks in [false, true] {
        let mut world = actor();
        world.add_entity(Entity::new(EntityId(2), "target", 100., 1000., true));
        let hooks = if with_callbacks {
            json!([
                {"Event":"OnCreate", "CallbackConfig":[local(4)]},
                {"Event":"OnRefresh", "CallbackConfig":[local(7)]},
                {"Event":"OnStack", "CallbackConfig":[copy_local(1)]}
            ])
        } else {
            json!([])
        };
        world.bundle_mut().load_ability_value("cast", &json!({"Modifiers":{
            "parent":{"Stacking":"Replace", "_CallbackList":hooks,
                "AdditionConfig":{"SubModifierList":[{"Name":"child",
                    "TargetType":{"Alias":"ModifierOwnerEntity"},
                    "DynamicValues":{"8":{"IsDynamic":true,"DynamicKey":{"Hash":77}}}}]}},
            "child":{"Stacking":"Replace"}
        }}));
        let mut ctx = ExecutionContext::new("actor", "cast");
        ctx.param_entity_id = Some("target".into());
        ctx.local_dynamics.insert(77, 19.);
        let attach = json!({"$type":"RPG.GameCore.AddModifier", "ModifierName":"parent",
            "TargetType":{"Alias":"ParamEntity"}});
        for value in [4., 7.] {
            world.execute_task(&attach, &mut ctx).unwrap();
            let uid = world.modifier_engine.owner_modifier_uids_slice("target", Some("child"))[0];
            let child = world.modifier_engine.get_modifier(uid).unwrap();
            assert_eq!(child.dynamic_values[&8], if with_callbacks { value } else { 19. });
            assert_eq!(fields(&world)[0], with_callbacks.then_some(value));
            assert_eq!(ctx.local_dynamics[&77], 19.);
            assert!(ctx.modifier_uid.is_none() && ctx.modifier_owner_id.is_none());
        }
    }
}

#[test]
fn child_modifier_pauses_before_linking_and_resumes_only_the_remaining_siblings() {
    let mut world = actor();
    world.add_entity(Entity::new(EntityId(2), "other", 100., 1000., false));
    world.bundle_mut().load_ability_value("cast", &json!({
        "OnStart":[{"$type":"RPG.GameCore.AddModifier", "TargetType":{"Alias":"Caster"}, "ModifierName":"parent"},add(3,1)],
        "Modifiers":{
            "parent":{"AdditionConfig":{"SubModifierList":[
                {"Name":"child","TargetType":{"Alias":"AllLightTeam"}},
                {"Name":"last","TargetType":{"Alias":"Caster"}}
            ]}},
            "child":{"_CallbackList":[{"Event":"OnCreate","CallbackConfig":[add(1,1),draw(),add(2,1)]}]},
            "last":{}
        }
    }));
    let mut direct = world.clone();
    let ctx = ExecutionContext::new("actor", "cast");
    direct.execute_ability("cast", ctx.clone(), "OnStart").unwrap();
    world.pause_random_configs(true).unwrap();
    let mut paused = world.execute_resumable_ability("cast", ctx, "OnStart").unwrap();
    let uid = world.modifier_engine.owner_modifier_uids_slice("actor",Some("parent"))[0];
    for n in 0..2 {
        let point = world.pending_random().unwrap();
        assert_eq!(world.modifier_engine.get_modifier(uid).unwrap().sub_modifier_links.len(), n);
        assert!(paused.as_ref().unwrap().valid_checkpoint(&point, &world.task_path));
        let mut bytes = vec![];
        ciborium::into_writer(&paused, &mut bytes).unwrap();
        paused = ciborium::from_reader(bytes.as_slice()).unwrap();
        world.resume_ability(&mut paused, &point.id, None).unwrap();
    }
    finished(&world);
    assert_eq!(fields(&world)[..3], [Some(2.), Some(2.), Some(1.)]);
    let links = &world.modifier_engine.get_modifier(uid).unwrap().sub_modifier_links;
    assert_eq!(links.len(), 3);
    assert_eq!(links, &direct.modifier_engine.get_modifier(uid).unwrap().sub_modifier_links);
    assert_eq!(world.random_events(), direct.random_events());
    assert_eq!(world.task_count, direct.task_count);
}

#[test]
fn listener_siblings_inherit_parent_locals_but_share_hit_changes_even_on_error() {
    let mut world = actor();
    let change = json!({"$type":"RPG.GameCore.ModifyDamageData", "DamageValue":3});
    for (name, tasks) in [
        ("first", json!([local(7), change])),
        ("second", json!([copy_local(1), local(4), change])),
        ("last", json!([copy_local(2), {"$type":"BadListenerTask"}])),
    ] {
        world.bundle_mut().load_global_modifier_value(
            name,
            &json!({"_CallbackList":[{"Event":"OnBeforeHitAll", "CallbackConfig":tasks}]}),
        );
        world.grant_modifier_simple("actor", "actor", name).unwrap().unwrap();
    }
    let mut ctx = ExecutionContext::new("caster", "hit");
    ctx.modifier_owner_id = Some("parent".into());
    ctx.local_dynamics.insert(77, 19.);
    ctx.damage_data = Some(FxHashMap::default());
    let err = world.dispatch_event("OnBeforeHitAll", Some("actor"), &mut ctx).unwrap_err();
    assert!(err.contains("BadListenerTask") && err.contains("modifier=last"));
    assert_eq!(fields(&world)[..2], [Some(19.), Some(19.)]);
    assert_eq!(ctx.local_dynamics[&77], 19.);
    assert_eq!(ctx.damage_data.unwrap()["DamageValue"], 6.);
    assert_eq!((ctx.caster_id.as_str(), ctx.ability_name.as_str()), ("caster", "hit"));
    assert_eq!(ctx.modifier_owner_id.as_deref(), Some("parent"));
    assert!(ctx.modifier_uid.is_none() && ctx.listener_site.is_none());
    assert!(world.task_path.is_empty());
}

#[test]
fn listener_snapshot_and_lifecycle_continue_in_order_and_unwind_on_failure() {
    let mut world = actor();
    let attach = |name| json!({"$type":"RPG.GameCore.AddModifier", "TargetType":{"Alias":"Caster"}, "ModifierName":name});
    let when = |tasks: Value| {
        json!({"$type":"RPG.GameCore.PredicateTaskList", "Predicate":{
        "$type":"RPG.GameCore.ByCheckModifierCallBackName", "ModifierName":"trigger"}, "SuccessTaskList":tasks})
    };
    let callback = |event, tasks| json!({"Event":event, "CallbackConfig":[when(tasks)]});
    let choose = json!({"$type":"RPG.GameCore.RandomConfig", "OddsList":[1,1],
        "TaskList":[[attach("late"), add(2,1)], {"$type":"BadListenerTask"}]});
    let first = callback("OnModifierAdd", json!([add(1, 1), local(99), choose]));
    let next = callback("OnModifierAdd", json!([copy_local(7), add(3, 1), draw()]));
    let listen = callback("OnListenModifierAdd", json!([add(4, 1), draw()]));
    let added = callback("OnAddModifierSuc", json!([add(5, 1)]));
    let late = callback("OnModifierAdd", json!([add(3, 10)]));
    for (name, callbacks) in [
        ("trigger", json!([])),
        ("first", json!([first])),
        ("second", json!([next, listen, added])),
        ("late", json!([late])),
    ] {
        world
            .bundle_mut()
            .load_global_modifier_value(name, &json!({"_CallbackList":callbacks}));
    }
    let uid = world
        .grant_modifier_simple("actor", "actor", "first")
        .unwrap()
        .unwrap();
    let second = world
        .grant_modifier_simple("actor", "actor", "second")
        .unwrap()
        .unwrap();
    world.bundle_mut().load_ability_value(
        "cast",
        &json!({"OnStart":[local(19),attach("trigger"),copy_local(6)]}),
    );
    world.pause_random_configs(true).unwrap();
    let mut paused = world
        .execute_resumable_ability("cast", ExecutionContext::new("actor", "cast"), "OnStart")
        .unwrap();
    let p = world.pending_random().unwrap();
    assert_eq!(fields(&world), [Some(1.), None, None, None, None, None]);
    assert_eq!(world.apc_defer_depth, 1);
    assert_eq!(
        world
            .active_listener_events
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        [(uid, 3)]
    );
    let mut failed = world.clone();
    let error = failed
        .resume_ability(&mut paused.clone(), &p.id, Some("1"))
        .unwrap_err();
    assert!(
        error.contains("BadListenerTask") && error.contains("modifier=first"),
        "{error}"
    );
    assert!(failed.active_listener_events.is_empty());
    assert_eq!(failed.apc_defer_depth, 0);
    assert_eq!(fields(&failed), fields(&world));
    finished(&failed);
    for (cursor, guard) in [(0, (uid, 3)), (1, (second, 3)), (2, (second, 0))] {
        let point = world.pending_random().unwrap();
        assert_eq!(point.cursor, cursor);
        assert!(world.active_listener_events.contains(&guard));
        assert_eq!(world.apc_defer_depth, 1);
        world
            .resume_ability(&mut paused, &point.id, Some("0"))
            .unwrap();
    }
    assert!(paused.is_none());
    assert_eq!(world.apc_defer_depth, 0);
    assert!(world.active_listener_events.is_empty());
    assert!(world.modifier_engine.has_modifier("actor", "late", None));
    assert_eq!(fields(&world), [1., 1., 1., 1., 1., 19.].map(Some));
    assert_eq!(world.entity_dynamics.get_str("actor", 7), Some(0.));
    finished(&world);
}

#[test]
fn modifier_hooks_and_success_tails_resume_before_the_next_target() {
    let mut world = actor();
    world.add_entity(Entity::new(EntityId(2), "friend", 90., 1000., false));
    let hook = |event, k| json!({"Event":event,"CallbackConfig":[add(k,1),draw()]});
    world.bundle_mut().load_global_modifier_value(
        "hook",
        &json!({"_CallbackList":[hook("OnCreate",1),hook("OnCreate",2),hook("OnAdded",3),
              hook("OnStack",4),hook("OnModifierAdd",5)]}),
    );
    world.bundle_mut().load_ability_value(
        "cast",
        &json!({"OnStart":[local(19),
            {"$type":"RPG.GameCore.AddModifier", "TargetType":{"Alias":"AllLightTeam"},
             "ModifierName":"hook", "SuccessTaskList":[draw(),add(6,1)]}, copy_local(7)
        ]}),
    );
    let ctx = ExecutionContext::new("actor", "cast");
    let mut direct = world.clone();
    direct.execute_ability("cast", ctx.clone(), "OnStart").unwrap();
    world.pause_random_configs(true).unwrap();
    let mut paused = world.execute_resumable_ability("cast", ctx, "OnStart").unwrap();
    for cursor in 0..12 {
        let point = world.pending_random().unwrap();
        assert_eq!(point.cursor, cursor);
        assert_eq!(world.apc_defer_depth, usize::from(cursor % 6 < 5));
        assert_eq!(world.deferred_hp_sync_uids.len(), usize::from(cursor % 6 < 4));
        assert_eq!(world.modifier_engine.has_modifier("friend", "hook", None), cursor >= 6);
        assert_eq!(world.entity_dynamics.get_str("actor", 7), None);
        world.resume_ability(&mut paused, &point.id, None).unwrap();
    }
    assert!(paused.is_none());
    assert_eq!(world.apc_defer_depth, 0);
    assert!(world.active_listener_events.is_empty());
    assert!(world.deferred_hp_sync_uids.is_empty());
    assert_eq!(fields(&world), [2.,2.,2.,2.,2.,2.].map(Some));
    assert_eq!(world.entity_dynamics.get_str("actor", 7), Some(19.));
    assert_eq!(world.random_events(), direct.random_events());
    assert_eq!(world.task_count, direct.task_count);
    finished(&world);
}

#[test]
#[ignore = "needs dde48a7 HSR_AXIS_DATA"]
fn gluttony_480_random_bullet_resumes_the_original_modifier_template_and_shoot_tail() {
    const KING: &str = "Monster_503501202";
    const BE: &str = "BattleEvent_20042";
    const INIT: &str = "Monster_W5_Gluttony_00_Skill07_Phase02";
    const SHOOT: &str = "BattleEvent_Monster_W5_Gluttony_00_Part2_SelectShoot";
    const GAME: &str = "MMonster_W5_Gluttony_00_Part2_Game";
    const TRIGGER: &str = "MMonster_W5_Gluttony_00_Part2_Game_Skill07";
    let data = data_480("Config/ConfigAbility/Monster/Monster_W5_Gluttony_00_Ability.json");
    let mut tables = hsr_data::ExcelTables::new(root_480());
    let spec = hsr_data::compile_monster(
        &mut tables,
        &Default::default(),
        503501202,
        120,
        Some(3),
        None,
        false,
    )
    .unwrap();
    let (_, _, dynamics) = hsr_data::collect_monster_blueprint_extras(&mut tables, &spec).unwrap();
    let mut world = actor();
    let mut king = Entity::new(EntityId(2), KING, spec.speed, spec.hp, true);
    king.monster_phase = 2;
    world.add_entity(king);
    world
        .named_targets_map
        .insert("W5_Gluttony_00".into(), vec![KING.into()]);
    let mut be = Entity::new(EntityId(3), BE, 100., 1000., false);
    be.is_battle_event = true;
    world.add_entity(be);
    for (hash, value) in dynamics {
        world.entity_dynamics.insert_str(KING, hash, value);
    }
    load_480(&mut world, &data);
    // VM subsystem: bind the genuine game modifier without simulating the stage or player input.
    let setup = data["AbilityList"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["Name"] == INIT)
        .unwrap();
    assert_eq!(setup["OnStart"][4]["ModifierName"]["Value"], GAME);
    world
        .execute_task(&setup["OnStart"][4], &mut ExecutionContext::new(KING, INIT))
        .unwrap();
    let game = world
        .modifier_engine
        .get_owner_modifier_uids(KING, Some(GAME))[0];
    let round = |w: &BattleWorld| {
        w.modifier_engine.get_modifier(game).unwrap().dynamic_values[&dotnet_hash("MDF_Round")]
    };
    let trigger = |w: &BattleWorld| {
        w.modifier_engine
            .get_owner_modifier_uids(KING, Some(TRIGGER))
    };
    let bullet = |w: &BattleWorld| w.entity_dynamics.get_str(BE, dotnet_hash("Bullet"));
    assert_eq!(round(&world), -1.);
    let ctx = ExecutionContext::new(BE, SHOOT);
    let mut direct = world.clone();
    world.pause_random_configs(true).unwrap();
    assert!(world
        .execute_resumable_ability(SHOOT, ctx.clone(), "OnStart")
        .unwrap()
        .is_none());
    assert_eq!(
        (round(&world), bullet(&world), world.random_cursor()),
        (0., Some(0.), 0)
    );
    assert!(trigger(&world).is_empty());
    let mut paused = world
        .execute_resumable_ability(SHOOT, ctx.clone(), "OnStart")
        .unwrap();
    let point = world.pending_random().unwrap();
    assert_eq!(point.id.ability, INIT);
    assert_eq!(point.id.actor, KING);
    assert_eq!(point.id.target.as_deref(), Some(KING));
    assert_eq!(point.id.path, [1, 0, 0, 2]);
    assert_eq!(point.cursor, 0);
    assert_eq!(point.candidates.len(), 2);
    assert!((point.candidates[1].probability - 0.33).abs() < 1e-12);
    assert_eq!(round(&world), 1.);
    assert_eq!(trigger(&world).len(), 1);
    assert!(world.active_listener_events.contains(&(game, 3)));
    assert_eq!(world.apc_defer_depth, 1);
    for (choice, value) in [("1", 1.), ("0", 0.)] {
        let mut branch = world.clone();
        let mut saved = paused.clone();
        branch
            .resume_ability(&mut saved, &point.id, Some(choice))
            .unwrap();
        assert!(saved.is_none());
        assert_eq!(branch.random_cursor(), 1);
        assert_eq!(bullet(&branch), Some(value));
        // Safe shots enter the Phase02 template, which advances only the BE preview.
        assert_eq!(
            branch.entity_dynamics.get_str(BE, dotnet_hash("Round")),
            Some(if choice == "0" { 2. } else { 1. })
        );
        if choice == "0" {
            assert_eq!(round(&branch), 1.);
        }
        assert!(
            branch.first_task_error().is_none(),
            "{:?}",
            branch.first_task_error()
        );
        assert!(branch.random_error().is_none());
        assert_eq!(
            branch.modifier_engine.has_modifier(KING, GAME, None),
            choice == "0"
        );
        assert!(trigger(&branch).is_empty());
        assert!(branch.active_listener_events.is_empty());
        assert_eq!(
            (
                branch.apc_defer_depth,
                branch.attack_scope_depth,
                branch.task_depth
            ),
            (0, 0, 0)
        );
    }
    assert_eq!(trigger(&world).len(), 1);
    assert_eq!(world.random_cursor(), 0);
    world.resume_ability(&mut paused, &point.id, None).unwrap();
    for _ in 0..2 {
        direct
            .execute_ability(SHOOT, ctx.clone(), "OnStart")
            .unwrap();
    }
    assert_eq!(world.random_events(), direct.random_events());
    assert_eq!(world.task_count, direct.task_count);
    assert_eq!(bullet(&world), bullet(&direct));
}

#[test]
fn dynamic_watches_resume_before_derived_writes_and_remaining_targets() {
    let mut world = actor();
    world.add_entity(Entity::new(EntityId(2), "other", 100., 1000., false));
    let rule = hsr_data::character::DERIVED_ADDITIVE_DYNAMIC_RULES.iter()
        .find(|rule| rule.propagate_at_runtime).unwrap();
    world.bundle_mut().load_global_modifier_value("watch", &json!({
        "OnDynamicValueChange":[
            {"Key":{"Hash":rule.bonus_hash},"Ranges":[
                {"Min":1,"OnEnterRange":[add(1,1),draw(),add(2,1)],"OnChange":[add(6,1)]},
                {"Min":1,"OnChange":[add(3,1)]}
            ]},
            {"Key":{"Hash":rule.derived_hash},"Ranges":[{"OnChange":[draw(),add(4,1)]}]}
        ]
    }));
    for name in ["actor", "other"] {
        world.entity_dynamics.insert_str(name, rule.base_hash, 10.);
        world.entity_dynamics.insert_str(name, rule.derived_hash, 10.);
        world.grant_modifier_simple(name, "actor", "watch").unwrap().unwrap();
    }
    world.bundle_mut().load_ability_value("cast", &json!({"OnStart":[
        local(19), {"$type":"RPG.GameCore.SetDynamicValueByAddValue","TargetType":{"Alias":"AllLightTeam"},
            "DynamicKey":{"Hash":rule.bonus_hash},"AddValue":2}, copy_local(5)
    ]}));
    let ctx = ExecutionContext::new("actor", "cast");
    let mut direct = world.clone();
    direct.execute_ability("cast", ctx.clone(), "OnStart").unwrap();
    world.pause_random_configs(true).unwrap();
    let mut paused = world.execute_resumable_ability("cast", ctx, "OnStart").unwrap();
    assert_eq!(world.entity_dynamics.get_str("actor", rule.derived_hash), Some(10.));
    assert_eq!(world.entity_dynamics.get_str("other", rule.bonus_hash), None);
    for _ in 0..4 {
        let point = world.pending_random().unwrap();
        assert!(paused.as_ref().unwrap().valid_checkpoint(&point, &world.task_path));
        let mut bytes = Vec::new();
        ciborium::into_writer(&paused, &mut bytes).unwrap();
        paused = ciborium::from_reader(bytes.as_slice()).unwrap();
        world.resume_ability(&mut paused, &point.id, None).unwrap();
    }
    finished(&world);
    assert_eq!(world.watch_depth, 0);
    assert_eq!(world.random_events(), direct.random_events());
    assert_eq!(world.task_count, direct.task_count);
    assert_eq!(fields(&world), fields(&direct));
    assert_eq!(fields(&world)[4..], [Some(19.), None]);
    for name in ["actor", "other"] {
        let baseline = direct.entity_dynamics.get_str(name, rule.derived_hash);
        assert_eq!(world.entity_dynamics.get_str(name, rule.derived_hash), baseline, "{name}: resumed");
        assert_eq!(baseline, Some(12.), "{name}: uninterrupted");
    }
}

#[test]
fn break_listeners_resume_on_both_sides_of_damage_without_repeating_the_hit() {
    let mut world = actor();
    world.record_break_damage = true;
    let mut mob = Entity::new(EntityId(2), "mob", 100., 100_000., true);
    mob.max_toughness = 60.;
    mob.current_toughness = 10.;
    mob.max_red_stance = 15.;
    mob.red_stance_count = 1;
    mob.weaknesses = vec!["Fire".into()];
    world.add_entity(mob);
    for (event, owner, key) in [
        ("OnBeforeBeingBreak", "mob", 1), ("OnTriggerBreak", "actor", 2),
        ("OnListenBreak", "actor", 3), ("OnEnterRedStance", "mob", 4),
    ] {
        world.bundle_mut().load_global_modifier_value(event, &json!({
            "_CallbackList":[{"Event":event, "CallbackConfig":[add(key,1),draw(),add(5,1)]}]
        }));
        world.grant_modifier_simple(owner, "actor", event).unwrap().unwrap();
    }
    world.bundle_mut().load_ability_value("cast", &json!({"OnStart":[
        {"$type":"RPG.GameCore.DamageByAttackProperty", "TargetType":{"Alias":"AllDarkTeam"},
         "AttackProperty":{"AttackType":"Normal","DamageType":{"DamageType":"Fire"},
            "DamagePercentage":0.0,"StanceValue":30.0}}, add(6,1)
    ]}));
    let mut direct = world.clone();
    let ctx = ExecutionContext::new("actor", "cast");
    direct.execute_ability("cast", ctx.clone(), "OnStart").unwrap();
    world.pause_random_configs(true).unwrap();
    let mut paused = world.execute_resumable_ability("cast", ctx, "OnStart").unwrap();
    for _ in 0..7 {
        let point = world.pending_random().unwrap();
        assert!(paused.as_ref().unwrap().valid_checkpoint(&point, &world.task_path));
        assert_eq!(world.get_entity("mob").unwrap().current_toughness, 0.);
        assert_eq!(fields(&world)[5], None);
        world.resume_ability(&mut paused, &point.id, None).unwrap();
    }
    finished(&world);
    assert_eq!(fields(&world), fields(&direct));
    assert_eq!(fields(&world)[5], Some(1.));
    assert_eq!(world.task_count, direct.task_count);
    assert_eq!(world.random_events(), direct.random_events());
    assert_eq!(world.damage_log.len(), direct.damage_log.len());
    let mob = world.get_entity("mob").unwrap();
    assert_eq!(mob.current_hp, direct.get_entity("mob").unwrap().current_hp);
    assert_eq!((mob.current_red_stance, mob.red_stance_count), (0., 0));
}

#[test]
fn crit_resumes_raw_and_compiled_hits_before_child_and_parent_tails() {
    use crate::vm::random::RandomKind;
    for raw in [false, true] {
        let mut world = actor();
        let attacker = world.get_entity_mut("actor").unwrap();
        attacker.base_atk = 100.;
        attacker.base_crit_rate = 0.25;
        attacker.base_crit_dmg = 1.;
        for (id, name) in [(2, "a"), (3, "b")] {
            world.add_entity(Entity::new(EntityId(id), name, 100., 10_000., true));
        }
        world.bundle_mut().load_global_modifier_value(
            "watch",
            &json!({"_CallbackList":[
                {"Event":"OnAttackerPrepareAttackData", "CallbackConfig":[add(1,1)]},
                {"Event":"OnBeforeHit", "CallbackConfig":[add(2,1)]},
                {"Event":"OnAfterHit", "CallbackConfig":[add(3,1)]},
                {"Event":"OnAfterAttack", "CallbackConfig":[add(4,1)]}
            ]}),
        );
        world
            .grant_modifier_simple("actor", "actor", "watch")
            .unwrap()
            .unwrap();
        let hit = json!({"$type":"RPG.GameCore.DamageByAttackProperty", "TargetType":{"Alias":"AllDarkTeam"},
            "AttackProperty":{"DamageProperty":"Attack","DamagePercentage":1.0}});
        let hit = if raw {
            json!({"$type":"RPG.GameCore.LoopExecuteTaskList", "MaxLoopCount":1,"TaskList":[hit]})
        } else {
            hit
        };
        world
            .bundle_mut()
            .load_ability_value("hit", &json!({"OnStart":[hit,draw(),copy_local(5)]}));
        world.bundle_mut().load_ability_value(
            "cast",
            &json!({"OnStart":[local(19),
            {"$type":"RPG.GameCore.TriggerAbility", "AbilityName":"hit"},copy_local(6)]}),
        );
        let ctx = ExecutionContext::new("actor", "cast");
        let mut direct = world.clone();
        world.pause_crits(true).unwrap();
        world.pause_random_configs(true).unwrap();
        let mut paused = world
            .execute_resumable_ability("cast", ctx.clone(), "OnStart")
            .unwrap();
        let first = world.pending_random().unwrap();
        assert_eq!(first.id.kind, RandomKind::Crit);
        assert_eq!(first.id.ability, "hit");
        assert_eq!(first.id.target.as_deref(), Some("a"));
        assert_eq!(first.id.path, if raw { vec![1, 0, 0] } else { vec![1, 0] });
        assert_eq!(first.candidates[0].probability, 0.25);
        assert_eq!(fields(&world), [Some(1.), Some(1.), None, None, None, None]);
        let prefix = world.task_count;
        assert!(world
            .resume_ability(&mut paused, &first.id, Some("0"))
            .is_err());
        assert_eq!(world.pending_random(), Some(first.clone()));
        assert_eq!(world.task_count, prefix);
        for (choice, multiplier) in [("false", 1.), ("true", 2.)] {
            let mut branch = world.clone();
            let mut saved = paused.clone();
            branch
                .resume_ability(&mut saved, &first.id, Some(choice))
                .unwrap();
            let next = branch.pending_random().unwrap();
            assert_eq!(next.id.target.as_deref(), Some("b"));
            assert_eq!(next.cursor, 1);
            assert_eq!(branch.damage_log.len(), 1);
            assert_eq!(branch.damage_log[0].breakdown.crit_mult, multiplier);
            assert_eq!(
                fields(&branch),
                [Some(1.), Some(2.), Some(1.), None, None, None]
            );
            assert_eq!(branch.apc_defer_depth, 1);
            assert!(branch.modifier_engine.active_hit_order_cutoff.is_some());
        }
        assert_eq!(world.random_cursor(), 0);
        assert!(world.damage_log.is_empty());
        for (cursor, kind) in [RandomKind::Crit, RandomKind::Crit, RandomKind::RandomConfig]
            .into_iter()
            .enumerate()
        {
            let point = world.pending_random().unwrap();
            assert_eq!((point.cursor, point.id.kind), (cursor as u64, kind));
            world.resume_ability(&mut paused, &point.id, None).unwrap();
        }
        assert!(paused.is_none());
        finished(&world);
        assert_eq!(world.apc_defer_depth, 0);
        assert!(world.modifier_engine.active_hit_order_cutoff.is_none());
        assert_eq!(fields(&world)[..4], [1., 2., 2., 1.].map(Some));
        assert_eq!(fields(&world)[5], Some(19.));
        direct.execute_ability("cast", ctx, "OnStart").unwrap();
        assert_eq!(world.task_count, direct.task_count);
        assert_eq!(world.random_events(), direct.random_events());
        assert_eq!(fields(&world), fields(&direct));
        for target in ["a", "b"] {
            assert_eq!(
                world.get_entity(target).unwrap().current_hp,
                direct.get_entity(target).unwrap().current_hp
            );
        }
    }
}

#[test]
fn strict_missing_references_report_the_call_site_before_running_the_tail() {
    let ctx = ExecutionContext::new("actor", "parent");
    let mut missing = actor();
    let error = missing
        .execute_ability("absent", ctx.clone(), "OnStart")
        .unwrap_err();
    assert!(
        error.contains("missing ConfigAbility \"absent\"") && error.contains("path=[]"),
        "{error}"
    );
    assert_eq!(missing.first_task_error(), Some(error.as_str()));
    for task in [
        json!({"$type":"RPG.GameCore.TriggerAbility", "AbilityName":"absent"}),
        json!({"$type":"RPG.GameCore.TriggerParallelAbility", "AbilityName":"absent", "TargetType":{"Alias":"Caster"}, "Delay":1}),
        json!({"$type":"RPG.GameCore.IncludeTaskListTemplate", "Name":"absent"}),
        json!({"$type":"RPG.GameCore.IncludeGlobalTaskListTemplate", "TemplateName":{"Value":"absent"}}),
    ] {
        let mut world = actor();
        world
            .bundle_mut()
            .load_ability_value("parent", &json!({"OnStart":[add(1,1),task,add(2,1)]}));
        let mut legacy = world.clone();
        legacy.strict_unknown_tasks = false;
        legacy
            .execute_ability("parent", ctx.clone(), "OnStart")
            .unwrap();
        assert_eq!(fields(&legacy)[..2], [Some(1.), Some(1.)]);
        let error = world
            .execute_resumable_ability("parent", ctx.clone(), "OnStart")
            .unwrap_err();
        assert!(
            error.contains("absent")
                && error.contains("ability=parent, caster=actor")
                && error.contains("path=[1]"),
            "{error}"
        );
        assert_eq!(world.first_task_error(), Some(error.as_str()));
        assert_eq!(fields(&world)[..2], [Some(1.), None]);
        finished(&world);
    }
    let mut world = actor();
    world
        .bundle_mut()
        .load_ability_value("empty", &json!({"OnStart":[]}));
    world
        .bundle_mut()
        .load_global_template_value("empty", &json!([]));
    world.bundle_mut().load_ability_value(
        "parent",
        &json!({"OnStart":[
            {"$type":"RPG.GameCore.TriggerAbility", "AbilityName":"present_Camera"},
            {"$type":"RPG.GameCore.TriggerAbility", "AbilityName":"empty"},
            {"$type":"RPG.GameCore.IncludeGlobalTaskListTemplate", "Name":"empty"}, add(1,1)
        ]}),
    );
    world.execute_ability("parent", ctx, "OnStart").unwrap();
    assert!(world.first_task_error().is_none());
    assert_eq!(fields(&world)[0], Some(1.));
}

#[test]
fn lethal_shared_hit_resumes_each_fallen_part_once_and_respects_hp_floors() {
    use crate::entity::DeathState;
    for target in ["body", "a"] {
        let mut w = actor();
        w.get_entity_mut("actor").unwrap().base_atk = 1000.;
        for (id, name) in [(2, "body"), (3, "a"), (4, "b"), (5, "locked"), (6, "protected")] {
            w.add_entity(Entity::new(EntityId(id), name, 80., 10., true));
            if name != "body" {
                w.hp_shared_groups.insert(name.into(), "body".into());
            }
        }
        w.hp_shared_no_sub_die.insert("protected".into());
        w.get_entity_mut("locked").unwrap().locked_hp_thresholds.insert("lock".into(), 1.);
        w.bundle_mut().load_global_modifier_value("watch", &json!({"_CallbackList":[
            {"Event":"OnTriggerLimbo","CallbackConfig":[add(1,1),draw(),add(2,1)]},
            {"Event":"OnListenCharacterLimbo","CallbackConfig":[add(3,1)]},
            {"Event":"OnListenCharacterDie","CallbackConfig":[add(4,1)]}
        ]}));
        w.grant_modifier_simple("actor", "actor", "watch").unwrap();
        w.bundle_mut().load_ability_value("hit", &json!({"OnStart":[
            {"$type":"RPG.GameCore.DamageByAttackProperty","TargetType":{"Alias":"AbilityTargetEntity"},
             "AttackProperty":{"DamagePercentage":1.0}},
            {"$type":"RPG.GameCore.SkillPerformFinish"}
        ]}));
        let mut ctx = ExecutionContext::new("actor", "hit");
        ctx.ability_target_ids.push(target.into());
        let mut direct = w.clone();
        direct.execute_ability("hit", ctx.clone(), "OnStart").unwrap();
        w.pause_random_configs(true).unwrap();
        let mut paused = w.execute_resumable_ability("hit", ctx, "OnStart").unwrap();
        for _ in 0..3 {
            let p = w.pending_random().unwrap();
            assert!(paused.as_ref().unwrap().valid_checkpoint(&p, &w.task_path));
            for name in ["body", "a", "b"] {
                assert_eq!(w.get_entity(name).unwrap().death_state(), DeathState::AttackLimbo);
            }
            w.resume_ability(&mut paused, &p.id, None).unwrap();
        }
        assert!(paused.is_none());
        assert_eq!(w.random_events(), direct.random_events());
        assert_eq!(w.damage_log.len(), 1);
        assert_eq!(fields(&w)[..4], [Some(3.); 4]);
        assert_eq!(fields(&w), fields(&direct));
        for name in ["body", "a", "b"] {
            let e = w.get_entity(name).unwrap();
            assert_eq!(e.death_state(), DeathState::Dead);
            assert!(e.listen_die_dispatched);
        }
        assert_eq!(w.get_entity("locked").unwrap().current_hp, 1.);
        assert_eq!(w.get_entity("protected").unwrap().current_hp, 0.001);
        assert!(w.pending_dying_entities.is_empty());
    }
}

#[test]
fn skill_finish_separates_limbo_attack_hooks_and_final_death() {
    use crate::entity::DeathState;
    for process_end in [false, true] {
        let mut w = actor();
        w.get_entity_mut("actor").unwrap().base_atk = 1000.;
        let mut enemy = Entity::new(EntityId(2), "mob", 80., 1., true);
        enemy.max_toughness = 10.;
        enemy.current_toughness = 10.;
        enemy.weaknesses.push("Fire".into());
        w.add_entity(enemy);
        w.bundle_mut().load_global_modifier_value("listener", &json!({"_CallbackList":[
            {"Event":"OnTriggerLimbo","CallbackConfig":[add(1,1),draw(),add(2,1)]},
            {"Event":"OnListenCharacterLimbo","CallbackConfig":[add(3,1)]},
            {"Event":"OnAfterAttack","CallbackConfig":[add(4,1)]},
            {"Event":"OnListenCharacterDie","CallbackConfig":[add(5,1)]},
            {"Event":"OnTriggerBreak","CallbackConfig":[add(6,1)]}
        ]}));
        w.grant_modifier_simple("actor","actor","listener").unwrap();
        w.bundle_mut().load_ability_value("first", &json!({"OnStart":[
            {"$type":"RPG.GameCore.DamageByAttackProperty","TargetType":{"Alias":"AllEnemy"},
             "AttackProperty":{"DamagePercentage":1.0}},
            {"$type":"RPG.GameCore.SkillPerformFinish","SkipAttackSettlement":true,"ProcessAttackEnd":process_end},
            {"$type":"RPG.GameCore.TriggerSkipDeadHandler"}
        ]}));
        w.bundle_mut().load_ability_value("last", &json!({"OnStart":[
            {"$type":"RPG.GameCore.DamageByAttackProperty","TargetType":{"Alias":"AbilityTargetEntity"},
             "AttackProperty":{"FormulaType":"ByBreakDamage","BreakDamagePercentage":1.0,
                "StanceValue":10.0,"DamageType":{"DamageType":"Fire"}}},
            {"$type":"RPG.GameCore.SkillPerformFinish"}
        ]}));
        w.pause_random_configs(true).unwrap();
        let mut paused = w.execute_resumable_ability("first",ExecutionContext::new("actor","first"),"OnStart").unwrap();
        let p = w.pending_random().unwrap();
        assert!(paused.as_ref().unwrap().valid_checkpoint(&p, &w.task_path));
        assert_eq!(w.get_entity("mob").unwrap().death_state(),DeathState::AttackLimbo);
        w.resume_ability(&mut paused,&p.id,None).unwrap();
        assert_eq!(fields(&w),[Some(1.),Some(1.),Some(1.),process_end.then_some(1.),None,None]);
        assert_eq!(w.pending_skip_dead_enemies.len(),1);
        let mut ctx = ExecutionContext::new("actor","last");
        ctx.ability_target_ids.push("mob".into());
        w.execute_ability("last",ctx,"OnStart").unwrap();
        w.settle_attack_boundary().unwrap();
        let mob = w.get_entity("mob").unwrap();
        assert_eq!(mob.death_state(),DeathState::Dead);
        assert!(mob.is_broken && mob.listen_die_dispatched);
        assert_eq!(fields(&w),[Some(1.),Some(1.),Some(1.),Some(1.),Some(1.),Some(1.)]);
        assert!(w.pending_skip_dead_enemies.is_empty());
    }
}

#[test]
fn after_attack_keeps_listener_and_death_tails_at_explicit_or_implicit_settlement() {
    for explicit in [false, true] {
        let mut world = actor();
        let attacker = world.get_entity_mut("actor").unwrap();
        attacker.base_atk = 1_000.;
        attacker.base_crit_rate = 0.;
        world.add_entity(Entity::new(EntityId(2), "victim", 100., 1., true));
        world
            .bundle_mut()
            .load_global_modifier_value("victim_mark", &json!({}));
        let mark = world
            .grant_modifier_simple("victim", "victim", "victim_mark")
            .unwrap()
            .unwrap();
        world.bundle_mut().load_global_modifier_value(
            "hook",
            &json!({"_CallbackList":[
                {"Event":"OnAfterAttack", "CallbackConfig":[add(1,1),
                  {"$type":"RPG.GameCore.RandomConfig", "OddsList":[1,1],
                   "TaskList":[add(2,1),{"$type":"BadAfterAttackTask"}]},
                  {"$type":"RPG.GameCore.RemoveSelfModifier"}]}
            ]}),
        );
        let hook = world
            .grant_modifier_simple("actor", "actor", "hook")
            .unwrap()
            .unwrap();
        world.bundle_mut().load_global_modifier_value(
            "tail",
            &json!({"_CallbackList":[
                {"Event":"OnAfterAttack", "CallbackConfig":[add(3,1)]},
                {"Event":"OnListenAfterAttack", "CallbackConfig":[add(4,1)]},
                {"Event":"OnListenAfterAttackEnd", "CallbackConfig":[add(5,1)]}
            ]}),
        );
        world
            .grant_modifier_simple("actor", "actor", "tail")
            .unwrap()
            .unwrap();
        let mut tasks = vec![
            local(19),
            json!({"$type":"RPG.GameCore.DamageByAttackProperty", "TargetType":{"Alias":"AllDarkTeam"},
            "AttackProperty":{"DamageProperty":"Attack","DamagePercentage":1.0}}),
        ];
        if explicit {
            tasks.push(json!({"$type":"RPG.GameCore.DamagePerformFinish"}));
        }
        tasks.push(copy_local(6));
        world
            .bundle_mut()
            .load_ability_value("cast", &json!({"OnStart":tasks}));
        world.pause_random_configs(true).unwrap();
        let mut paused = world
            .execute_resumable_ability("cast", ExecutionContext::new("actor", "cast"), "OnStart")
            .unwrap();
        let point = world.pending_random().unwrap();
        assert_eq!(world.attack_scope_depth, u32::from(explicit));
        assert!(world.in_after_attack);
        assert_eq!(world.settling_attack_targets, ["victim"]);
        assert_eq!(world.damage_log.len(), 1);
        assert_eq!(world.pending_dying_entities.len(), 1);
        assert_eq!(
            fields(&world),
            [Some(1.), None, None, None, None, (!explicit).then_some(19.)]
        );
        let mut failed = world.clone();
        let error = failed
            .resume_ability(&mut paused.clone(), &point.id, Some("1"))
            .unwrap_err();
        assert!(
            error.contains("BadAfterAttackTask") && error.contains("modifier=hook"),
            "{error}"
        );
        assert!(!failed.in_after_attack && failed.settling_attack_targets.is_empty());
        assert_eq!(fields(&failed), fields(&world));
        finished(&failed);
        world
            .resume_ability(&mut paused, &point.id, Some("0"))
            .unwrap();
        assert!(paused.is_none());
        assert!(!world.in_after_attack && world.settling_attack_targets.is_empty());
        assert_eq!(fields(&world), [1., 1., 1., 1., 1., 19.].map(Some));
        assert!(world.pending_dying_entities.is_empty());
        assert!(world.modifier_engine.get_modifier(mark).is_none());
        assert!(world.modifier_engine.get_modifier(hook).is_none());
        assert_eq!(world.damage_log.len(), 1);
        finished(&world);
    }
}

#[test]
#[ignore = "needs dde48a7 HSR_AXIS_DATA"]
fn silverwolf_480_wave_monster_resumes_the_original_listener_pass() {
    use crate::scheduler::InsertListener;
    use crate::vm::random::RandomKind;
    const SUCCESSION: &str = "_M_SilverWolf999_00_IsStackingSkill11Succession";
    let mut world = actor();
    let data = data_480("Config/ConfigAbility/Avatar/Avatar_SilverWolf999_00_Ability.json");
    world
        .bundle_mut()
        .load_global_modifier_value(SUCCESSION, &data["GlobalModifiers"][SUCCESSION]);
    // OnStack has no enemy to select until the next wave spawns.
    let uid = world
        .grant_modifier_simple("actor", "actor", SUCCESSION)
        .unwrap()
        .unwrap();
    world.bundle_mut().load_global_modifier_value(
        "watch",
        &json!({"_CallbackList":[
            {"Event":"OnWaveMonster", "Priority":-1, "CallbackConfig":[add(1,1)]},
            {"Event":"OnWaveMonster", "Priority":1, "CallbackConfig":[add(2,1)]}
        ]}),
    );
    world
        .grant_modifier_simple("actor", "actor", "watch")
        .unwrap()
        .unwrap();
    world.current_wave = 2;
    for (id, name) in [(2, "a"), (3, "b")] {
        world.add_entity(Entity::new(EntityId(id), name, 100., 1000., true));
    }
    let mut direct = world.clone();
    let mut ctx = ExecutionContext::new("__LEVEL__", "");
    direct
        .dispatch_event("OnWaveMonster", None, &mut ctx.clone())
        .unwrap();
    world.pause_retargets(true).unwrap();
    let mut paused = world.dispatch_resumable_event("OnWaveMonster", None, &mut ctx).unwrap();
    let point = world.pending_random().unwrap();
    assert_eq!(
        (point.id.kind, point.id.wave, point.cursor),
        (RandomKind::Retarget, 2, 0)
    );
    assert_eq!(point.id.path, [0, 0]);
    assert_eq!(fields(&world)[..2], [Some(1.), None]);
    assert!(world.modifier_engine.get_modifier(uid).is_some());
    assert!(world.scheduled_payloads.is_empty());
    assert!(world.dispatch_resumable_event("OnWaveMonster", None, &mut ctx).is_err());
    world.resume_ability(&mut paused, &point.id, None).unwrap();
    assert!(paused.is_none() && world.pending_random().is_none());
    assert_eq!(world.task_depth, 0);
    assert!(world.task_path.is_empty());
    assert_eq!(fields(&world)[..2], [Some(1.), Some(1.)]);
    assert!(world.modifier_engine.get_modifier(uid).is_none());
    assert_eq!(world.random_events(), direct.random_events());
    assert_eq!(world.task_count, direct.task_count);
    assert_eq!(world.scheduled_payloads.len(), 1);
    let ScheduledPayload::InsertAction { source, .. } =
        world.scheduled_payloads.values().next().unwrap()
    else {
        panic!("missing wave insert")
    };
    assert_eq!(source.site.modifier.as_deref(), Some(SUCCESSION));
    assert_eq!(source.site.callback, Some(InsertListener::Callback(5)));
    assert_eq!(source.site.path, [0, 0, 0]);
}

#[test]
fn enter_battle_resumes_the_remaining_callbacks_without_restarting_entry() {
    let mut world = actor();
    world.bundle_mut().load_global_modifier_value(
        "watch",
        &json!({"_CallbackList":[
            {"Event":"OnEnterBattle", "Priority":-1, "CallbackConfig":[add(1,1),draw(),add(2,1)]},
            {"Event":"OnEnterBattle", "Priority":1, "CallbackConfig":[add(3,1),draw(),add(4,1)]}
        ]}),
    );
    world.grant_modifier_simple("actor", "actor", "watch").unwrap().unwrap();
    let mut direct = world.clone();
    let mut ctx = ExecutionContext::new("__LEVEL__", "");
    direct.dispatch_event("OnEnterBattle", None, &mut ctx.clone()).unwrap();
    world.pause_random_configs(true).unwrap();
    let mut paused = world.dispatch_resumable_event("OnEnterBattle", None, &mut ctx).unwrap();
    for cursor in 0..2 {
        let point = world.pending_random().unwrap();
        assert_eq!(point.cursor, cursor);
        assert_eq!(fields(&world)[..4], [Some(1.), (cursor == 1).then_some(1.), (cursor == 1).then_some(1.), None]);
        assert!(world.dispatch_resumable_event("OnEnterBattle", None, &mut ctx).is_err());
        world.resume_ability(&mut paused, &point.id, None).unwrap();
    }
    assert!(paused.is_none() && world.pending_random().is_none());
    assert_eq!(fields(&world)[..4], [Some(1.); 4]);
    assert_eq!(world.random_events(), direct.random_events());
    assert_eq!(world.task_count, direct.task_count);
    assert_eq!(world.task_depth, 0);
    assert!(world.task_path.is_empty());
}

#[test]
fn random_chance_resumes_the_chosen_branch_and_never_rechecks_bp() {
    let mut world = actor();
    let pred = json!({"$type":"RPG.GameCore.ByRandomChance", "Chance":0.25, "Inverse":true});
    world.bundle_mut().load_global_modifier_value(
        "watch",
        &json!({"_CallbackList":[
            {"Event":"OnListenBpChange", "CallbackConfig":[add(1,1),
                {"$type":"RPG.GameCore.PredicateTaskList", "Predicate":pred,
                 "SuccessTaskList":[add(2,1)],"FailedTaskList":[add(3,1)]},add(4,1)]}
        ]}),
    );
    world
        .grant_modifier_simple("actor", "actor", "watch")
        .unwrap()
        .unwrap();
    world.bundle_mut().load_ability_value(
        "spend",
        &json!({"OnStart":[local(19),
        {"$type":"RPG.GameCore.ModifyTeamBoostPoint","AddValue":-1},copy_local(5)]}),
    );
    let ctx = ExecutionContext::new("actor", "spend");
    let mut direct = world.clone();
    world.pause_random_chances(true).unwrap();
    let mut paused = world
        .execute_resumable_ability("spend", ctx.clone(), "OnStart")
        .unwrap();
    let point = world.pending_random().unwrap();
    assert_eq!(point.id.kind, crate::vm::random::RandomKind::ByRandomChance);
    assert_eq!(point.id.path, [1, 1]);
    assert_eq!(point.candidates[0].probability, 0.25);
    assert_eq!(world.sp.current_sp, 2);
    assert_eq!(fields(&world), [Some(1.), None, None, None, None, None]);
    for (choice, success, failed) in [("true", None, Some(1.)), ("false", Some(1.), None)] {
        let mut branch = world.clone();
        branch
            .resume_ability(&mut paused.clone(), &point.id, Some(choice))
            .unwrap();
        assert_eq!(branch.sp.current_sp, 2);
        assert_eq!(
            fields(&branch),
            [Some(1.), success, failed, Some(1.), Some(19.), None]
        );
        finished(&branch);
    }
    world.resume_ability(&mut paused, &point.id, None).unwrap();
    direct.execute_ability("spend", ctx, "OnStart").unwrap();
    assert_eq!(world.random_events(), direct.random_events());
    assert_eq!(fields(&world), fields(&direct));
    assert_eq!(world.task_count, direct.task_count);
}

#[test]
#[ignore = "needs dde48a7 HSR_AXIS_DATA"]
fn silverwolf_480_bp_listener_reduces_the_next_item_chance_only_on_success() {
    use crate::vm::random::RandomKind;
    let mut world = avatar_480("SilverWolf999");
    bind_e2_dynamics(&mut world, 1506, "SilverWolf999");
    world.add_entity(Entity::new(EntityId(3), "spender", 100., 1000., false));
    let stage = data_480("Config/ConfigAbility/BattleEvent/StageAbility_Elation.json");
    let echo = "MBattleEvent_Elation_ElationEchoPointBuff";
    world
        .bundle_mut()
        .load_global_modifier_value(echo, &stage["GlobalModifiers"][echo]);
    world
        .grant_modifier_simple("actor", "actor", echo)
        .unwrap()
        .unwrap();
    // Real passive and Ultra setup tasks; the listener reads the live ally payment, not a guessed rate.
    let passive = "Avatar_SilverWolf999_00_PassiveSkill01";
    let ultra = "Avatar_SilverWolf999_00_Skill03_Phase02";
    for (name, i) in [(passive, 1), (ultra, 3)] {
        let task = world.bundle.abilities[name].on_start[i].clone();
        world
            .execute_task(&task, &mut ExecutionContext::new("actor", name))
            .unwrap();
    }
    let chance = |w: &BattleWorld| {
        w.entity_dynamics
            .get_str("actor", dotnet_hash("TriggerItemChance"))
            .unwrap()
    };
    let queued = |w: &BattleWorld| {
        w.scheduler
            .staging_intents
            .iter()
            .filter(|a| a.name == "Avatar_SilverWolf999_00_Item_Insert")
            .count()
    };
    assert_eq!(chance(&world), 1.);
    let mut direct = world.clone();
    world.pause_random_chances(true).unwrap();
    assert!(world
        .dispatch_resumable_bp_change("spender", 0, 0)
        .unwrap()
        .is_none());
    let mut paused = world
        .dispatch_resumable_bp_change("spender", -3, -3)
        .unwrap();
    let point = world.pending_random().unwrap();
    assert_eq!(point.id.kind, RandomKind::ByRandomChance);
    assert_eq!(point.id.actor, "actor");
    assert_eq!(point.id.target.as_deref(), Some("spender"));
    assert_eq!(point.id.ability, ultra);
    assert_eq!(point.cursor, 0);
    assert_eq!(point.candidates[0].probability, 0.2);
    assert_eq!((queued(&world), chance(&world)), (1, 0.2));
    assert!(world
        .dispatch_resumable_bp_change("spender", -1, -1)
        .is_err());
    for (choice, n, p) in [("false", 1, 0.2), ("true", 2, 0.2 * 0.2)] {
        let mut branch = world.clone();
        let mut saved = paused.clone();
        branch
            .resume_ability(&mut saved, &point.id, Some(choice))
            .unwrap();
        let second = branch.pending_random().unwrap();
        assert_eq!(second.cursor, 1);
        assert_eq!(second.candidates[0].probability, p);
        assert_eq!((queued(&branch), chance(&branch)), (n, p));
        branch
            .resume_ability(&mut saved, &second.id, Some("false"))
            .unwrap();
        assert!(saved.is_none());
        assert_eq!(branch.random_cursor(), 2);
        assert_eq!(branch.task_depth, 0);
    }
    while let Some(p) = world.pending_random() {
        world.resume_ability(&mut paused, &p.id, None).unwrap();
    }
    direct.dispatch_listen_bp_change("spender", -3, -3).unwrap();
    assert_eq!(world.random_events(), direct.random_events());
    assert_eq!(world.task_count, direct.task_count);
    assert_eq!(
        (queued(&world), chance(&world)),
        (queued(&direct), chance(&direct))
    );
}

#[test]
fn retarget_preserves_remaining_targets_and_flushes_the_ready_batch_once() {
    let mut world = actor();
    for (id, name) in [(2, "a"), (3, "b")] {
        world.add_entity(Entity::new(EntityId(id), name, 100., 1000., true));
    }
    let body = json!({"$type":"RPG.GameCore.Retarget", "TargetType":{"Alias":"AllEnemy"}, "TaskList":[
        {"$type":"RPG.GameCore.ModifyActionDelay", "TargetType":{"Alias":"ParamEntity"},"AddNormalizedValue":-1},
        {"$type":"RPG.GameCore.RandomConfig", "OddsList":[1,1],
         "TaskList":[add(1,1),{"$type":"BadTargetTask"}]},
        {"$type":"RPG.GameCore.SetDynamicValue", "ContextScope":"TargetEntity", "TargetType":{"Alias":"ParamEntity"},
         "DynamicKey":{"Hash":2}, "Value":1}
    ]});
    world
        .bundle_mut()
        .load_ability_value("batch", &json!({"OnStart":[body,add(3,1)]}));
    world.pause_random_configs(true).unwrap();
    let mut paused = world
        .execute_resumable_ability("batch", ExecutionContext::new("actor", "batch"), "OnStart")
        .unwrap();
    for (i, name) in ["a", "b"].into_iter().enumerate() {
        let point = world.pending_random().unwrap();
        assert_eq!(point.id.target.as_deref(), Some(name));
        assert_eq!(point.cursor, i as u64);
        assert!(world.in_retarget_ready_batch);
        assert!(world.ready_queue.is_empty());
        assert_eq!(world.retarget_deferred_ready.len(), i + 1);
        let mut failed = world.clone();
        let error = failed
            .resume_ability(&mut paused.clone(), &point.id, Some("1"))
            .unwrap_err();
        assert!(error.contains("BadTargetTask"));
        assert!(!failed.in_retarget_ready_batch && failed.retarget_deferred_ready.is_empty());
        assert_eq!(failed.ready_queue.len(), i + 1);
        assert_eq!(fields(&failed)[2], None);
        finished(&failed);
        world
            .resume_ability(&mut paused, &point.id, Some("0"))
            .unwrap();
        assert_eq!(world.entity_dynamics.get_str(name, 2), Some(1.));
    }
    assert_eq!(world.ready_queue, ["a", "b"]);
    assert!(!world.in_retarget_ready_batch && world.retarget_deferred_ready.is_empty());
    assert_eq!(fields(&world)[..3], [Some(2.), None, Some(1.)]);
    finished(&world);
}

#[test]
fn loop_target_list_resumes_in_order_with_isolated_locals_and_no_ready_batch() {
    let mut world = actor();
    for (id, name) in [(2, "a"), (3, "b")] {
        world.add_entity(Entity::new(EntityId(id), name, 100., 1000., true));
    }
    let mut before = copy_local(2);
    before["TargetType"] = json!({"Alias":"AbilityTargetEntity"});
    let body = json!({"$type":"RPG.GameCore.LoopTargetList", "TaskList":[
        {"$type":"RPG.GameCore.GoNextTargetInList"}, before, add(1,1),local(4),draw(),
        {"$type":"RPG.GameCore.SetDynamicValue", "ContextScope":"TargetEntity", "TargetType":{"Alias":"ParamEntity"},
          "DynamicKey":{"Hash":3},"Value":1}
    ]});
    world
        .bundle_mut()
        .load_ability_value("visit", &json!({"OnStart":[local(19),body,copy_local(4)]}));
    let mut ctx = ExecutionContext::new("actor", "visit");
    ctx.ability_target_ids = vec!["b".into(), "a".into()];
    let mut direct = world.clone();
    direct
        .execute_ability("visit", ctx.clone(), "OnStart")
        .unwrap();
    world.pause_random_configs(true).unwrap();
    let mut paused = world
        .execute_resumable_ability("visit", ctx, "OnStart")
        .unwrap();
    for (i, name) in ["b", "a"].into_iter().enumerate() {
        let point = world.pending_random().unwrap();
        assert_eq!(point.id.target.as_deref(), Some(name));
        assert_eq!(world.entity_dynamics.get_str(name, 2), Some(19.));
        assert_eq!(world.entity_dynamics.get_str(name, 3), None);
        assert_eq!(fields(&world)[0], Some((i + 1) as f64));
        assert!(!world.in_retarget_ready_batch);
        world.resume_ability(&mut paused, &point.id, None).unwrap();
        assert_eq!(world.entity_dynamics.get_str(name, 3), Some(1.));
    }
    assert_eq!(fields(&world)[3], Some(19.));
    assert_eq!(world.task_count, direct.task_count);
    assert_eq!(world.random_events(), direct.random_events());
    finished(&world);
}

#[test]
fn monster_pool_draw_preserves_filter_order_duplicate_slots_and_checkpoint() {
    let mut world = actor();
    world.bundle_mut().monster_random_pools.insert(1, json!({
        "RandomPoolID":1, "ElitePool":[70], "MinionPool":[41, 42]
    }));
    let task = json!({"$type":"RPG.GameCore.RandomSelectMonsterIDFromPool",
        "RandomPoolID":1, "PoolFilter":["Minion","Elite","Minion"], "MonsterIDKey":"chosen"});
    world.bundle_mut().load_ability_value("roll", &json!({"OnStart":[add(1,1),task,add(2,1)]}));
    let ctx = ExecutionContext::new("actor", "roll");
    let key = dotnet_hash("chosen");
    let mut direct = world.clone();
    direct.execute_ability("roll", ctx.clone(), "OnStart").unwrap();
    world.pause_random_configs(true).unwrap();
    let paused = world.execute_resumable_ability("roll", ctx, "OnStart").unwrap();
    let point = world.pending_random().unwrap();
    assert_eq!(world.entity_dynamics.get_str("actor", key), None);
    assert_eq!(fields(&world)[..2], [Some(1.), None]);
    assert_eq!(point.candidates.iter().map(|c| c.value.as_str()).collect::<Vec<_>>(),
        ["0:41","1:42","2:70","3:41","4:42"]);
    assert!(point.candidates.iter().all(|c| c.probability == 0.2));
    assert!(paused.as_ref().unwrap().valid_checkpoint(&point, &world.task_path));
    let mut bytes = Vec::new();
    ciborium::into_writer(&paused, &mut bytes).unwrap();
    for choice in [Some("2:70"), Some("4:42"), None] {
        let mut branch = world.clone();
        let mut frame = ciborium::from_reader(bytes.as_slice()).unwrap();
        branch.resume_ability(&mut frame, &point.id, choice).unwrap();
        let selected = branch.entity_dynamics.get_str("actor", key);
        if let Some(value) = choice {
            assert_eq!(selected, Some(if value == "2:70" { 70. } else { 42. }));
        } else {
            assert_eq!(selected, direct.entity_dynamics.get_str("actor", key));
            assert_eq!(branch.random_events(), direct.random_events());
        }
        assert_eq!(fields(&branch)[..2], [Some(1.), Some(1.)]);
        assert_eq!(branch.random_cursor(), 1);
        assert_eq!(branch.task_count, direct.task_count);
        finished(&branch);
    }
}

#[test]
fn modifier_chance_retains_prepared_values_and_each_target_runs_its_tail_once() {
    use crate::vm::random::RandomKind;
    let mut world = actor();
    for (id, name) in [(2, "a"), (3, "b")] {
        let mut target = Entity::new(EntityId(id), name, 100., 1000., true);
        target.base_effect_res = if id == 2 { 0.1 } else { 0.5 };
        world.add_entity(target);
    }
    world.bundle_mut().load_global_modifier_value(
        "poison",
        &json!({"StatusType":"Debuff", "BehaviorFlagList":["STAT_DOT"]}),
    );
    world.entity_dynamics.insert_str("actor", 55, 0.5);
    world.entity_dynamics.insert_str("actor", 56, 3.);
    let dynamic = |key| json!({"IsDynamic":true, "PostfixExpr":{"OpCodes":"AQAR", "FixedValues":[], "DynamicHashes":[key]}});
    let task = json!({"$type":"RPG.GameCore.AddModifier", "TargetType":{"Alias":"AllEnemy"},
        "ModifierName":"poison", "Chance":dynamic(55), "LifeTime":dynamic(56), "DynamicValues":{"88":dynamic(56)},
        "SuccessTaskList":[add(2,1),add(55,1),add(56,1)],
        "FailTaskList":[add(3,1),add(55,1),add(56,1)]});
    world
        .bundle_mut()
        .load_ability_value("visit", &json!({"OnStart":[add(1,1),task,add(4,1)]}));
    let ctx = ExecutionContext::new("actor", "visit");
    let mut direct = world.clone();
    direct
        .execute_ability("visit", ctx.clone(), "OnStart")
        .unwrap();
    world.pause_modifier_chances(true).unwrap();
    let mut paused = world
        .execute_resumable_ability("visit", ctx, "OnStart")
        .unwrap();
    let first = world.pending_random().unwrap();
    assert_eq!(first.id.kind, RandomKind::ModifierChance);
    assert_eq!(first.id.target.as_deref(), Some("a"));
    assert_eq!(first.candidates[0].probability, 0.45);
    assert_eq!(fields(&world)[..4], [Some(1.), None, None, None]);
    let prefix = world.task_count;
    assert!(world
        .resume_ability(&mut paused, &first.id, Some("bogus"))
        .is_err());
    assert_eq!(world.task_count, prefix);
    for (choice, index) in [("true", 1), ("false", 2)] {
        let mut branch = world.clone();
        let mut frame = paused.clone();
        branch
            .resume_ability(&mut frame, &first.id, Some(choice))
            .unwrap();
        let second = branch.pending_random().unwrap();
        assert_eq!(second.id.target.as_deref(), Some("b"));
        assert_eq!(second.cursor, 1);
        assert_eq!(second.candidates[0].probability, 0.25);
        assert_eq!(branch.entity_dynamics.get_str("actor", 55), Some(1.5));
        assert_eq!(fields(&branch)[index], Some(1.));
        assert_eq!(fields(&branch)[3], None);
        assert_eq!(
            branch.modifier_engine.has_modifier("a", "poison", None),
            choice == "true"
        );
        branch
            .resume_ability(&mut frame, &second.id, Some("true"))
            .unwrap();
        let uid = branch
            .modifier_engine
            .get_owner_modifier_uids("b", Some("poison"))[0];
        let applied = branch.modifier_engine.get_modifier(uid).unwrap();
        assert_eq!(applied.dynamic_values[&88], 3.);
        assert_eq!(applied.life_time, Some(3.));
        assert_eq!(branch.entity_dynamics.get_str("actor", 56), Some(5.));
        assert_eq!(fields(&branch)[3], Some(1.));
        assert!(frame.is_none());
        finished(&branch);
    }
    assert_eq!(world.pending_random(), Some(first));
    while let Some(p) = world.pending_random() {
        world.resume_ability(&mut paused, &p.id, None).unwrap();
    }
    assert_eq!(world.random_events(), direct.random_events());
    assert_eq!(world.task_count, direct.task_count);
    assert_eq!(fields(&world), fields(&direct));
    finished(&world);
}

#[test]
fn projectile_resumes_only_the_remaining_hit_and_finish_callbacks() {
    let mut world = actor();
    let shot = json!({"$type":"RPG.GameCore.FireProjectile", "OnProjectileHit":[add(1,1),draw()],
      "OnHit":[copy_local(2)], "ProjectileOnHitList":[{"OnProjectileHit":[add(3,1),draw()],"OnHit":[copy_local(4)]}],
      "OnProjectileLifetimeFinish":[add(5,1)]});
    world
        .bundle_mut()
        .load_ability_value("shot", &json!({"OnStart":[shot,add(6,1)]}));
    world.pause_random_configs(true).unwrap();
    let mut paused = world
        .execute_resumable_ability("shot", ExecutionContext::new("actor", "shot"), "OnStart")
        .unwrap();
    let first = world.pending_random().unwrap();
    assert_eq!(fields(&world), [Some(1.), None, None, None, None, None]);
    world
        .resume_ability(&mut paused, &first.id, Some("0"))
        .unwrap();
    let second = world.pending_random().unwrap();
    assert_eq!(
        fields(&world),
        [Some(1.), Some(4.), Some(1.), None, None, None]
    );
    world
        .resume_ability(&mut paused, &second.id, Some("1"))
        .unwrap();
    assert_eq!(fields(&world), [1., 4., 1., 7., 1., 1.].map(Some));
    finished(&world);
}

#[test]
fn multi_entry_triggers_and_timed_parallel_branches_resume_exactly_once() {
    for (kind, timed) in [("TriggerAbility", false), ("TriggerParallelAbility", false), ("TriggerParallelAbility", true)] {
        let mut world = actor();
        world.add_entity(Entity::new(EntityId(2), "friend", 90., 1000., false));
        let choice = json!({"$type":"RPG.GameCore.ByRandomChance", "Chance":0.6});
        let mut tasks = vec![add(1,1),draw(),add(2,1)];
        if timed {
            tasks.push(json!({"$type":"RPG.GameCore.PredicateTaskList", "Predicate":choice,
                "SuccessTaskList":[{"$type":"RPG.GameCore.WaitParallelTimeStamp", "WaitTime":2.0}, draw()],
                "FailedTaskList":[draw()]}));
        }
        tasks.push(add(3,1));
        world.bundle_mut().load_ability_value("first", &json!({"OnAdd":[draw()], "OnStart":tasks}));
        world.bundle_mut().load_ability_value("last", &json!({"OnStart":[draw(),add(4,1)]}));
        let shuffle = json!({"$type":"RPG.GameCore.TargetSequence", "Sequence":[
            {"Alias":"AllLightTeam"},{"$type":"RPG.GameCore.TargetShuffle"}
        ]});
        world.bundle_mut().load_ability_value("root", &json!({"OnStart":[local(19),
            {"$type":format!("RPG.GameCore.{kind}"), "ParallelAbilityList":[
                {"AbilityName":"first", "TargetType":shuffle, "AbilityInherentTargetType":shuffle},
                {"AbilityName":"last", "TargetType":{"Alias":"Caster"}, "AbilityInherentTargetType":shuffle, "Delay":if timed {1.0} else {0.0}}
            ]},
            {"$type":"RPG.GameCore.PerformDelayExecute", "TargetType":{"Alias":"AllLightTeam"}, "PerformTaskList":[draw(),add(5,1)]},
            copy_local(6)
        ]}));
        let ctx = ExecutionContext::new("actor", "root");
        let mut direct = world.clone();
        direct.execute_ability("root", ctx.clone(), "OnStart").unwrap();
        world.pause_retargets(true).unwrap();
        world.pause_random_configs(true).unwrap();
        world.pause_random_chances(true).unwrap();
        let mut paused = world.execute_resumable_ability("root", ctx, "OnStart").unwrap();
        let count = if timed { 14 } else { 10 };
        for cursor in 0..count {
            let point = world.pending_random().unwrap();
            assert_eq!(point.cursor, cursor);
            let mut fork = world.clone();
            let mut copy = paused.clone();
            let mut wrong = point.id.clone();
            wrong.occurrence += 1;
            assert!(fork.resume_ability(&mut copy, &wrong, None).is_err());
            assert_eq!(fork.pending_random(), Some(point.clone()));
            fork.resume_ability(&mut copy, &point.id, Some(&point.candidates[0].value)).unwrap();
            assert_eq!(world.random_cursor(), cursor);
            world.resume_ability(&mut paused, &point.id, None).unwrap();
        }
        assert!(paused.is_none());
        assert_eq!(fields(&world), [1., 1., 1., 1., 2., 19.].map(Some));
        for k in 1..=3 { assert_eq!(world.entity_dynamics.get_str("friend", k), Some(1.)); }
        assert_eq!(world.task_count, direct.task_count);
        assert_eq!(world.random_events(), direct.random_events());
        finished(&world);
    }
}

#[test]
fn condition_consumers_keep_short_circuits_counts_and_loop_offsets() {
    let mut world = actor();
    world.add_entity(Entity::new(EntityId(2), "friend", 90., 1000., false));
    let chance = json!({"$type":"RPG.GameCore.ByRandomChance", "Chance":0.5});
    world.bundle_mut().load_ability_value("cast", &json!({"OnStart":[
        {"$type":"RPG.GameCore.PredicateTaskList", "Predicate":{
          "$type":"RPG.GameCore.ByAnd", "PredicateList":[
            {"$type":"RPG.GameCore.ByNot", "Inverse":true, "Predicate":chance},
            {"$type":"RPG.GameCore.ByAny", "PredicateList":[chance,chance]},
            {"$type":"RPG.GameCore.ByCompareCharacterNumber", "TargetType":{"Alias":"AllLightTeam"},
             "Number":1,"Predicate":chance}
          ]}, "SuccessTaskList":[add(1,1)], "FailedTaskList":[add(2,1)]},
        {"$type":"RPG.GameCore.SwitchCase", "TaskList":[
            {"Predicate":chance, "SuccessTaskList":[add(3,1)]},
            {"Predicate":chance, "SuccessTaskList":[add(4,1)]}
        ]},
        {"$type":"RPG.GameCore.ConditionLoopExecuteTaskList", "MaxLoopCount":3, "Predicate":chance,
          "TaskList":[draw(), add(5,1)]}, add(6,1)
    ]}));
    let ctx = ExecutionContext::new("actor", "cast");
    world.set_random_script(vec![0.1,0.2,0.1,0.8,0.9,0.4,0.1,0.3,0.9]).unwrap();
    let mut direct = world.clone();
    direct.execute_ability("cast", ctx.clone(), "OnStart").unwrap();
    world.pause_random_configs(true).unwrap();
    world.pause_random_chances(true).unwrap();
    let mut paused = world.execute_resumable_ability("cast", ctx, "OnStart").unwrap();
    for cursor in 0..9 {
        let point = world.pending_random().unwrap();
        assert_eq!(point.cursor, cursor);
        assert_eq!(point.id.target.as_deref(), match cursor {2 => Some("actor"), 3 => Some("friend"), _ => None});
        world.resume_ability(&mut paused, &point.id, None).unwrap();
    }
    assert!(paused.is_none());
    assert_eq!(fields(&world), [Some(1.), None, None, Some(1.), Some(1.), Some(1.)]);
    assert_eq!(world.task_count, direct.task_count);
    assert_eq!(world.random_events(), direct.random_events());
    world.finish_random_controls().unwrap();
    finished(&world);
}

fn damage_summary(world: &BattleWorld) -> Vec<(&str, f64, bool)> {
    world
        .damage_log
        .iter()
        .map(|r| (r.target_id.as_str(), r.breakdown.final_damage, r.breakdown.is_crit))
        .collect()
}

#[test]
fn death_listener_cases_resume_each_event_from_cbor_checkpoint() {
    use crate::entity::DeathState;
    use crate::vm::random::RandomKind;

    for event in [
        "OnBeforeDying",
        "OnListenCharacterDie",
        "OnDestroy",
        "OnListenModifierRemove",
    ] {
        let mut world = actor();
        world.get_entity_mut("actor").unwrap().base_atk = 1000.;
        world.add_entity(Entity::new(EntityId(2), "victim", 100., 1., true));
        world.bundle_mut().load_global_modifier_value(
            "marker",
            &json!({"_CallbackList":[{"Event":event,"CallbackConfig":[add(1,1),draw(),add(2,1)]}]}),
        );
        world.bundle_mut().load_global_modifier_value("removed", &json!({}));
        let owner = if matches!(event, "OnBeforeDying" | "OnDestroy") { "victim" } else { "actor" };
        let marker = world.grant_modifier_simple(owner, owner, "marker").unwrap().unwrap();
        let removed = world.grant_modifier_simple("victim", "victim", "removed").unwrap().unwrap();
        world.bundle_mut().load_ability_value(
            "hit",
            &json!({"OnStart":[
                {"$type":"RPG.GameCore.DamageByAttackProperty",
                 "TargetType":{"Alias":"AbilityTargetEntity"},
                 "AttackProperty":{"DamagePercentage":1.0}},
                {"$type":"RPG.GameCore.SkillPerformFinish"}
            ]}),
        );
        let mut ctx = ExecutionContext::new("actor", "hit");
        ctx.ability_target_ids.push("victim".into());
        let mut direct = world.clone();
        direct.execute_ability("hit", ctx.clone(), "OnStart").unwrap();

        world.pause_random_configs(true).unwrap();
        let mut paused = world.execute_resumable_ability("hit", ctx, "OnStart").unwrap();
        let mut stops = 0usize;
        while let Some(point) = world.pending_random() {
            stops += 1;
            assert_eq!(point.id.kind, RandomKind::RandomConfig, "{event}");
            assert!(paused.as_ref().unwrap().valid_checkpoint(&point, &world.task_path), "{event}");
            assert_eq!(world.entity_dynamics.get_str(owner, 1), Some(1.), "{event}");
            assert_eq!(world.entity_dynamics.get_str(owner, 2), None, "{event}");
            assert!(world.modifier_engine.get_modifier(marker).is_some(), "{event}: marker visible");
            assert_eq!(
                world.modifier_engine.get_modifier(removed).is_some(),
                event != "OnListenModifierRemove",
                "{event}: removed visibility",
            );
            let mut bytes = Vec::new();
            ciborium::into_writer(&paused, &mut bytes).unwrap();
            paused = ciborium::from_reader(bytes.as_slice()).unwrap();
            world.resume_ability(&mut paused, &point.id, None).unwrap();
        }
        assert_eq!(stops, 1, "{event}");
        assert!(paused.is_none(), "{event}");
        assert_eq!(world.entity_dynamics.get_str(owner, 1), Some(1.), "{event}");
        assert_eq!(world.entity_dynamics.get_str(owner, 2), Some(1.), "{event}");
        assert_eq!(world.entity_dynamics.get_str(owner, 1), direct.entity_dynamics.get_str(owner, 1), "{event}");
        assert_eq!(world.entity_dynamics.get_str(owner, 2), direct.entity_dynamics.get_str(owner, 2), "{event}");
        assert!(world.modifier_engine.get_modifier(removed).is_none(), "{event}");
        assert_eq!(world.modifier_engine.get_modifier(marker).is_some(), owner == "actor", "{event}");
        assert_eq!(damage_summary(&world).len(), 1, "{event}");
        assert_eq!(damage_summary(&world), damage_summary(&direct), "{event}");
        assert_eq!(world.random_events(), direct.random_events(), "{event}");
        assert_eq!(world.task_count, direct.task_count, "{event}");
        let victim = world.get_entity("victim").unwrap();
        assert_eq!((victim.death_state(), victim.current_hp, victim.listen_die_dispatched), (DeathState::Dead, 0., true), "{event}");
        assert!(world.pending_dying_entities.is_empty(), "{event}");
        finished(&world);
    }
}

#[test]
fn simultaneous_lethal_hit_resumes_death_destroy_and_remove_listeners_without_duplicates() {
    use crate::entity::DeathState;
    use crate::vm::random::RandomKind;

    let mut world = actor();
    world.get_entity_mut("actor").unwrap().base_atk = 1000.;
    for (id, name) in [(2, "a"), (3, "b")] {
        world.add_entity(Entity::new(EntityId(id), name, 100., 1., true));
    }
    world.bundle_mut().load_global_modifier_value(
        "dying",
        &json!({"_CallbackList":[{"Event":"OnBeforeDying","CallbackConfig":[add(1,1),draw(),add(5,1)]}]}),
    );
    world.bundle_mut().load_global_modifier_value(
        "fragile",
        &json!({"_CallbackList":[{"Event":"OnDestroy","CallbackConfig":[add(3,1),draw(),add(5,1)]}]}),
    );
    world.bundle_mut().load_global_modifier_value(
        "watch",
        &json!({"_CallbackList":[
            {"Event":"OnListenCharacterDie","CallbackConfig":[add(2,1),draw(),add(5,1)]},
            {"Event":"OnListenModifierRemove","CallbackConfig":[add(4,1),draw(),add(5,1)]}
        ]}),
    );
    let watch = world.grant_modifier_simple("actor", "actor", "watch").unwrap().unwrap();
    let a_dying = world.grant_modifier_simple("a", "actor", "dying").unwrap().unwrap();
    let a_fragile = world.grant_modifier_simple("a", "actor", "fragile").unwrap().unwrap();
    let b_dying = world.grant_modifier_simple("b", "actor", "dying").unwrap().unwrap();
    let b_fragile = world.grant_modifier_simple("b", "actor", "fragile").unwrap().unwrap();
    world.bundle_mut().load_ability_value(
        "sweep",
        &json!({"OnStart":[
            local(19),
            {"$type":"RPG.GameCore.DamageByAttackProperty",
             "TargetType":{"Alias":"AllDarkTeam"},
             "AttackProperty":{"DamagePercentage":1.0}},
            {"$type":"RPG.GameCore.SkillPerformFinish"},
            copy_local(6)
        ]}),
    );
    let ctx = ExecutionContext::new("actor", "sweep");
    let mut direct = world.clone();
    direct.execute_ability("sweep", ctx.clone(), "OnStart").unwrap();

    world.pause_random_configs(true).unwrap();
    let mut paused = world.execute_resumable_ability("sweep", ctx, "OnStart").unwrap();
    let tracked = [a_dying, a_fragile, b_dying, b_fragile];
    let mut stops = 0usize;
    while let Some(point) = world.pending_random() {
        assert_eq!(point.id.kind, RandomKind::RandomConfig, "pause {stops}");
        assert!(paused.as_ref().unwrap().valid_checkpoint(&point, &world.task_path), "pause {stops}");
        assert_eq!(world.damage_log.len(), 2, "pause {stops}: no duplicate hits");
        assert!(fields(&world)[5].is_none(), "pause {stops}: tail must wait");
        let present = tracked.map(|uid| world.modifier_engine.get_modifier(uid).is_some());
        let expected = match stops {
            0..=3 => [true, true, true, true],
            4 | 5 => [false, true, true, true],
            6 => [false, false, true, true],
            7 | 8 => [false, false, false, true],
            9 => [false, false, false, false],
            _ => panic!("unexpected extra pause {stops}: {point:?}"),
        };
        assert_eq!(present, expected, "pause {stops}: {point:?}");
        if stops == 5 {
            assert!(world.modifier_engine.has_modifier("a", "fragile", None));
        } else if stops == 6 {
            assert!(!world.modifier_engine.has_modifier("a", "fragile", None));
        } else if stops == 8 {
            assert!(world.modifier_engine.has_modifier("b", "fragile", None));
        } else if stops == 9 {
            assert!(!world.modifier_engine.has_modifier("b", "fragile", None));
        }
        let mut bytes = Vec::new();
        ciborium::into_writer(&paused, &mut bytes).unwrap();
        let mut fork = world.clone();
        let mut fork_frame = ciborium::from_reader(bytes.as_slice()).unwrap();
        fork.resume_ability(&mut fork_frame, &point.id, Some(&point.candidates[0].value)).unwrap();
        assert_eq!(world.pending_random(), Some(point.clone()));
        assert_eq!(world.random_cursor(), point.cursor);
        paused = ciborium::from_reader(bytes.as_slice()).unwrap();
        world.resume_ability(&mut paused, &point.id, None).unwrap();
        stops += 1;
    }
    assert_eq!(stops, 10);
    assert!(paused.is_none());
    assert_eq!(fields(&world), [2., 2., 2., 4., 10., 19.].map(Some));
    assert_eq!(fields(&world), fields(&direct));
    assert_eq!(damage_summary(&world).len(), 2);
    assert_eq!(damage_summary(&world), damage_summary(&direct));
    assert_eq!(world.random_events(), direct.random_events());
    assert_eq!(world.task_count, direct.task_count);
    assert!(world.modifier_engine.get_modifier(watch).is_some());
    for uid in tracked {
        assert!(world.modifier_engine.get_modifier(uid).is_none());
    }
    for name in ["a", "b"] {
        let entity = world.get_entity(name).unwrap();
        assert_eq!(
            (entity.death_state(), entity.current_hp, entity.listen_die_dispatched),
            (DeathState::Dead, 0., true),
            "{name}",
        );
    }
    assert!(world.pending_dying_entities.is_empty());
    finished(&world);
}
