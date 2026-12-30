use super::*;
use crate::{entity::EntityId,simulator::strict::Reject};
use serde_json::json;

fn fixture(root: Value, name: &str, spec:&Value) -> TurnSimulator {
    let mut sim=TurnSimulator::new();
    sim.strict.active=true;
    sim.world.set_free_run_rng_seed(Some(37));
    for (i,name) in ["enemy", "a", "b", "c", "absent", "revive", "hidden", "servant"].into_iter().enumerate() {
        let mut entity = Entity::new(EntityId(1+i as u32),name,100.,1000.,i==0);
        match name {
            "absent" => entity.is_departed=true,
            "revive" => {entity.current_hp=0.; entity.in_revivable_limbo=true;},
            "hidden" => entity.is_unselectable=true,
            "servant" => entity.is_memosprite=true,
            _ => (),
        }
        sim.world.add_entity(entity);
    }
    sim.world.bundle_mut().load_global_target_alias_value(name,spec);
    sim.world.bundle_mut().load_ability_value("entry", &json!({"OnStart":[
        {"$type":"RPG.GameCore.SetDynamicEntityParam", "ReadTargetType":{"Alias":"Caster"}, "ParamTargetType":{"Alias":"AbilityTargetEntity"}, "DynamicKey":"chosen"}
    ]}));
    sim.set_enemy_ai_json("enemy", &json!({"decisions":[{"decision_name":"choose", "ai_flag_condition":1,"root_task":root,"use_skills":["Skill02"]}],
        "skills_by_key":{"Skill02":{"entry_ability":"entry", "trigger_key":"Skill02", "skill_target_type":"EnemySelect", "allow_enemy_servant":"Forbidden"}}}).to_string()).unwrap();
    sim
}

fn chosen(sim:&TurnSimulator) -> &[String] {
    &sim.world.dynamic_entity_params[&("enemy".into(),"chosen".into())]
}

fn resume(sim:&mut TurnSimulator, choice:Option<&str>) {
    let point=sim.world.pending_random().unwrap();
    assert!(matches!(point.id.kind,RandomKind::TargetShuffle | RandomKind::EnemyTarget));
    let tail=sim.strict.enemy_target.as_ref().unwrap();
    assert!(tail.valid_checkpoint(&point));
    let mut bytes=Vec::new();ciborium::into_writer(tail,&mut bytes).unwrap();
    sim.strict.enemy_target=Some(ciborium::from_reader(bytes.as_slice()).unwrap());
    sim.resume_strict(&point.id,choice).unwrap();
}

#[test]
#[ignore="needs dde48a7 HSR_AXIS_DATA"]
fn claymore_480_selector_keeps_committed_decision_and_ties_in_shuffled_order() {
    let data=std::env::var_os("HSR_AXIS_DATA").map(std::path::PathBuf::from).unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480"));
    let load=|path:&str| serde_json::from_slice::<Value>(&std::fs::read(data.join(path)).unwrap()).unwrap();
    let ai=load("Config/ConfigAI/Monster_W4_Claymore_01_AI.json");
    let ability=load("Config/ConfigAbility/Monster/Monster_W4_Claymore_01_Ability.json");
    let root=ai["DecisionList"].as_array().unwrap().iter().find(|d| d["DecisionName"]=="UseSkill02").unwrap()["RootTask"].clone();
    let alias="Monster_W4_Claymore_01_Skill02_Target";
    let mut sim=fixture(root,alias,&ability["GlobalTargetAlias"][alias]);
    let mut direct=sim.clone(); direct.execute_enemy_ai_turn("enemy").unwrap();
    sim.world.pause_retargets(true).unwrap();sim.world.pause_enemy_targets(true).unwrap();
    sim.execute_enemy_ai_turn("enemy").unwrap();
    let p=sim.world.pending_random().unwrap();
    assert_eq!(p.candidates.iter().map(|c|c.value.as_str()).collect::<Vec<_>>(),["a","b","c"]);
    assert_eq!(sim.enemy_ai_states["enemy"].turn_count,1);
    assert_eq!(sim.enemy_ai_states["enemy"].ai_flag,3);
    assert!(sim.turn_log.is_empty());
    let count=sim.world.task_count;
    let mut bad=p.id.clone();bad.occurrence+=1;
    assert_eq!(sim.resume_strict(&bad,None),Err(Reject::WrongAnchor));
    assert!(matches!(sim.resume_strict(&p.id,Some("hidden")),Err(Reject::Illegal(_))));
    assert_eq!(sim.world.pending_random(),Some(p));
    let mut fork=sim.clone();resume(&mut fork,Some("a"));
    assert_eq!(fork.world.task_count,count);
    resume(&mut fork,Some("b"));
    let p = fork.world.pending_random().unwrap();
    assert_eq!(p.id.kind, RandomKind::EnemyTarget);
    assert_eq!(p.candidates.len(), 1);
    assert_eq!(p.candidates[0].value, "c");
    resume(&mut fork,Some("c"));
    assert_eq!(chosen(&fork),["c"]);
    assert_eq!(fork.enemy_ai_states["enemy"].turn_count,1);
    assert_eq!(fork.turn_log.len(),1);
    assert_eq!(sim.world.random_cursor(),0);
    resume(&mut sim,None);resume(&mut sim,None);resume(&mut sim,None);
    assert_eq!(sim.world.random_events(),direct.world.random_events());
    assert_eq!(sim.world.task_count,direct.world.task_count);
    assert_eq!(chosen(&sim),chosen(&direct));
    assert_eq!(sim.action_seq,direct.action_seq);
    assert_eq!(sim.av_batch_seq,direct.av_batch_seq);
    assert_eq!(sim.enemy_ai_states["enemy"].turn_count,1);
    assert_eq!(sim.turn_log.len(),1);
    assert!(sim.world.pending_random().is_none() && sim.strict.enemy_target.is_none());
}

#[test]
fn decision_predicate_resumes_nested_draws_without_replaying_the_committed_prefix() {
    let add = |key, value| json!({"$type":"RPG.GameCore.SetDynamicValueByAddValue",
        "DynamicKey":{"Hash":key}, "AddValue":value});
    let roll = json!({"$type":"RPG.GameCore.ByRandomChance", "Chance":0.6});
    let root = json!({"$type":"RPG.GameCore.SequenceConfig", "TaskList":[
        add(101, 1),
        {"$type":"RPG.GameCore.PredicateTaskList",
            "Predicate":{"$type":"RPG.GameCore.ByAnd","PredicateList":[roll, roll]},
            "SuccessTaskList":[add(102, 1)], "FailedTaskList":[add(102, 2)]},
        add(103, 1),
        {"$type":"RPG.GameCore.UseSkill", "SkillName":"Skill02"}
    ]});
    let mut sim = fixture(root, "pool", &Value::Null);
    let mut direct = sim.clone();
    direct.execute_enemy_ai_turn("enemy").unwrap();
    sim.world.pause_random_chances(true).unwrap();
    sim.execute_enemy_ai_turn("enemy").unwrap();
    let resume_draw = |sim: &mut TurnSimulator, choice| {
        let p = sim.world.pending_random().unwrap();
        assert_eq!(p.id.kind, RandomKind::ByRandomChance);
        let tail = sim.strict.enemy_target.as_ref().unwrap();
        assert!(tail.valid_checkpoint(&p));
        let mut bytes = Vec::new();
        ciborium::into_writer(tail, &mut bytes).unwrap();
        sim.strict.enemy_target = Some(ciborium::from_reader(bytes.as_slice()).unwrap());
        assert_eq!(sim.world.entity_dynamics.get_str("enemy", 101), Some(1.));
        assert_eq!(sim.world.entity_dynamics.get_str("enemy", 103), None);
        assert_eq!(sim.enemy_ai_states["enemy"].turn_count, 1);
        assert!(sim.turn_log.is_empty());
        assert_eq!(sim.resume_strict(&p.id, choice), Ok(None));
    };
    for (first, expected) in [("true", 1.), ("false", 2.)] {
        let mut fork = sim.clone();
        resume_draw(&mut fork, Some(first));
        if first == "true" {
            resume_draw(&mut fork, Some("true"));
        }
        assert_eq!(fork.world.entity_dynamics.get_str("enemy", 101), Some(1.));
        assert_eq!(fork.world.entity_dynamics.get_str("enemy", 102), Some(expected));
        assert_eq!(fork.world.entity_dynamics.get_str("enemy", 103), Some(1.));
        assert_eq!(fork.enemy_ai_states["enemy"].turn_count, 1);
        assert_eq!(fork.turn_log.len(), 1);
    }
    assert_eq!(sim.world.random_cursor(), 0);
    while sim.world.pending_random().is_some() {
        resume_draw(&mut sim, None);
    }
    assert_eq!(sim.world.random_events(), direct.world.random_events());
    assert_eq!(sim.world.task_count, direct.world.task_count);
    assert_eq!(chosen(&sim), chosen(&direct));
    assert_eq!(sim.action_seq, direct.action_seq);
}

#[test]
fn static_decision_preserves_later_tasks_and_draws_from_the_inverted_intersection() {
    let mut selector=json!({"$type":"RPG.GameCore.SelectAISkillTarget", "SkillName":"Skill02",
        "Selector":{"$type":"RPG.GameCore.AITaskTargetTypeSelector", "TargetType":{"$type":"RPG.GameCore.TargetAlias","Alias":"pool"}}});
    let mut spec=json!({"$type":"RPG.GameCore.TargetSequence", "Sequence":[
        {"$type":"RPG.GameCore.TargetAlias","Alias":"AllLightTeamIgnoreServant"}, {"$type":"RPG.GameCore.TargetShuffle"},
        {"$type":"RPG.GameCore.TargetTake", "Count":{"IsDynamic":false,"FixedValue":{"Value":1}}}]});
    let root=|task:&Value| json!({"$type":"RPG.GameCore.SequenceConfig", "TaskList":[task,
        {"$type":"RPG.GameCore.SetDynamicValue","DynamicKey":{"Hash":123},"Value":1},
        {"$type":"RPG.GameCore.UseSkill","SkillName":"Skill02"}]});
    let mut sim=fixture(root(&selector),"pool",&spec);
    sim.world.pause_retargets(true).unwrap(); sim.execute_enemy_ai_turn("enemy").unwrap();
    assert_eq!(sim.world.entity_dynamics.get_str("enemy",123),None);
    resume(&mut sim,Some("c"));resume(&mut sim,Some("a"));
    assert_eq!(chosen(&sim),["b"]);
    assert_eq!(sim.world.entity_dynamics.get_str("enemy",123),Some(1.));
    selector["Selector"]["InverseResultFlag"]=json!(true);
    let mut ambiguous=fixture(root(&selector),"pool",&spec);
    ambiguous.world.pause_enemy_targets(true).unwrap();
    ambiguous.execute_enemy_ai_turn("enemy").unwrap();
    let point = ambiguous.world.pending_random().unwrap();
    assert_eq!(point.candidates.len(), 2);
    resume(&mut ambiguous, None);
    assert_eq!(ambiguous.turn_log.len(), 1);
    spec["Sequence"][1]["Unsupported"]=json!(true);
    let mut bad=fixture(root(&selector),"pool",&spec);
    assert!(bad.execute_enemy_ai_turn("enemy").unwrap_err().contains("unsupported SelectAISkillTarget selector"));
    assert_eq!(bad.world.random_cursor(),0);
}

#[test]
fn enemy_select_applies_only_the_acting_casters_target_restriction() {
    let mut sim = TurnSimulator::new();
    sim.world.set_free_run_rng_seed(Some(37));
    for (i, (name, is_enemy)) in [("enemy", true), ("other_enemy", true), ("a", false), ("b", false)]
        .into_iter()
        .enumerate()
    {
        sim.world.add_entity(Entity::new(EntityId(1 + i as u32), name, 100., 1000., is_enemy));
    }
    sim.world.bundle_mut().load_global_modifier_value(
        "MCommon_CTRL_Taunt",
        &json!({
            "TargetSelectRestrict": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
            "TargetSelectRestrictType": "EnemySelect",
            "BehaviorFlagList": ["Taunt", "RemoveWhenCasterDead", "RemoveWhenCasterUnstage"]
        }),
    );
    sim.world.bundle_mut().load_global_modifier_value(
        "ForceAutoLock",
        &json!({"BehaviorFlagList": ["TauntForAutoLock"]}),
    );
    sim.world.bundle_mut().load_global_modifier_value(
        "BareTaunt",
        &json!({"BehaviorFlagList": ["Taunt"]}),
    );
    let sk = EnemySkillMeta {
        trigger_key: "Skill01".into(),
        entry_ability: "entry".into(),
        skill_target_type: "EnemySelect".into(),
        target_type: "EnemySelect".into(),
        ..Default::default()
    };

    // An enemy taunting ally "a" constrains "a"'s own EnemySelect, not enemy aggro.
    let mut ally_taunted = sim.clone();
    ally_taunted.world.grant_modifier_simple("a", "other_enemy", "MCommon_CTRL_Taunt").unwrap();
    let picked = ally_taunted.resolve_enemy_skill_targets("enemy", &sk, &[], 0, None).unwrap();
    assert_eq!(picked.len(), 1);
    assert!(matches!(picked[0].as_str(), "a" | "b"));

    let mut actor_taunted = sim.clone();
    actor_taunted.world.grant_modifier_simple("enemy", "a", "MCommon_CTRL_Taunt").unwrap();
    assert_eq!(actor_taunted.resolve_enemy_skill_targets("enemy", &sk, &[], 0, None).unwrap(), ["a"]);
    assert_eq!(actor_taunted.world.random_cursor(), 1);
    assert!(actor_taunted.resolve_enemy_skill_targets("enemy", &sk, &["b".into()], 0, None).is_err());

    // Auto-lock UI flags on the candidates do not override the AI target.
    for mod_name in ["ForceAutoLock", "BareTaunt"] {
        let mut normal = sim.clone();
        normal.world.grant_modifier_simple("a", "other_enemy", mod_name).unwrap();
        normal.resolve_enemy_skill_targets("enemy", &sk, &[], 0, None).unwrap();
        assert_eq!(normal.world.random_events()[0].candidates.len(), 2);
    }
}

#[test]
fn modifier_name_selector_supports_caster_random_when_equals_and_compose_by_or() {
    let mut sim = TurnSimulator::new();
    sim.world.set_free_run_rng_seed(Some(37));
    for (i, (name, is_enemy)) in [("enemy", true), ("other_enemy", true), ("a", false), ("b", false), ("c", false)]
        .into_iter()
        .enumerate()
    {
        sim.world.add_entity(Entity::new(EntityId(1 + i as u32), name, 100., 1000., is_enemy));
    }
    for m in ["deadlock", "mark", "entangle", "cmd"] {
        sim.world.bundle_mut().load_global_modifier_value(m, &json!({}));
    }
    sim.world.grant_modifier_simple("a", "other_enemy", "deadlock").unwrap();
    sim.world.grant_modifier_simple("b", "enemy", "deadlock").unwrap();
    sim.world.grant_modifier_simple("a", "enemy", "mark").unwrap();
    sim.world.grant_modifier_simple("a", "enemy", "entangle").unwrap();
    sim.world.grant_modifier_simple("c", "enemy", "cmd").unwrap();

    let mut skills = FxHashMap::default();
    skills.insert(
        "Skill01".into(),
        EnemySkillMeta {
            trigger_key: "Skill01".into(),
            entry_ability: "entry".into(),
            skill_target_type: "EnemySelect".into(),
            target_type: "EnemySelect".into(),
            ..Default::default()
        },
    );
    let select = |s: &mut TurnSimulator, selector: Value| {
        let task = json!({"$type": "RPG.GameCore.SelectAISkillTarget", "SkillName": "Skill01", "Selector": selector});
        let mut selected = Vec::new();
        s.eval_ai_root_task(
            "enemy",
            &task,
            &skills,
            &mut ExecutionContext::new("enemy", "ai"),
            &mut vec![],
            &mut false,
            &mut false,
            &mut 1,
            &mut selected,
        )?;
        Ok::<_, String>(selected)
    };

    // Claymore Skill03: AIModifierNameSelector with ModifierCaster=Caster.
    assert_eq!(
        select(&mut sim, json!({
            "$type": "RPG.GameCore.AIModifierNameSelector",
            "ModifierName": "deadlock",
            "ModifierCaster": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"}
        })).unwrap(),
        ["b"]
    );
    assert!(select(&mut sim, json!({
        "$type": "RPG.GameCore.AIModifierNameSelector",
        "ModifierName": "deadlock",
        "ModifierCaster": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllEnemy"}
    })).unwrap_err().contains("unsupported SelectAISkillTarget selector"));

    // Abomi02 Skill01: AIModifierNameSelector with InverseResultFlag + RandomWhenEquals (no SortConfig/MaxNumber).
    assert_eq!(
        select(&mut sim, json!({
            "$type": "RPG.GameCore.AIModifierNameSelector",
            "ModifierName": "mark",
            "InverseResultFlag": true,
            "RandomWhenEquals": true
        })).unwrap(),
        ["b", "c"]
    );
    assert!(select(&mut sim, json!({
        "$type": "RPG.GameCore.AIModifierNameSelector",
        "ModifierName": "mark",
        "RandomWhenEquals": "yes"
    })).unwrap_err().contains("unsupported SelectAISkillTarget selector"));

    // ByOr stops at the first nonempty result, not the union.
    assert_eq!(
        select(&mut sim, json!({
            "$type": "RPG.GameCore.AIComposeSelector",
            "ComposeType": "ByOr",
            "SelectorList": [
                {"$type": "RPG.GameCore.AIModifierNameSelector", "ModifierName": "cmd"},
                {"$type": "RPG.GameCore.AIModifierNameSelector", "ModifierName": "entangle"}
            ]
        })).unwrap(),
        ["c"]
    );
    assert!(select(&mut sim, json!({
        "$type": "RPG.GameCore.AIComposeSelector",
        "ComposeType": "Unknown",
        "SelectorList": [{"$type": "RPG.GameCore.AIModifierNameSelector", "ModifierName": "cmd"}]
    })).unwrap_err().contains("unsupported SelectAISkillTarget selector"));
}

#[test]
fn equal_layer_shuffle_resumes_before_the_single_use_skill_draw() {
    let select = |selector: Value| json!({"$type":"RPG.GameCore.SelectAISkillTarget",
        "SkillName":"Skill02","Selector":selector});
    let fixed = select(json!({"$type":"RPG.GameCore.AIModifierNameSelector","ModifierName":"first"}));
    let root = json!({"$type":"RPG.GameCore.SequenceConfig", "TaskList":[fixed, fixed,
        select(json!({"$type":"RPG.GameCore.AIModifierNameSelector","ModifierName":"mark",
            "SortConfig":{"ModifierName":"mark"},"MaxNumber":1,"RandomWhenEquals":true})),
        {"$type":"RPG.GameCore.UseSkill","SkillName":"Skill02"}
    ]});
    let mut sim = fixture(root, "pool", &Value::Null);
    for name in ["first","mark"] {
        sim.world.bundle_mut().load_global_modifier_value(name,&json!({}));
    }
    sim.world.grant_modifier_simple("c","enemy","first").unwrap();
    for name in ["a","b","c","servant"] {
        sim.world.grant_modifier_simple(name,"enemy","mark").unwrap();
    }
    let mut direct = sim.clone();
    direct.execute_enemy_ai_turn("enemy").unwrap();
    sim.world.pause_retargets(true).unwrap();
    sim.world.pause_enemy_targets(true).unwrap();
    sim.execute_enemy_ai_turn("enemy").unwrap();
    let mut fork = sim.clone();
    for (ids, choice) in [(vec!["a","b"],"a"), (vec!["b","a","c"],"c"), (vec!["c","b"],"b")] {
        let p = fork.world.pending_random().unwrap();
        assert_eq!(p.candidates.iter().map(|c| c.value.as_str()).collect::<Vec<_>>(), ids);
        resume(&mut fork, Some(choice));
        resume(&mut sim, None);
    }
    assert_eq!(chosen(&fork), ["b"]);
    assert_eq!(fork.world.random_cursor(), 3);
    assert!(fork.enemy_ai_states["enemy"].ai_selected_targets.is_empty());
    assert_eq!(fork.turn_log.len(),1);
    assert_eq!(fork.enemy_ai_states["enemy"].turn_count,1);
    assert_eq!(sim.world.random_events(),direct.world.random_events());
    assert_eq!(chosen(&sim),chosen(&direct));
}

#[test]
fn property_selector_max_ratio_modifier_cap_and_empty_enemy_select_keep_rng_and_pause() {
    let mut sim = TurnSimulator::new();
    sim.strict.active = true;
    sim.world.set_free_run_rng_seed(Some(37));
    for (i, (name, max_hp, cur_hp)) in [
        ("enemy", 1000., 1000.),
        ("a", 1000., 500.),
        ("b", 2000., 1500.),
        ("c", 1000., 750.),
    ]
    .into_iter()
    .enumerate()
    {
        let mut e = Entity::new(EntityId(1 + i as u32), name, 100., max_hp, i == 0);
        e.current_hp = cur_hp;
        sim.world.add_entity(e);
    }
    for m in ["cmd_mark", "sign"] {
        sim.world.bundle_mut().load_global_modifier_value(m, &json!({}));
    }
    sim.world.bundle_mut().load_ability_value("entry", &json!({"OnStart":[
        {"$type":"RPG.GameCore.SetDynamicEntityParam", "ReadTargetType":{"Alias":"Caster"}, "ParamTargetType":{"Alias":"AbilityTargetEntity"}, "DynamicKey":"chosen"}
    ]}));

    let run_turn = |base: &TurnSimulator, skill: &str, selector: Value, pause: bool| {
        let mut s = base.clone();
        if pause {
            s.world.pause_enemy_targets(true).unwrap();
        }
        let root = json!({"$type":"RPG.GameCore.SequenceConfig", "TaskList":[
            {"$type":"RPG.GameCore.SelectAISkillTarget", "SkillName":skill, "Selector":selector},
            {"$type":"RPG.GameCore.UseSkill", "SkillName":skill}
        ]});
        s.set_enemy_ai_json("enemy", &json!({
            "decisions":[{"decision_name":"act", "ai_flag_condition":1, "root_task":root, "use_skills":[skill]}],
            "skills_by_key":{skill:{"entry_ability":"entry", "trigger_key":skill, "skill_target_type":"EnemySelect"}}
        }).to_string()).unwrap();
        s.execute_enemy_ai_turn("enemy").map(|()| s)
    };

    // Equal HP ratio is a uniform preselection even with unequal aggro.
    sim.world.get_entity_mut("b").unwrap().base_aggro = 300.;
    let prop_max = json!({"$type":"RPG.GameCore.AIPropertySelector", "Property":"CurrentHP", "PropertyStrategy":"MaxRatio"});
    let paused = run_turn(&sim, "Skill11", prop_max.clone(), true).unwrap();
    let pt = paused.world.pending_random().unwrap();
    assert_eq!(pt.id.kind, RandomKind::EnemyTarget);
    assert_eq!(pt.candidates.iter().map(|c| c.value.as_str()).collect::<Vec<_>>(), ["b", "c"]);
    assert!(pt.candidates.iter().all(|c| c.probability == 0.5));
    let mut resumed = paused.clone();
    resumed.resume_strict(&pt.id, Some("c")).unwrap();
    assert_eq!(chosen(&resumed), ["c"]);

    let mut unique_hp = sim.clone();
    unique_hp.world.get_entity_mut("b").unwrap().current_hp = 1800.;
    let direct = run_turn(&unique_hp, "Skill11", prop_max.clone(), false).unwrap();
    let mut done = run_turn(&unique_hp, "Skill11", prop_max, true).unwrap();
    let p = done.world.pending_random().unwrap();
    assert_eq!(p.candidates.len(), 1);
    assert_eq!(p.candidates[0].probability, 1.);
    assert!(matches!(done.resume_strict(&p.id,Some("a")),Err(Reject::Illegal(_))));
    resume(&mut done, None);
    assert_eq!(done.world.random_events(), direct.world.random_events());
    assert_eq!(done.world.random_cursor(), 1);
    assert_eq!(chosen(&done), ["b"]);

    // Unsupported property/strategy still fails closed.
    assert!(run_turn(&sim, "Skill11", json!({"$type":"RPG.GameCore.AIPropertySelector", "Property":"MaxHP", "PropertyStrategy":"Max"}), false)
        .unwrap_err().contains("unsupported SelectAISkillTarget selector"));

    // Empty SortConfig keeps the creation order, then applies the limit.
    let cmd_sel = json!({
        "$type":"RPG.GameCore.AIModifierNameSelector",
        "ModifierName":"cmd_mark",
        "MaxNumber":{"IsDynamic":false, "FixedValue":{"Value":1}},
        "SortConfig":{}
    });
    let mut marked_one = sim.clone();
    marked_one.world.grant_modifier_simple("a", "enemy", "cmd_mark").unwrap();
    let done = run_turn(&marked_one, "Skill01", cmd_sel.clone(), false).unwrap();
    assert_eq!(done.world.random_cursor(), 1);
    assert_eq!(chosen(&done), ["a"]);

    let mut marked_two = marked_one.clone();
    marked_two.world.grant_modifier_simple("b", "enemy", "cmd_mark").unwrap();
    let done = run_turn(&marked_two, "Skill01", cmd_sel.clone(), false).unwrap();
    assert_eq!(chosen(&done), ["a"]);
    let mut inv = cmd_sel.clone();
    inv["InverseResultFlag"] = json!(true);
    let p = run_turn(&marked_two, "Skill01", inv.clone(), true).unwrap().world.pending_random().unwrap();
    assert_eq!(p.candidates.iter().map(|c| c.value.as_str()).collect::<Vec<_>>(), ["b","c"]);
    inv.as_object_mut().unwrap().remove("SortConfig");
    assert_eq!(chosen(&run_turn(&marked_two, "Skill01", inv, false).unwrap()), ["c"]);

    // Empty AIModifierNameSelector match on EnemySelect (Skill01/Skill06) falls back to aggro draw + pause.
    let empty_sign = json!({
        "$type":"RPG.GameCore.AIModifierNameSelector",
        "ModifierName":"sign",
        "ModifierCaster":{"$type":"RPG.GameCore.TargetAlias", "Alias":"Caster"}
    });
    for (skill, sel) in [("Skill06", empty_sign), ("Skill01", cmd_sel)] {
        let p_sim = run_turn(&sim, skill, sel, true).unwrap();
        let p = p_sim.world.pending_random().unwrap();
        assert_eq!(p.id.kind, RandomKind::EnemyTarget);
        assert_eq!(p.candidates.iter().map(|c| c.value.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
        assert!(p.candidates[1].probability > p.candidates[0].probability);
        let mut r_sim = p_sim.clone();
        r_sim.resume_strict(&p.id, Some("a")).unwrap();
        assert_eq!(chosen(&r_sim), ["a"]);
    }
}
