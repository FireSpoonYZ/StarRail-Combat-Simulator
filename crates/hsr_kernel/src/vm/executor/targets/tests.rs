use super::*;
use crate::{entity::{Entity, EntityId}, vm::{executor::AbilityContinuation, random::{RandomKind, RandomPoint}}};
use serde_json::json;

fn actor(tasks: Value) -> BattleWorld {
    let mut world = BattleWorld::new();
    world.set_free_run_rng_seed(Some(37));
    world.strict_unknown_tasks = true;
    for (i, name) in ["actor", "a", "b", "c", "d"].iter().enumerate() {
        world.add_entity(Entity::new(EntityId(1 + i as u32), *name, 100., 1000., i != 0));
    }
    world.bundle_mut().load_ability_value("cast", &json!({"OnStart":tasks}));
    world
}

fn ctx() -> ExecutionContext { ExecutionContext::new("actor", "cast") }
fn add(key: i32) -> Value {
    json!({"$type":"RPG.GameCore.SetDynamicValueByAddValue", "DynamicKey":{"Hash":key}, "AddValue":1})
}
fn store(key: &str, spec: Value) -> Value {
    json!({"$type":"RPG.GameCore.SetDynamicEntityParam", "ReadTargetType":{"Alias":"Caster"}, "DynamicKey":key, "ParamTargetType":spec})
}
fn saved<'a>(world:&'a BattleWorld, key:&str) -> &'a [String] {
    &world.dynamic_entity_params[&("actor".into(), key.into())]
}
fn shuffle() -> Value { json!({"$type":"RPG.GameCore.TargetShuffle"}) }
fn sequence(steps: Value) -> Value { json!({"$type":"RPG.GameCore.TargetSequence", "Sequence":steps}) }
fn take(n:usize) -> Value { json!({"$type":"RPG.GameCore.TargetTake", "Count":n}) }
fn point(world:&BattleWorld, kind: RandomKind) -> RandomPoint {
    let point = world.pending_random().unwrap();
    assert_eq!(point.id.kind, kind);
    assert_eq!(world.random_cursor(), point.cursor);
    point
}
fn candidates(point:&RandomPoint) -> Vec<&str> {
    point.candidates.iter().map(|c| {
        assert_eq!(c.probability, 1. / point.candidates.len() as f64);
        c.value.as_str()
    }).collect()
}
fn round_trip(paused:&mut Option<AbilityContinuation>) {
    let mut bytes = vec![];
    ciborium::into_writer(&paused, &mut bytes).unwrap();
    *paused = ciborium::from_reader(bytes.as_slice()).unwrap();
}
fn resume(world:&mut BattleWorld, paused:&mut Option<AbilityContinuation>, choice:Option<&str>) {
    let id = world.pending_random().unwrap().id;
    round_trip(paused);
    world.resume_ability(paused, &id, choice).unwrap();
}
fn settled(world:&BattleWorld) {
    assert!(world.pending_random().is_none());
    assert!(world.task_path.is_empty());
    assert_eq!((world.attack_scope_depth, world.task_depth), (0,0));
    assert!(!world.include_limbo && !world.include_phase_limbo && !world.in_retarget_ready_batch);
}

#[test]
fn append_entity_params_resumes_without_overwriting_or_repeating_previous_targets() {
    let mut append = store("pick", sequence(json!([{"Alias":"AllEnemy"},shuffle(),take(1)])));
    append["$type"] = json!("RPG.GameCore.AddDynamicEntityParam");
    let mut world = actor(json!([store("pick", json!({"Alias":"Caster"})), append]));
    world.pause_retargets(true).unwrap();
    let mut paused = world.execute_resumable_ability("cast", ctx(), "OnStart").unwrap();
    assert_eq!(saved(&world, "pick"), ["actor"]);
    // The shuffle places its chosen slot at the end, not at the front.
    for choice in ["d", "c", "a"] { resume(&mut world, &mut paused, Some(choice)); }
    assert!(paused.is_none());
    settled(&world);
    assert_eq!(saved(&world, "pick"), ["actor", "b"]);
    world.execute_task(&store("pick", json!({"Alias":"None"})), &mut ctx()).unwrap();
    assert!(!world.dynamic_entity_params.contains_key(&("actor".into(), "pick".into())));
}

#[test]
fn nested_permutations_preserve_suffixes_offsets_and_forks() {
    let nested = sequence(json!([{"Alias":"AllEnemy"}, shuffle(), take(3)]));
    let outer = sequence(json!([nested, shuffle(), take(2)]));
    let mut world = actor(json!([add(1),store("pick",json!({"Alias":"Caster+permuted.Reverse-Caster"})), add(2)]));
    world.bundle_mut().load_global_target_alias_value("permuted", &outer);
    let original = world.clone();
    world.pause_retargets(true).unwrap();
    let mut paused = world.execute_resumable_ability("cast", ctx(), "OnStart").unwrap();
    let first = point(&world, RandomKind::TargetShuffle);
    assert_eq!(candidates(&first), ["a","b","c","d"]);
    assert_eq!(world.entity_dynamics.get_str("actor", 1), Some(1.));
    let count = world.task_count;
    let mut wrong = first.id.clone(); wrong.occurrence += 1;
    assert!(world.resume_ability(&mut paused, &wrong, None).is_err());
    assert!(world.resume_ability(&mut paused, &first.id, Some("unknown")).is_err());
    assert_eq!(world.task_count, count);
    assert_eq!(world.pending_random(), Some(first.clone()));
    let mut other = world.clone(); let mut fork = paused.clone();
    resume(&mut other, &mut fork, Some("d"));
    assert_eq!(candidates(&point(&other, RandomKind::TargetShuffle)), ["a","b","c"]);
    assert_eq!(world.pending_random(),Some(first));
    for (i, (pool, choice)) in [
        (vec!["a","b","c","d"],"b"), (vec!["a","d","c"],"a"), (vec!["c","d"],"c"),
        (vec!["d","c","a"],"a"), (vec!["d","c"],"c"),
    ].into_iter().enumerate() {
        let p = point(&world, RandomKind::TargetShuffle);
        assert_eq!(candidates(&p), pool);
        assert_eq!(p.id.occurrence, i as u64);
        assert_eq!(world.task_count, count);
        assert_eq!(world.entity_dynamics.get_str("actor", 2), None);
        resume(&mut world, &mut paused, Some(choice));
    }
    assert!(paused.is_none()); settled(&world);
    assert_eq!(saved(&world,"pick"), ["c","d"]);
    assert_eq!(world.entity_dynamics.get_str("actor", 2), Some(1.));
    let mut forced = original.clone();
    for event in world.random_events() { forced.force_random(event.id, event.candidates[event.selected].value.clone()).unwrap(); }
    forced.execute_ability("cast",ctx(),"OnStart").unwrap();
    assert_eq!(world.random_events(), forced.random_events());
    assert_eq!(saved(&forced,"pick"), saved(&world,"pick"));
    let mut direct = original.clone();
    direct.execute_ability("cast",ctx(),"OnStart").unwrap();
    let mut natural = original;
    natural.pause_retargets(true).unwrap();
    let mut paused = natural.execute_resumable_ability("cast", ctx(), "OnStart").unwrap();
    for _ in 0..5 { resume(&mut natural,&mut paused,None); }
    settled(&natural);
    assert_eq!(natural.random_events(), direct.random_events());
    assert_eq!(saved(&natural,"pick"),saved(&direct,"pick"));
    assert_eq!(natural.task_count,direct.task_count);
}

#[test]
fn shuffled_retarget_list_keeps_filter_progress_and_per_target_context() {
    let gate = json!({"$type":"RPG.GameCore.ByRandomChance","Chance":0.25});
    let seq = sequence(json!([{"Alias":"AllEnemy"}, shuffle(), take(3),
        {"$type":"RPG.GameCore.TargetFilter","Predicate":gate}]));
    let task = json!({"$type":"RPG.GameCore.RetargetList", "TargetType":seq, "Predicate":gate,
        "TaskList":[store("matched",json!({"Alias":"TemplateParamEntityList"})),
        {"$type":"RPG.GameCore.LoopTargetList", "TaskList":[add(1),
        {"$type":"RPG.GameCore.RandomConfig", "OddsList":[1,1], "TaskList":[add(2),add(3)]}]}],
        "FailedTaskList":[add(4)]});
    let mut world = actor(json!([task,store("after",json!({"Alias":"TemplateParamEntityList"}))]));
    world.pause_retargets(true).unwrap(); world.pause_random_chances(true).unwrap(); world.pause_random_configs(true).unwrap();
    let mut ctx=ctx(); ctx.template_param_targets=vec!["actor".into()];
    let mut paused=world.execute_resumable_ability("cast",ctx,"OnStart").unwrap();
    for choice in ["d","c","b"] { resume(&mut world,&mut paused,Some(choice)); }
    for (target, choice) in [("a","true"),("b","false"),("c","true"),("a","true"),("c","true")] {
        let p=point(&world,RandomKind::ByRandomChance);
        assert_eq!(p.id.target.as_deref(),Some(target));
        assert_eq!(p.candidates[0].probability,0.25);
        resume(&mut world,&mut paused,Some(choice));
    }
    assert_eq!(saved(&world,"matched"),["a","c"]);
    for target in ["a","c"] {
        assert_eq!(point(&world,RandomKind::RandomConfig).id.target.as_deref(),Some(target));
        resume(&mut world,&mut paused,Some("0"));
    }
    settled(&world);
    assert_eq!(saved(&world,"after"),["actor"]);
    assert_eq!(world.entity_dynamics.get_str("actor",1),Some(2.));
    assert_eq!(world.entity_dynamics.get_str("actor",2),Some(2.));
    assert_eq!(world.entity_dynamics.get_str("actor",4),None);
}

#[test]
fn alias_draw_precedes_predicate_and_keeps_unverified_control_a_gap() {
    let task=json!({"$type":"RPG.GameCore.Retarget", "TargetType":{"Alias":"TauntOrRandomEnemyWithoutServant"},
        "Predicate":{"$type":"RPG.GameCore.ByRandomChance","Chance":0.5}, "TaskList":[add(1)], "FailedTaskList":[add(2)]});
    let mut world=actor(json!([task]));
    world.get_entity_mut("d").unwrap().is_memosprite=true;
    world.pause_retargets(true).unwrap();world.pause_random_chances(true).unwrap();
    let mut blocked=world.clone();blocked.charm_target_override=Some("b".into());
    assert!(blocked.execute_resumable_ability("cast",ctx(),"OnStart").unwrap_err().contains("target override"));
    assert_eq!(blocked.random_cursor(),0);settled(&blocked);
    let mut paused=world.execute_resumable_ability("cast",ctx(),"OnStart").unwrap();
    assert_eq!(candidates(&point(&world,RandomKind::Retarget)),["a","b","c"]);
    resume(&mut world,&mut paused,Some("b"));
    assert_eq!(candidates(&point(&world,RandomKind::Retarget)),["a","c"]);
    resume(&mut world,&mut paused,Some("a"));
    assert_eq!(point(&world,RandomKind::ByRandomChance).id.target.as_deref(),Some("c"));
    resume(&mut world,&mut paused,Some("false"));
    assert_eq!(world.entity_dynamics.get_str("actor",1),None);
    assert_eq!(world.entity_dynamics.get_str("actor",2),Some(1.));
    assert_eq!(world.random_cursor(),3);settled(&world);
}

#[test]
fn shuffle_resumes_modifier_listeners_and_unwinds_a_failed_fork() {
    let seq=sequence(json!([{"Alias":"AllEnemy"},shuffle(),take(2)]));
    let mut world=actor(json!([add(1),{"$type":"RPG.GameCore.AddModifier", "TargetType":seq, "ModifierName":"watch"},add(3)]));
    world.bundle_mut().load_global_modifier_value("watch",&json!({"_CallbackList":[{"Event":"OnAdded","CallbackConfig":[add(2),
        {"$type":"RPG.GameCore.RandomConfig","OddsList":[1,1],"TaskList":[[],{"$type":"BadShuffleListener"}]}]}]}));
    world.pause_retargets(true).unwrap();world.pause_random_configs(true).unwrap();
    let mut paused=world.execute_resumable_ability("cast",ctx(),"OnStart").unwrap();
    for choice in ["d","c","b"] { resume(&mut world,&mut paused,Some(choice)); }
    let p=point(&world,RandomKind::RandomConfig);
    assert!(world.modifier_engine.has_modifier("a","watch",None));
    assert!(!world.modifier_engine.has_modifier("b","watch",None));
    let mut failed=world.clone();let err=failed.resume_ability(&mut paused.clone(),&p.id,Some("1")).unwrap_err();
    assert!(err.contains("BadShuffleListener"),"{err}");
    assert!(failed.active_listener_events.is_empty());assert_eq!(failed.apc_defer_depth,0);settled(&failed);
    for _ in 0..2 { resume(&mut world,&mut paused,Some("0")); }
    assert!(world.modifier_engine.has_modifier("b","watch",None));
    assert_eq!(world.entity_dynamics.get_str("actor",1),Some(1.));
    assert_eq!(world.entity_dynamics.get_str("actor",3),Some(1.));
    assert_eq!(world.random_cursor(),5);settled(&world);
}

#[test]
fn selector_and_concatenated_exclusions_resume_before_the_next_consumer() {
    let one=sequence(json!([{"Alias":"AllEnemy"},shuffle(),take(1)]));
    let filter=sequence(json!([{"Alias":"AllEnemy"},{"$type":"RPG.GameCore.TargetFilterTargetType",
        "ExcludeTargetType":one,"IncludeTargetType":{"$type":"RPG.GameCore.TargetConcat","Targets":[one,one]}}]));
    let selector=json!({"$type":"RPG.GameCore.TargetSelector", "Predicate":{"$type":"RPG.GameCore.ByRandomChance","Chance":0.5}, "SuccTarget":filter, "FailTarget":{"Alias":"Caster"}});
    let mut world=actor(json!([store("nested",selector),add(1)]));
    world.pause_retargets(true).unwrap();world.pause_random_chances(true).unwrap();
    let mut paused=world.execute_resumable_ability("cast",ctx(),"OnStart").unwrap();
    resume(&mut world,&mut paused,Some("true"));
    for choice in ["d","c","b", "d","c","a", "d","a","b"] {
        point(&world,RandomKind::TargetShuffle); resume(&mut world,&mut paused,Some(choice));
    }
    assert_eq!(saved(&world,"nested"),["b","c"]);
    assert_eq!(world.entity_dynamics.get_str("actor",1),Some(1.));settled(&world);
}

#[test]
fn stage_bits_do_not_depend_on_alive_or_revivable_state_in_raw_or_compiled_predicates() {
    use crate::vm::{ir::CompiledPredNode,predicates::eval_compiled_pred_node};
    let mut world=actor(json!([]));
    for (i,name) in ["a","b","c","d"].iter().enumerate() {
        let ent=world.get_entity_mut(name).unwrap();ent.current_hp=0.;
        ent.in_revivable_limbo=i==0;
        ent.in_deathrattle_limbo=i==1;
        ent.vm_limbo_pending=i==2;
        ent.is_departed=i==1;
    }
    world.sync_views();
    for (mask, expected) in [("Bit_OnStage",[true,false,true,true]),("Bit_UnStage",[false,true,false,false]),("Mask_AliveOrLimbo",[true,true,true,false])] {
        let pred=json!({"$type":"RPG.GameCore.ByTargetAliveState", "TargetType":{"Alias":"ParamEntity"},"AliveStateMask":mask});
        let compiled=CompiledPredNode::from_json(Some(&pred));
        for (i,name) in ["a","b","c","d"].iter().enumerate() {
            let sub=ctx().clone_with_param(Some(name.to_string()));
            assert_eq!(eval_predicate(&world,Some(&pred),&sub).unwrap(),expected[i],"raw {mask} {name}");
            assert_eq!(eval_compiled_pred_node(&world,&compiled,&sub).unwrap(),expected[i],"compiled {mask} {name}");
        }
    }
}

#[test]
fn retarget_list_shuffles_before_the_cap_then_runs_one_body_with_a_second_suffix_draw() {
    for cap in [None, Some(2)] {
        let mut list=json!({"$type":"RPG.GameCore.RetargetList", "TargetType":{"Alias":"AllEnemy"}, "ByRandom":true,
            "TaskList":[add(1),store("list",json!({"Alias":"ParamEntityList"})),
                store("pick",json!({"Alias":"ParamEntityList.Shuffle.Select1"})),add(2)]});
        if let Some(n)=cap { list["MaxNumber"]=json!(n); }
        let mut world=actor(json!([list,add(3)]));
        let mut direct=world.clone();
        world.pause_retargets(true).unwrap();
        let mut paused=world.execute_resumable_ability("cast",ctx(),"OnStart").unwrap();
        for choice in ["b","a","c"] {
            point(&world,RandomKind::Retarget);
            assert_eq!(world.entity_dynamics.get_str("actor",1),None);
            resume(&mut world,&mut paused,Some(choice));
        }
        let n=cap.unwrap_or(4);
        assert_eq!(saved(&world,"list"),&["d","c","a","b"][..n]);
        assert_eq!(candidates(&point(&world,RandomKind::TargetShuffle)),&["d","c","a","b"][..n]);
        for _ in 1..n {
            let p=point(&world,RandomKind::TargetShuffle);
            let choice=&p.candidates[0].value;
            resume(&mut world,&mut paused,Some(choice));
        }
        assert_eq!(saved(&world,"pick"),["c"]);
        for key in 1..=3 { assert_eq!(world.entity_dynamics.get_str("actor",key),Some(1.)); }
        for event in world.random_events() { direct.force_random(event.id,event.candidates[event.selected].value.clone()).unwrap(); }
        direct.execute_ability("cast",ctx(),"OnStart").unwrap();
        assert_eq!(direct.random_events(),world.random_events());
        assert_eq!(direct.task_count,world.task_count);
        assert_eq!(saved(&direct,"pick"),saved(&world,"pick"));
        settled(&world);
    }
}

#[test]
fn sequence_draws_all_slots_before_hits_and_restores_the_parent_target() {
    let slots: Vec<_> = (0..5).map(|i| {
        let target = if i == 0 {
            sequence(json!([{"Alias":"Caster"}, {"$type":"RPG.GameCore.TargetMapDynamicEntityParam","DynamicKey":"first"}]))
        } else {
            json!({"Alias":"ParamEntity"})
        };
        json!({"TaskList":[{"$type":"RPG.GameCore.FireProjectile", "TargetType":target,
            "OnProjectileHit":[store(&format!("hit{i}"), json!({"Alias":"ProjectileHitEntity"}))]}]})
    }).collect();
    let mut world = actor(json!([store("first", json!({"Alias":"Caster"})),
        {"$type":"RPG.GameCore.RetargetPerSequence", "Parallel":true,
         "TargetType":{"Alias":"AllEnemy"}, "SequenceList":slots},
        store("after", json!({"Alias":"ParamEntity"}))]));
    world.pause_retargets(true).unwrap();
    let mut parent = ctx();
    parent.param_entity_id = Some("d".into());
    let mut paused = world.execute_resumable_ability("cast", parent, "OnStart").unwrap();
    for choice in ["a", "b", "b", "a", "c"] {
        let p = point(&world, RandomKind::Retarget);
        assert_eq!(candidates(&p), ["a", "b", "c", "d"]);
        assert!(paused.as_ref().unwrap().valid_checkpoint(&p, &world.task_path));
        assert!(!world.dynamic_entity_params.contains_key(&("actor".into(), "hit0".into())));
        resume(&mut world, &mut paused, Some(choice));
    }
    for (i, target) in ["actor", "b", "b", "a", "c"].iter().enumerate() {
        assert_eq!(saved(&world, &format!("hit{i}")), [*target]);
    }
    assert_eq!(saved(&world, "after"), ["d"]);
    assert!(paused.is_none());
    settled(&world);
}
