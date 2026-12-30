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
    assert_eq!(point.id.kind,RandomKind::TargetShuffle);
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
    assert_eq!(chosen(&fork),["c"]);
    assert_eq!(fork.enemy_ai_states["enemy"].turn_count,1);
    assert_eq!(fork.turn_log.len(),1);
    assert_eq!(sim.world.random_cursor(),0);
    resume(&mut sim,None);resume(&mut sim,None);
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
fn static_decision_preserves_later_tasks_and_rejects_unsupported_or_ambiguous_intersections() {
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
    assert!(ambiguous.execute_enemy_ai_turn("enemy").unwrap_err().contains("unresolved shuffled selector"));
    assert!(ambiguous.turn_log.is_empty());
    spec["Sequence"][1]["Unsupported"]=json!(true);
    let mut bad=fixture(root(&selector),"pool",&spec);
    assert!(bad.execute_enemy_ai_turn("enemy").unwrap_err().contains("unsupported SelectAISkillTarget selector"));
    assert_eq!(bad.world.random_cursor(),0);
}

#[test]
fn enemy_select_allows_target_self_taunt_but_rejects_actor_taunt_or_auto_lock() {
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

    // Taunt on the acting enemy itself still fails closed.
    let mut actor_taunted = sim.clone();
    actor_taunted.world.grant_modifier_simple("enemy", "a", "MCommon_CTRL_Taunt").unwrap();
    assert!(actor_taunted
        .resolve_enemy_skill_targets("enemy", &sk, &[], 0, None)
        .unwrap_err()
        .contains("unresolved EnemySelect target override"));

    // TauntForAutoLock or bare Taunt without EnemySelect TargetSelectRestrict still fails closed.
    for mod_name in ["ForceAutoLock", "BareTaunt"] {
        let mut blocked = sim.clone();
        blocked.world.grant_modifier_simple("a", "other_enemy", mod_name).unwrap();
        assert!(blocked
            .resolve_enemy_skill_targets("enemy", &sk, &[], 0, None)
            .unwrap_err()
            .contains("unresolved EnemySelect target override"));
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
        let mut selected = FxHashMap::default();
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
        Ok::<_, String>(selected.remove("Skill01").unwrap())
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

    // AIComposeSelector with ComposeType=ByOr preserves candidate order and rejects unknown ComposeType.
    assert_eq!(
        select(&mut sim, json!({
            "$type": "RPG.GameCore.AIComposeSelector",
            "ComposeType": "ByOr",
            "SelectorList": [
                {"$type": "RPG.GameCore.AIModifierNameSelector", "ModifierName": "cmd"},
                {"$type": "RPG.GameCore.AIModifierNameSelector", "ModifierName": "entangle"}
            ]
        })).unwrap(),
        ["a", "c"]
    );
    assert!(select(&mut sim, json!({
        "$type": "RPG.GameCore.AIComposeSelector",
        "ComposeType": "Unknown",
        "SelectorList": [{"$type": "RPG.GameCore.AIModifierNameSelector", "ModifierName": "cmd"}]
    })).unwrap_err().contains("unsupported SelectAISkillTarget selector"));
}
