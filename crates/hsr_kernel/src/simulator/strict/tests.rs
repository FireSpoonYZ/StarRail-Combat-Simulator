use super::*;
use crate::entity::{Entity, EntityId};
use crate::simulator::ActorSkillSet;
use serde_json::json;

#[allow(dead_code)]
mod axis_sources {
    use crate as hsr_kernel;
    include!("../../../tests/fixtures/axis_sources.rs");
}

fn battle(seed: u64) -> TurnSimulator {
    let mut sim = TurnSimulator::new();
    sim.world.set_free_run_rng_seed(Some(seed));
    for ability in ["attack", "boost", "burst"] {
        sim.world
            .bundle_mut()
            .load_ability_json(ability, r#"{"OnStart":[]}"#)
            .unwrap();
    }
    let mut skills = ActorSkillSet::ally("attack", "boost", "burst");
    for (key, ty) in [
        ("Skill01", "EnemySelect"),
        ("Skill02", "Caster"),
        ("Skill03", "AllEnemy"),
    ] {
        skills
            .skill_target_infos
            .insert(key.into(), json!({"TargetType":ty}));
    }
    let mut ally = Entity::new(EntityId(1), "hero", 150.0, 1000.0, false);
    ally.energy = 100.0;
    ally.max_energy = 100.0;
    sim.add_entity(ally, skills);
    for i in [2, 3] {
        sim.add_entity(
            Entity::new(EntityId(i), format!("target{i}"), 50.0, 1000.0, true),
            ActorSkillSet::enemy(vec![]),
        );
    }
    sim
}

fn next(sim: &mut TurnSimulator) -> Decision {
    let Advance::Decision(d) = sim.advance_strict(5).unwrap() else {
        panic!("expected decision")
    };
    d
}

#[test]
fn deathrattle_resumes_before_cleanup_and_logs_the_popped_insert_once() {
    use crate::vm::{executor::PendingInsertAbility, random::RandomKind};
    let mut direct = battle(71);
    assert_eq!(next(&mut direct).anchor.window, Window::Opening);
    direct.strict.decision = None;
    direct.strict.draining = true;
    direct.world.add_entity(Entity::new(EntityId(4), "target4", 50., 1000., true));
    let count = |key| json!({"$type":"RPG.GameCore.SetDynamicValueByAddValue",
        "DynamicKey":{"Hash":key}, "AddValue":1});
    direct.world.bundle_mut().load_global_modifier_value("waiting", &json!({}));
    direct.world.bundle_mut().load_global_modifier_value("on_death", &json!({
        "_CallbackList":[
            {"Event":"OnListenInsertAbilityFinish", "CallbackConfig":[count(101)]},
            {"Event":"OnListenCharacterDie", "CallbackConfig":[count(102),
                {"$type":"RPG.GameCore.Retarget", "TargetType":{"Alias":"AllEnemy"},
                 "ByRandom":true, "MaxNumber":1, "TaskList":[count(103)]},
                count(104)]}
        ]
    }));
    direct.world.grant_modifier_simple("hero", "hero", "on_death").unwrap();
    direct.world.grant_modifier_simple("target2", "target2", "waiting").unwrap();
    let dead = direct.world.get_entity_mut("target2").unwrap();
    dead.current_hp = 0.;
    dead.in_deathrattle_limbo = true;
    dead.pending_deathrattle_actions = 1;
    dead.deferred_listen_die = true;
    dead.deferred_listen_die_killer = "hero".into();
    direct.world.enqueue_insert_ability(PendingInsertAbility {
        actor_id: "target2".into(), ability_name: "attack".into(), target_ids: vec!["hero".into()],
        priority_key: "MonsterDeathRattle".into(), skill_type: "FollowUp".into(), attack_type: "Pursued".into(),
        dynamic_values: Default::default(), custom_strings: Default::default(),
        abort_behavior_flags: vec![], active_predicate: None, pred_ctx: None, allow_limbo: true,
    });
    let mut paused = direct.clone();
    assert_eq!(direct.drain_scheduler().unwrap(), 1);
    paused.world.pause_retargets(true).unwrap();
    assert_eq!(paused.drain_scheduler().unwrap(), 0);
    let p = paused.world.pending_random().unwrap();
    assert_eq!(p.id.kind, RandomKind::Retarget);
    assert!(paused.world.modifier_engine.has_modifier("target2", "waiting", None));
    assert!(paused.world.get_entity("target2").unwrap().listen_die_dispatched);
    assert!(paused.turn_log.is_empty());
    assert!(paused.world.scheduled_payloads.is_empty());
    let counts = |s: &TurnSimulator| [101,102,103,104].map(|k| s.world.entity_dynamics.get_str("hero", k));
    assert_eq!(counts(&paused), [Some(1.), Some(1.), None, None]);
    let mut bytes = Vec::new();
    ciborium::into_writer(&paused.strict.skill, &mut bytes).unwrap();
    paused.strict.skill = ciborium::from_reader(bytes.as_slice()).unwrap();
    for choice in [Some("target3"), Some("target4"), None] {
        let mut branch = paused.clone();
        assert_eq!(branch.resume_strict(&p.id, choice), Ok(None));
        assert_eq!(branch.drain_scheduler().unwrap(), 0);
        assert_eq!(branch.turn_log.len(), 1);
        assert_eq!(branch.action_seq, direct.action_seq);
        assert_eq!(branch.world.task_count, direct.world.task_count);
        assert_eq!(counts(&branch), [Some(1.); 4]);
        assert!(!branch.world.modifier_engine.has_modifier("target2", "waiting", None));
        assert!(branch.strict.skill.is_none());
        assert_eq!(branch.world.random_cursor(), 1);
        if choice.is_none() {
            assert_eq!(branch.world.random_events(), direct.world.random_events());
        }
    }
}

#[test]
fn turn_opening_resumes_each_listener_before_the_primary_menu() {
    let mut direct = battle(71);
    let roll = json!({"$type":"RPG.GameCore.PredicateTaskList",
        "Predicate":{"$type":"RPG.GameCore.ByRandomChance", "Chance":0.5},
        "SuccessTaskList":[{"$type":"RPG.GameCore.ModifyTeamBoostPoint","AddValue":1}]});
    direct.world.bundle_mut().load_global_modifier_value("start", &json!({"_CallbackList":[
        {"Event":"OnListenTurnBegin", "CallbackConfig":[roll]},
        {"Event":"OnPhase1", "CallbackConfig":[roll]}
    ]}));
    direct.world.grant_modifier_simple("hero", "hero", "start").unwrap();
    let open = next(&mut direct);
    direct.submit_strict(&open.anchor, &Command::Wait).unwrap();
    let mut paused = direct.clone();
    paused.world.pause_random_chances(true).unwrap();
    let expected = next(&mut direct);
    for _ in 0..2 {
        let boundary = paused.advance_strict_until(5, |sim| {
            assert!(sim.world.pending_random().is_none(), "mode judge saw an unfinished action");
            false
        }).unwrap();
        let Some(Advance::Chance(p)) = boundary else { panic!("missing turn draw") };
        assert_eq!(paused.world.current_turn_id, direct.world.current_turn_id);
        assert!(paused.resume_strict(&p.id, None).unwrap().is_none());
    }
    assert_eq!(next(&mut paused), expected);
    assert_eq!(paused.world.random_events(), direct.world.random_events());
    assert_eq!(paused.world.task_count, direct.world.task_count);
    assert_eq!(paused.world.sp.current_sp, direct.world.sp.current_sp);
}

#[test]
fn continuous_turn_without_enemies_releases_hold_and_ends_without_spinning() {
    let mut sim = battle(71);
    let opening = next(&mut sim);
    sim.submit_strict(&opening.anchor, &Command::Wait).unwrap();
    assert_eq!(next(&mut sim).anchor.window, Window::Primary);
    sim.strict.decision = None;
    sim.world.scheduler.acquire_continuous_action_hold();
    for target in ["target2", "target3"] {
        sim.world.get_entity_mut(target).unwrap().current_hp = 0.0;
    }
    let out = sim.advance_strict(5).unwrap();
    assert_eq!(out, Advance::SideEnded);
    assert!(!sim.world.scheduler.continuous_action_hold());
    assert!(sim.turn_log.is_empty());
}

#[test]
fn menu_is_read_only_and_invalid_commands_are_atomic() {
    let mut sim = battle(71);
    sim.world.sp.current_sp = 0;
    let open = next(&mut sim);
    assert_eq!(open.anchor.window, Window::Opening);
    sim.submit_strict(&open.anchor, &Command::Wait).unwrap();
    let d = next(&mut sim);
    assert_eq!(d.anchor.window, Window::Primary);
    assert!(d
        .unavailable
        .iter()
        .any(|u| u.kind == ActionKind::Skill && u.reason.contains("need 1 BP")));
    let snapshot = format!("{sim:?}");
    assert_eq!(sim.decision(), Some(&d));
    assert_eq!(next(&mut sim), d);
    assert_eq!(
        sim.submit_strict(&open.anchor, &Command::Wait),
        Err(Reject::WrongAnchor)
    );
    for cmd in [
        Command::Wait,
        Command::Confirm,
        Command::Cast {
            actor: "hero".into(),
            kind: ActionKind::Skill,
            skill_key: "Skill02".into(),
            targets: vec!["hero".into()],
        },
        Command::Cast {
            actor: "hero".into(),
            kind: ActionKind::Basic,
            skill_key: "Skill01".into(),
            targets: vec!["unlisted".into()],
        },
    ] {
        assert!(matches!(
            sim.submit_strict(&d.anchor, &cmd),
            Err(Reject::Illegal(_))
        ));
    }
    assert_eq!(format!("{sim:?}"), snapshot);
    assert_eq!(sim.world.random_cursor(), 0);
}

#[test]
fn one_more_selects_a_target_without_paying_or_starting_another_action() {
    for (use_type, ty) in [("SelectEntity", "EnemySelect"), ("UIButtonClick", "AllEnemy")] {
        let mut sim = battle(71);
        sim.world.bundle_mut().load_ability_value("boost", &json!({"OnStart":[
            {"$type":"RPG.GameCore.UseSkillOneMore", "SkillType":"ControlSkill01"}
        ]}));
        sim.world.control_skill_mapping.insert(("hero".into(), "ControlSkill01".into()), "Skill12".into());
        let ss = sim.skill_sets.get_mut("hero").unwrap();
        ss.skill_abilities_by_key.insert("Skill12".into(), "attack".into());
        ss.skill_target_infos.insert("Skill12".into(), json!({"TargetType":ty}));
        sim.set_skill_use_type("hero", "Skill12", use_type);
        sim.world.sp.current_sp = 1;
        let opening = next(&mut sim);
        sim.submit_strict(&opening.anchor, &Command::Wait).unwrap();
        let primary = next(&mut sim);
        let skill = primary.legal.iter().find(|cmd| matches!(cmd, Command::Cast { kind: ActionKind::Skill, .. })).unwrap();
        let first = sim.submit_strict(&primary.anchor, skill).unwrap();
        assert_eq!((first.bp_spent, first.phase), (1, ReceiptPhase::AwaitConfirm));
        let menu = next(&mut sim);
        assert_eq!(menu.anchor.window, Window::Confirm);
        let selected = if use_type == "SelectEntity" {
            assert_eq!(menu.legal.len(), 2);
            assert!(menu.confirmation.is_none());
            assert!(matches!(sim.submit_strict(&menu.anchor, &Command::Confirm), Err(Reject::Illegal(_))));
            menu.legal.iter().find(|cmd| matches!(cmd, Command::Cast { targets, .. } if targets == &["target3"])).unwrap()
        } else {
            assert_eq!(menu.legal, [Command::Confirm]);
            assert!(menu.confirmation.is_some());
            &Command::Confirm
        };
        let receipt = sim.submit_strict(&menu.anchor, selected).unwrap();
        let expected = if use_type == "SelectEntity" { vec!["target3"] } else { vec!["target2", "target3"] };
        assert_eq!(receipt.executed_targets.unwrap(), expected);
        assert_eq!((receipt.action, receipt.bp_spent, receipt.bp_after), (first.action, 0, 0));
        assert_eq!(receipt.phase, ReceiptPhase::Resolved);
        assert!(!sim.world.scheduler.continuous_action_hold());
        assert_eq!(sim.turn_log.len(), 1);
    }
}

#[test]
fn one_more_holds_the_killed_target_until_the_last_hit_without_friendly_fire() {
    let mut sim = battle(71);
    sim.world.get_entity_mut("hero").unwrap().base_atk = 5000.;
    let old = sim.world.get_entity_mut("target3").unwrap();
    old.current_hp = 0.;
    old.listen_die_dispatched = true;
    for (key, ability, next_key) in [
        ("Skill01", "attack", Some("Skill12")),
        ("Skill12", "second", Some("Skill13")),
        ("Skill13", "last", None),
    ] {
        let mut tasks = vec![json!({"$type":"RPG.GameCore.DamageByAttackProperty",
            "TargetType":{"Alias":"AbilityTargetEntity"},
            "AttackProperty":{"DamageProperty":"Attack","DamagePercentage":1.0}}),
            json!({"$type":"RPG.GameCore.SetControlSkillMapping","TargetType":{"Alias":"Caster"},
                "SkillTriggerKey":next_key.unwrap_or("Skill01")})];
        if next_key.is_some() {
            tasks.push(json!({"$type":"RPG.GameCore.UseSkillOneMore","SkillType":"ControlSkill01"}));
        }
        tasks.push(json!({"$type":"RPG.GameCore.SkillPerformFinish","SkipAttackSettlement":next_key.is_some()}));
        sim.world.bundle_mut().load_ability_value(ability, &json!({"OnStart":tasks}));
        let ss = sim.skill_sets.get_mut("hero").unwrap();
        ss.skill_abilities_by_key.insert(key.into(), ability.into());
        ss.skill_sp_bases.insert(key.into(), if next_key.is_none() { 10. } else { 5. });
        ss.skill_target_infos.insert(key.into(), json!({"TargetType":if next_key.is_none() {
            "AllEnemy" } else { "EnemySelect" }, "AliveState":"AliveOrLimbo"}));
        sim.set_skill_use_type("hero", key, "SelectEntity");
    }
    sim.world.get_entity_mut("hero").unwrap().energy = 0.;
    let mut action = None;
    for (i, key) in ["Skill01","Skill12","Skill13"].into_iter().enumerate() {
        let menu = next(&mut sim);
        let cmd = Command::Cast { actor:"hero".into(), kind:ActionKind::Basic,
            skill_key:key.into(), targets:vec!["target2".into()] };
        if i > 0 {
            assert_eq!(menu.anchor.window, Window::Confirm);
            assert_eq!(menu.legal, [cmd.clone()]);
            assert_eq!(sim.world.get_entity("target2").unwrap().death_state(), crate::entity::DeathState::AttackLimbo);
            assert!(!sim.world.get_entity("target2").unwrap().listen_die_dispatched);
        }
        let r = sim.submit_strict(&menu.anchor, &cmd).unwrap();
        assert_eq!(r.action, *action.get_or_insert(r.action));
        assert_eq!(r.bp_spent, 0);
        assert_eq!(sim.world.get_entity("hero").unwrap().energy, [5.,10.,20.][i]);
    }
    assert_eq!(sim.world.damage_log.len(), 3);
    assert!(sim.world.damage_log.iter().all(|hit| hit.target_id == "target2"));
    assert_eq!(sim.world.get_entity("hero").unwrap().current_hp, 1000.);
    assert!(sim.world.get_entity("target2").unwrap().listen_die_dispatched);
    assert_eq!(sim.world.control_skill_mapping[&("hero".into(),"ControlSkill01".into())], "Skill01");
    assert_eq!(sim.turn_log.len(), 1);
    assert!(!sim.world.scheduler.continuous_action_hold());
}

#[test]
fn ultimate_buttons_keep_the_marked_target_and_payment_across_death_and_resume() {
    let mut sim = battle(71);
    sim.world.get_entity_mut("hero").unwrap().base_atk = 5000.;
    sim.world.bundle_mut().load_global_modifier_value("locked", &json!({}));
    sim.world.bundle_mut().load_ability_value("burst", &json!({"OnStart":[
        {"$type":"RPG.GameCore.AddModifier","TargetType":{"Alias":"AbilityTargetEntity"},
         "ModifierName":{"Value":"locked"}},
        {"$type":"RPG.GameCore.SetControlSkillMapping","ControlSkillType":"ControlSkill03",
         "TargetType":{"Alias":"Caster"},"SkillTriggerKey":"combo"},
        {"$type":"RPG.GameCore.UseSkillOneMore","SkillType":"ControlSkill03","ChildSkillIndex":0},
        {"$type":"RPG.GameCore.SkillPerformFinish","SkipAttackSettlement":true}
    ]}));
    let ss = sim.skill_sets.get_mut("hero").unwrap();
    ss.skill_target_infos.insert("Skill03".into(), json!({"TargetType":"EnemySelect"}));
    ss.skill_child_lists.insert("combo".into(),vec!["strike".into(),"finish".into()]);
    for key in ["strike", "finish"] {
        let mut tasks = vec![json!({"$type":"RPG.GameCore.DamageByAttackProperty",
            "TargetType":{"Alias":"AbilityTargetEntity"},
            "AttackProperty":{"DamageProperty":"Attack","DamagePercentage":1.0}})];
        if key == "strike" {
            tasks.push(json!({"$type":"RPG.GameCore.UseSkillOneMore","SkillType":"ControlSkill03","ChildSkillIndex":0}));
        }
        tasks.push(json!({"$type":"RPG.GameCore.SkillPerformFinish","SkipAttackSettlement":key=="strike"}));
        sim.world.bundle_mut().load_ability_value(key, &json!({"OnStart":tasks}));
        let ss = sim.skill_sets.get_mut("hero").unwrap();
        ss.skill_abilities_by_key.insert(key.into(),key.into());
        ss.skill_target_infos.insert(key.into(),json!({"TargetType":"EnemySelect","AliveState":"AliveOrLimbo",
            "TargetFilter":{"$type":"RPG.GameCore.TargetSequence","Sequence":[
                {"$type":"RPG.GameCore.TargetAlias","Alias":"AllEnemy"},
                {"$type":"RPG.GameCore.TargetFilter","Predicate":{"$type":"RPG.GameCore.ByIsContainModifier",
                 "TargetType":{"Alias":"ParamEntity"},"ModifierName":{"Value":"locked"}}}
            ]}}));
        sim.set_skill_use_type("hero",key,"UIButtonClick");
    }
    let button = |key:&str| Command::Cast {actor:"hero".into(), kind:ActionKind::Ultimate,
        skill_key:key.into(),targets:vec!["target3".into()]};
    let d = next(&mut sim);
    let r = sim.submit_strict(&d.anchor, &button("Skill03")).unwrap();
    assert_eq!((r.energy_spent,r.phase), (100.,ReceiptPhase::AwaitConfirm));
    let mut direct = sim.clone();
    sim.world.pause_crits(true).unwrap();
    for key in ["strike", "finish"] {
        let menu = next(&mut sim);
        assert_eq!(menu, next(&mut direct));
        assert_eq!(menu.anchor.window, Window::Confirm);
        assert_eq!(menu.legal, [button("strike"),button("finish")]);
        let mut bytes = Vec::new();
        ciborium::into_writer(&sim.strict, &mut bytes).unwrap();
        sim.strict = ciborium::from_reader(bytes.as_slice()).unwrap();
        let expected = direct.submit_strict(&menu.anchor,&button(key)).unwrap();
        let mut actual = sim.submit_strict(&menu.anchor,&button(key)).unwrap();
        while let Some(point) = sim.world.pending_random() {
            actual = sim.resume_strict(&point.id,None).unwrap().unwrap();
        }
        assert_eq!(actual,expected);
        assert_eq!((actual.action,actual.energy_spent,actual.bp_spent),(r.action,0.,0));
        assert_eq!(sim.world.random_events(),direct.world.random_events());
    }
    assert_eq!(sim.world.damage_log.len(), 2);
    assert!(sim.world.damage_log.iter().all(|hit| hit.target_id == "target3"));
    assert!(sim.world.get_entity("target3").unwrap().listen_die_dispatched);
    assert_eq!(sim.world.get_entity("target2").unwrap().current_hp, 1000.);
    assert_eq!(sim.turn_log.len(),1);
    assert!(sim.strict.ultimate.is_none());
    assert!(!sim.world.scheduler.continuous_action_hold());
}

#[test]
fn fake_skill_pending_ultra_defers_queued_ultimate_until_real_action() {
    for pending in [false, true] {
        let mut sim = battle(71);
        sim.world.entity_hold_turn_skills.entry("hero".into()).or_default().insert("Skill02".into());
        if pending {
            sim.skill_sets.get_mut("hero").unwrap().pending_ultra_skills.insert("Skill02".into());
        }
        let open = next(&mut sim);
        sim.submit_strict(&open.anchor, &Command::Wait).unwrap();
        let primary = next(&mut sim);
        let skill = primary.legal.iter().find(|c| matches!(c, Command::Cast { kind:ActionKind::Skill,.. })).unwrap();
        sim.submit_strict(&primary.anchor, skill).unwrap();
        let menu = next(&mut sim);
        assert_eq!(menu.anchor.window, Window::Continuous);
        assert_eq!(menu.legal.iter().any(|c| matches!(c, Command::Cast {kind:ActionKind::Ultimate,..})), !pending);
        if pending {
            assert!(sim.request_ultimate("hero", None));
            assert_eq!(sim.drain_scheduler().unwrap(), 0);
            assert_eq!(sim.world.get_entity("hero").unwrap().energy, 100.);
            let basic = menu.legal.iter().find(|c| matches!(c, Command::Cast {kind:ActionKind::Basic,..})).unwrap();
            sim.submit_strict(&menu.anchor, basic).unwrap();
            assert_eq!(sim.drain_scheduler().unwrap(), 1);
            assert_eq!(sim.world.get_entity("hero").unwrap().energy, 0.);
        }
    }
}

#[test]
fn target_select_restrict_ignores_empty_dead_target_during_continuous_hold() {
    let mut sim = battle(71);
    sim.world.bundle_mut().load_ability_value(
        "taunt_restrict",
        &json!({
            "Modifiers": {
                "MRestrict": {
                    "TargetSelectRestrictType": "EnemySelect",
                    "TargetSelectRestrict": {"$type":"RPG.GameCore.TargetAlias","Alias":"AbilityTargetEntity"}
                }
            }
        }),
    );
    sim.world
        .execute_tasks(
            &[json!({
                "$type": "RPG.GameCore.AddModifier",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                "ModifierName": {"Value": "MRestrict"}
            })],
            &mut ExecutionContext::new("hero", "taunt_restrict"),
        )
        .unwrap();
    sim.set_skill_use_type("hero", "Skill01", "UIButtonClick");
    sim.world
        .entity_hold_turn_skills
        .entry("hero".into())
        .or_default()
        .insert("Skill02".into());
    let opening = next(&mut sim);
    sim.submit_strict(&opening.anchor, &Command::Wait).unwrap();
    let _primary = next(&mut sim);
    sim.strict.decision = None;
    sim.world.scheduler.acquire_continuous_action_hold();
    sim.remember_control_target("hero", "Skill02", &["target2".into()]);
    sim.world.get_entity_mut("target2").unwrap().current_hp = 0.0;
    let menu = next(&mut sim);
    assert_eq!(menu.anchor.window, Window::Continuous);
    assert!(menu.legal.iter().any(|cmd| matches!(
        cmd,
        Command::Cast {
            kind: ActionKind::Basic,
            targets,
            ..
        } if targets == &["target3"]
    )), "{menu:?}");
}

#[test]
fn menu_probes_discard_draws_errors_and_invasion_counters() {
    let mut sim = battle(71);
    sim.world.invasion_monster_rules.insert(0, vec![true, false]);
    let skills = sim.skill_sets.get_mut("hero").unwrap();
    skills.skill_usable_conditions.insert(
        "Skill03".into(),
        vec![
            json!({"$type":"DNILHDGHLGL", "TargetType":{"Alias":"AllDarkTeam"}}),
            json!({"$type":"RPG.GameCore.ByRandomChance", "Chance":0.5}),
        ],
    );
    for pause in [false, true] {
        let mut branch = sim.clone();
        branch.world.pause_random_chances(pause).unwrap();
        branch.world.set_random_script(vec![0.25]).unwrap();
        let error = branch.advance_strict(5).unwrap_err();
        let expected = if pause {
            "unsupported random continuation"
        } else {
            "stochastic UsableConditions"
        };
        assert!(error.contains(expected), "{error}");
        assert_eq!(branch.world.remaining_random_script(), Some(1));
        assert!(branch.world.invasion_spawn_counts.borrow().is_empty());
        assert!(branch.world.invasion_target_cache.borrow().is_empty());
        assert!(branch.world.random_error().is_none());
        assert_eq!(branch.world.random_cursor(), 0);
        assert!(branch.world.pending_random().is_none());
    }

    // A later predicate error must also roll back earlier reads with side effects.
    let skills = sim.skill_sets.get_mut("hero").unwrap();
    skills.skill_usable_conditions.get_mut("Skill03").unwrap()[1] =
        json!({"$type":"UnknownMenuPredicate"});
    for seed in [Some(71), None] {
        let mut branch = sim.clone();
        branch.world.set_free_run_rng_seed(seed);
        let error = branch.advance_strict(5).unwrap_err();
        assert!(error.contains("UnknownMenuPredicate"), "{error}");
        assert!(branch.world.invasion_spawn_counts.borrow().is_empty());
        assert!(branch.world.invasion_target_cache.borrow().is_empty());
    }
}

#[test]
fn mixed_bp_payment_is_atomic_and_reported_once() {
    let mut sim = battle(71);
    sim.world.sp.current_sp = 1;
    sim.world.sp.record_history = true;
    sim.world.entity_boost_points.insert("hero".into(), 2.);
    sim.skill_sets.get_mut("hero").unwrap().skill_sp_delta = -3;
    let before = format!("{:?}", sim.world);
    assert!(!sim.world.consume_sp_with_boost("hero", 4, "Skill"));
    assert_eq!(
        sim.world.pay_sp_with_boost("hero", 0, "Skill"),
        Some((0, 0))
    );
    assert_eq!(format!("{:?}", sim.world), before);

    let opening = next(&mut sim);
    let wait = sim.submit_strict(&opening.anchor, &Command::Wait).unwrap();
    assert_eq!(wait.phase, ReceiptPhase::Wait);
    assert_eq!(
        (wait.bp_spent, wait.boost_spent, wait.energy_spent),
        (0, 0, 0.)
    );
    assert_eq!(wait.dmg_log_start, wait.dmg_log_end);
    assert!(wait.completed && wait.ability.is_none() && wait.executed_targets.is_none());

    let menu = next(&mut sim);
    let skill = Command::Cast {
        actor: "hero".into(),
        kind: ActionKind::Skill,
        skill_key: "Skill02".into(),
        targets: vec!["hero".into()],
    };
    let receipt = sim.submit_strict(&menu.anchor, &skill).unwrap();
    assert_eq!(receipt.phase, ReceiptPhase::Resolved);
    assert_eq!((receipt.bp_spent, receipt.boost_spent), (1, 2));
    assert_eq!(receipt.ability.as_deref(), Some("boost"));
    assert_eq!(receipt.executed_targets.unwrap(), ["hero"]);
    assert_eq!(sim.world.entity_boost_points["hero"], 0.);
    assert_eq!(sim.world.sp.current_sp, 0);
    assert_eq!(sim.world.sp.total_consumed, 1);
    assert_eq!(sim.world.sp.history.len(), 1);
    assert_eq!(
        sim.submit_strict(&menu.anchor, &skill),
        Err(Reject::WrongAnchor)
    );
    assert_eq!(sim.world.sp.history.len(), 1);
}

#[test]
fn forks_preserve_order_and_distinct_same_av_windows() {
    let mut sim = battle(71);
    let open = next(&mut sim);
    let burst = open
        .legal
        .iter()
        .find(|c| {
            matches!(
                c,
                Command::Cast {
                    kind: ActionKind::Ultimate,
                    ..
                }
            )
        })
        .unwrap();
    let play = |mut branch: TurnSimulator, cmd: &Command| {
        let first = branch.submit_strict(&open.anchor, cmd).unwrap();
        let d = next(&mut branch);
        let av = branch.world.current_av;
        let hit = d.legal.iter().find(|c| matches!(c, Command::Cast {kind:ActionKind::Basic,targets,..} if targets == &["target3"])).unwrap();
        let second = branch.submit_strict(&d.anchor, hit).unwrap();
        let follow = next(&mut branch);
        if cmd == &Command::Wait {
            assert_eq!(branch.world.current_av, av);
            assert_ne!(follow.anchor, d.anchor);
            assert_eq!(follow.anchor.window, Window::AfterAction);
        }
        assert_eq!(branch.turn_log.last().unwrap().targets, ["target3"]);
        (
            first,
            second,
            follow,
            branch.world.random_events(),
            branch.world.current_av,
        )
    };
    let a = play(sim.clone(), burst);
    let b = play(sim.clone(), &Command::Wait);
    assert_ne!(a, b);
    assert_eq!(b, play(sim.clone(), &Command::Wait));
    assert_eq!(a, play(sim.clone(), burst));
    let mut replay = battle(71);
    assert_eq!(next(&mut replay), open);
    assert_eq!(a, play(replay, burst));
    assert!(sim.turn_log.is_empty());
}

#[test]
fn equal_coordinates_and_commands_cannot_cross_insert_sources() {
    let mut root = battle(71);
    root.auto_ult = false;
    let insert = |tag: &str| {
        json!({
            "$type": "RPG.GameCore.TurnInsertAction", "SkillType": "ControlSkill01",
            "CustomTags": [{"Value":tag}]
        })
    };
    let enqueue = |sim: &mut TurnSimulator, ability: &str, tag: &str| {
        let mut ctx = ExecutionContext::new("hero", ability);
        sim.world.execute_tasks(&[insert(tag)], &mut ctx).unwrap();
    };
    let mut a = root.clone();
    enqueue(&mut a, "source-a", "a");
    let first = next(&mut a);
    assert_eq!(first.anchor.window, Window::Insert);
    let cmd = &first.legal[0];
    let mut bare = first.anchor.clone();
    bare.source = None;
    assert_eq!(a.submit_strict(&bare, cmd), Err(Reject::WrongAnchor));
    assert_eq!(a.decision(), Some(&first));
    let roundtrip: Anchor =
        serde_json::from_slice(&serde_json::to_vec(&first.anchor).unwrap()).unwrap();
    let cross_check = |mut b: TurnSimulator| {
        let other = next(&mut b);
        let mut coordinates = other.anchor.clone();
        coordinates.source = None;
        assert_eq!(coordinates, bare);
        assert_eq!(other.legal, first.legal);
        assert_eq!(b.submit_strict(&roundtrip, cmd), Err(Reject::WrongAnchor));
        assert_eq!(b.decision(), Some(&other));
        assert!(b.submit_strict(&other.anchor, cmd).unwrap().completed);
    };
    for (ability, tag) in [("source-b", "b"), ("source-b", "a"), ("source-a", "b")] {
        let mut b = root.clone();
        enqueue(&mut b, ability, tag);
        cross_check(b);
    }
    let mut second_task = root.clone();
    second_task
        .world
        .execute_tasks(
            &[json!({"$type":"RPG.GameCore.WaitSecond"}), insert("a")],
            &mut ExecutionContext::new("hero", "source-a"),
        )
        .unwrap();
    cross_check(second_task);
    for cancelled in ["source-a", "other"] {
        let mut b = root.clone();
        enqueue(&mut b, cancelled, "a");
        assert_eq!(b.world.scheduler.abort_pending_actions(None, "a"), 1);
        enqueue(&mut b, "source-a", "a");
        if cancelled == "source-a" {
            cross_check(b);
        } else {
            // An unrelated cancelled enqueue changes the scheduler id, not this source.
            assert_eq!(next(&mut b), first);
        }
    }
    assert!(a.submit_strict(&roundtrip, cmd).unwrap().completed);
}

#[test]
fn insert_source_uses_static_listener_even_after_its_modifier_is_removed() {
    use crate::scheduler::InsertListener;
    let mut root = battle(71);
    let callbacks=["OnBeforeAction", "OnAfterAction"].map(|event|json!({
        "Event":event,"CallbackConfig":[{"$type":"RPG.GameCore.TurnInsertAction", "SkillType":"ControlSkill01"}]
    }));
    root.world
        .bundle_mut()
        .load_global_modifier_value("watch", &json!({"_CallbackList":callbacks}));
    let uid = root
        .world
        .grant_modifier_simple("hero", "hero", "watch")
        .unwrap()
        .unwrap();
    let fire = |event: &str| {
        let mut sim = root.clone();
        let mut ctx = ExecutionContext::new("hero", "trigger");
        sim.world
            .dispatch_event(event, Some("hero"), &mut ctx)
            .unwrap();
        assert_eq!(ctx.listener_site, None);
        sim.world.destroy_modifier_with_lifecycle(uid).unwrap();
        let d = next(&mut sim);
        let Some(SourceAnchor::Insert(source)) = &d.anchor.source else {
            panic!("missing insert site")
        };
        assert_eq!(source.site.modifier.as_deref(), Some("watch"));
        assert_eq!(source.site.ability, None);
        assert_eq!(source.site.path, [0]);
        (sim, d)
    };
    let (_, a) = fire("OnBeforeAction");
    let (mut second, b) = fire("OnAfterAction");
    assert_eq!(a.legal, b.legal);
    assert!(
        matches!(a.anchor.source.as_ref(),Some(SourceAnchor::Insert(s)) if s.site.callback==Some(InsertListener::Callback(0)))
    );
    assert!(
        matches!(b.anchor.source.as_ref(),Some(SourceAnchor::Insert(s)) if s.site.callback==Some(InsertListener::Callback(1)))
    );
    assert_eq!(
        second.submit_strict(&a.anchor, &a.legal[0]),
        Err(Reject::WrongAnchor)
    );
}

#[test]
fn unknown_followup_active_predicate_is_not_an_abort_in_strict_mode() {
    use crate::priority_table::{ActionScheduleCategory, FollowUpPhase};
    use crate::vm::executor::ScheduledPayload;
    let mut sim = battle(71);
    sim.auto_ult = false;
    sim.schedule_followup_ability(
        "hero",
        "attack",
        vec!["target2".into()],
        ActionScheduleCategory::FollowUp,
        FollowUpPhase::Normal,
        None,
    );
    let ScheduledPayload::Ability {
        active_predicate, ..
    } = sim.world.scheduled_payloads.values_mut().next().unwrap()
    else {
        unreachable!()
    };
    *active_predicate = Some(json!({"$type":"RPG.GameCore.UnknownPredicate"}));
    let mut legacy = sim.clone();
    legacy.drain_scheduler().unwrap();
    assert!(legacy.turn_log.is_empty());
    let gap = sim.advance_strict(5).unwrap_err();
    for tag in ["hero", "attack", "ActivePredicate", "UnknownPredicate"] {
        assert!(gap.contains(tag), "{gap}");
    }
    assert_eq!(sim.advance_strict(5), Err(gap));
    assert!(sim.decision().is_none());
}

#[test]
fn mode_stops_after_clock_change_before_turn_begin() {
    let mut sim = battle(71);
    sim.world.get_entity_mut("hero").unwrap().energy = 0.0;
    assert!(sim
        .advance_strict_until(5, |s| s.world.global_action_delay > 0.0)
        .unwrap()
        .is_none());
    let av = sim.world.current_av;
    assert_eq!(sim.world.current_turn_id, 0);
    assert!(sim.world.current_turn_entity.is_none());
    assert_eq!(next(&mut sim).anchor.turn, 1);
    assert_eq!(sim.world.current_av, av);
}

fn check_opening_bounces(
    exploration: &mut TurnSimulator,
    direct: &TurnSimulator,
    expected: &Decision,
) {
    exploration.world.pause_bounces(true).unwrap();
    for shot in 0..20 {
        let Advance::Chance(point) = exploration.advance_strict(140).unwrap() else {
            panic!("expected a bounce")
        };
        assert_eq!(point.id.ability, "Avatar_Sparxie_00_Skill04_Phase02");
        assert_eq!(point.id.kind, crate::vm::random::RandomKind::Bounce);
        assert_eq!(point.id.occurrence, shot);
        assert_eq!(point.cursor, exploration.world.random_cursor());
        assert_eq!(point.candidates.len(), 3);
        assert!(point.candidates.iter().all(|c| c.probability == 1. / 3.));
        assert!(exploration.decision().is_none());
        assert!(exploration.world.in_elation_time);
        assert_eq!(exploration.world.scheduler.action_frame_depth, 1);
        if shot == 7 {
            let hits = exploration.world.damage_log.len();
            let tasks = exploration.world.task_count;
            for choice in &point.candidates {
                let mut branch = exploration.clone();
                assert_eq!(
                    branch
                        .resume_strict(&point.id, Some(&choice.value))
                        .unwrap(),
                    None
                );
                assert_eq!(branch.world.damage_log.len(), hits + 1);
                assert_eq!(
                    branch.world.damage_log.last().unwrap().target_id,
                    choice.value
                );
                assert_eq!(branch.world.random_cursor(), point.cursor + 1);
                assert!(
                    matches!(branch.advance_strict(140).unwrap(),Advance::Chance(p) if p.id.occurrence == shot+1)
                );
                assert_eq!(branch.turn_log.len(), exploration.turn_log.len());
            }
            assert_eq!(exploration.world.task_count, tasks);
            assert_eq!(exploration.world.damage_log.len(), hits);
            assert_eq!(exploration.world.pending_random(), Some(point.clone()));
        }
        assert_eq!(exploration.resume_strict(&point.id, None).unwrap(), None);
    }
    check_natural_tail(exploration, direct, expected);
    exploration.world.pause_bounces(false).unwrap();
}

fn check_natural_tail(
    exploration: &mut TurnSimulator,
    direct: &TurnSimulator,
    expected: &Decision,
) {
    assert_eq!(next(exploration), *expected);
    assert_eq!(exploration.world.task_count, direct.world.task_count);
    assert_eq!(
        exploration.world.random_events(),
        direct.world.random_events()
    );
    assert_eq!(
        serde_json::to_value(&exploration.turn_log).unwrap(),
        serde_json::to_value(&direct.turn_log).unwrap()
    );
    let hits = |sim: &TurnSimulator| {
        sim.world
            .damage_log
            .iter()
            .map(|r| (r.target_id.clone(), r.breakdown.final_damage))
            .collect::<Vec<_>>()
    };
    assert_eq!(hits(exploration), hits(direct));
    assert_eq!(exploration.world.scheduler.action_frame_depth, 0);
    assert_eq!(
        exploration.world.in_elation_time,
        direct.world.in_elation_time
    );
}

fn check_opening_crits(mut paused: TurnSimulator, direct: &TurnSimulator, expected: &Decision) {
    paused.world.pause_crits(true).unwrap();
    let mut draws = 0;
    loop {
        let Advance::Chance(point) = paused.advance_strict(140).unwrap() else {
            break;
        };
        assert_eq!(point.id.kind, crate::vm::random::RandomKind::Crit);
        assert_eq!(point.cursor, paused.world.random_cursor());
        assert_eq!(point.id.actor, "UID_1511");
        if draws < 3 {
            assert_eq!(point.id.ability, "Avatar_Nihilux_10_Skill04_Phase02");
            assert!(!paused.world.in_after_attack);
        } else {
            assert_eq!(point.id.ability, "Avatar_Pearl_00_Skill04_Phase02");
            assert!(paused.world.in_after_attack);
        }
        if draws == 0 || draws == 3 {
            let hits = paused.world.damage_log.len();
            let logs = paused.turn_log.len();
            let tasks = paused.world.task_count;
            println!("opening crit {point:?} hits={hits} logs={logs} tasks={tasks}");
            assert!(paused.world.in_elation_time);
            assert_eq!(paused.world.scheduler.action_frame_depth, 1);
            assert!(matches!(
                paused.resume_strict(&point.id, Some("0")),
                Err(Reject::Illegal(_))
            ));
            for choice in ["true", "false"] {
                let mut branch = paused.clone();
                assert_eq!(branch.resume_strict(&point.id, Some(choice)).unwrap(), None);
                assert_eq!(branch.world.random_cursor(), point.cursor + 1);
                assert_eq!(branch.world.damage_log.len(), hits + 1);
                assert_eq!(branch.turn_log.len(), logs);
                let hit = branch.world.damage_log.last().unwrap();
                assert_eq!(Some(&hit.target_id), point.id.target.as_ref());
                assert_eq!(hit.breakdown.is_crit, choice == "true");
                assert!(
                    matches!(branch.advance_strict(140).unwrap(),Advance::Chance(p) if p.id.target != point.id.target)
                );
            }
            assert_eq!(paused.world.pending_random(), Some(point.clone()));
            assert_eq!(paused.world.damage_log.len(), hits);
            assert_eq!(paused.world.task_count, tasks);
        }
        if draws == 2 {
            let mut natural = paused.clone();
            natural.world.pause_crits(false).unwrap();
            assert_eq!(natural.world.pending_random(), Some(point.clone()));
            assert_eq!(natural.resume_strict(&point.id, None).unwrap(), None);
            check_natural_tail(&mut natural, direct, expected);
        }
        assert_eq!(paused.resume_strict(&point.id, None).unwrap(), None);
        draws += 1;
    }
    assert_eq!(draws, 6);
    assert!(!paused.world.in_after_attack);
    check_natural_tail(&mut paused, direct, expected);
}

fn axis480_data() -> (crate::axis::BattleInput, hsr_data::GameDataLoader) {
    let root = std::path::PathBuf::from(std::env::var_os("HSR_AXIS_DATA").unwrap());
    let index = hsr_data::AbilityIndex::load_with_cache(&root, None).unwrap();
    let loader = hsr_data::GameDataLoader::with_ability_index(root, index.into());
    let input = serde_json::from_str(include_str!(
        "../../../examples/axis480-peak-12-extreme-max.json"
    ))
    .unwrap();
    (input, loader)
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data; set HSR_AXIS_DATA"]
fn axis480_first_decision() {
    let (input, mut loader) = axis480_data();
    for seed in [71, 99] {
        let mut sim = input.build(&mut loader, seed).unwrap();
        let mut exploration = sim.clone();
        sim.world.require_natural_rng().unwrap();
        let advance = sim.advance_strict(input.max_turns);
        println!("seed={seed} prefix=[] av={} tasks={} BP={} cursor={} first={:?} events={} boundary={advance:?}", sim.world.current_av,sim.world.task_count,sim.world.sp.current_sp,sim.world.random_cursor(),sim.world.random_events().first(),sim.turn_log.len());
        let Advance::Decision(menu) = advance.unwrap() else {
            panic!("no decision")
        };
        assert_eq!(menu.anchor.window, Window::Insert);
        assert_eq!(menu.anchor.actor, "UID_1501");
        assert_eq!(sim.decision(), Some(&menu));
        let cast = |kind| {
            menu.legal.iter().find(|c| matches!(c, Command::Cast { kind:k, targets,..} if *k == kind && targets == &["Monster_503501202"])).unwrap()
        };
        let run = |cmd: &Command| {
            let mut branch = sim.clone();
            let receipt = branch.submit_strict(&menu.anchor, cmd).unwrap();
            assert_eq!(&receipt.command, cmd);
            let Advance::Decision(d) = branch.advance_strict(input.max_turns).unwrap() else {
                panic!("expected a second decision")
            };
            (
                receipt,
                d,
                branch.world.current_av,
                branch.world.random_events(),
            )
        };
        let basic = run(cast(ActionKind::Basic));
        let skill = run(cast(ActionKind::Skill));
        println!(
            "seed={seed} basic={:?} next={:?}; skill={:?} next={:?} draws={:?}",
            basic.0,
            basic.1.anchor,
            skill.0,
            skill.1,
            skill.3.last()
        );
        assert_eq!(skill.1.anchor.window, Window::Continuous);
        let Some(SourceAnchor::Insert(parent)) = &menu.anchor.source else {
            panic!("missing opening insert")
        };
        assert_eq!(
            skill.1.anchor.source,
            Some(SourceAnchor::Continuous {
                insert: Some(parent.clone()),
                step: 1
            })
        );
        assert_eq!(skill.1.legal.len(), 2);
        assert!(skill.1.legal.iter().all(
            |c| matches!(c, Command::Cast { targets,.. } if targets == &["Monster_503501202"])
        ));
        assert_eq!(skill.2, sim.world.current_av);
        assert_eq!(skill, run(cast(ActionKind::Skill)));
        assert_eq!(basic, run(cast(ActionKind::Basic)));
        assert_eq!(sim.decision(), Some(&menu));

        check_opening_crits(exploration.clone(), &sim, &menu);
        check_opening_bounces(&mut exploration, &sim, &menu);
        exploration.world.pause_random_configs(true).unwrap();
        let pending = exploration
            .submit_strict(&menu.anchor, cast(ActionKind::Skill))
            .unwrap();
        assert!(!pending.completed);
        let Advance::Chance(point) = exploration.advance_strict(input.max_turns).unwrap() else {
            panic!("expected a live draw")
        };
        assert_eq!(point.id.ability, "Avatar_Sparxie_00_Skill02_Phase02");
        assert_eq!(point.candidates[0].probability, 3. / 28.);
        assert_eq!(point.cursor, sim.world.random_cursor());
        assert_eq!(exploration.world.random_events(), sim.world.random_events());
        assert_eq!(exploration.turn_log.len(), sim.turn_log.len());
        assert_eq!(exploration.world.scheduler.action_frame_depth, 1);
        assert!(exploration.world.in_insert_action);
        assert!(exploration.decision().is_none());
        let count = exploration.world.task_count;
        let taunt = |s: &TurnSimulator| {
            s.world
                .modifier_engine
                .get_owner_modifier_uids("UID_1501", Some("MAvatar_Sparxie_00_Skill02_Taunt"))
        };
        let ids = taunt(&exploration);
        assert_eq!(ids.len(), 1);
        assert!(matches!(
            exploration.resume_strict(&point.id, Some("not a branch")),
            Err(Reject::Illegal(_))
        ));
        assert_eq!(exploration.world.pending_random(), Some(point.clone()));
        assert_eq!(exploration.world.task_count, count);
        let resume = |choice: Option<&str>| {
            let mut branch = exploration.clone();
            let receipt = branch.resume_strict(&point.id, choice).unwrap().unwrap();
            assert!(receipt.completed);
            let d = next(&mut branch);
            assert_eq!(taunt(&branch), ids);
            let wrong_target = Command::Cast {
                actor: "UID_1501".into(),
                kind: ActionKind::Basic,
                skill_key: "Skill11".into(),
                targets: vec!["Monster_503202201_1".into()],
            };
            assert!(matches!(
                branch.submit_strict(&d.anchor, &wrong_target),
                Err(Reject::Illegal(_))
            ));
            assert_eq!(branch.decision(), Some(&d));
            assert_eq!(branch.world.scheduler.action_frame_depth, 0);
            assert_eq!(branch.world.random_cursor(), point.cursor + 1);
            assert_eq!(branch.turn_log.len(), sim.turn_log.len() + 1);
            let pool = [1534702343, -361545546, -84723498]
                .map(|key| branch.world.entity_dynamics.get_str("UID_1501", key));
            (
                (
                    receipt,
                    d,
                    branch.world.current_av,
                    branch.world.random_events(),
                ),
                pool,
                branch.world.task_count,
            )
        };
        let grand = resume(Some("0"));
        let minor = resume(Some("1"));
        assert_eq!(grand.1, [Some(2.), Some(25.), Some(1.)]);
        assert_eq!(minor.1, [Some(3.), Some(24.), Some(1.)]);
        assert_eq!(minor, resume(Some("1")));
        assert_eq!(grand, resume(Some("0")));
        assert_eq!(resume(None).0, skill);
        assert_eq!(exploration.world.task_count, count);
        assert_eq!(exploration.world.random_cursor(), point.cursor);
        println!(
            "seed={seed} pending={point:?} tasks={count} resumed grand/minor pool={:?}/{:?}",
            grand.1, minor.1
        );
    }
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data; set HSR_AXIS_DATA"]
fn silverwolf_480_one_more_waits_for_each_button_and_keeps_one_insert_tail() {
    use crate::vm::random::RandomKind;
    let (input, mut loader) = axis480_data();
    let steps = &axis_sources::peak_verdict()[..8];
    let mut direct = input.build(&mut loader, 71).unwrap();
    for step in &steps[..4] {
        assert_eq!(next(&mut direct).anchor, step.anchor);
        direct.submit_strict(&step.anchor, &step.command).unwrap();
    }
    let mut paused = direct.clone();
    paused.world.pause_bounces(true).unwrap();
    paused.world.pause_random_configs(true).unwrap();
    let log_len = paused.turn_log.len();
    let actor = "UID_1506";
    let read = |s: &TurnSimulator, key| {
        s.world
            .entity_dynamics
            .get_str(actor, crate::expr::dotnet_hash(key))
            .unwrap()
    };
    let Some(SourceAnchor::Insert(parent)) = &steps[4].anchor.source else {
        panic!("missing Pearl insert")
    };
    for (i, step) in steps[4..].iter().enumerate() {
        let d = next(&mut paused);
        assert_eq!(d, next(&mut direct));
        assert_eq!(d.anchor, step.anchor);
        assert_eq!(paused.turn_log.len(), log_len);
        let tag = &paused.paused_insert_action.as_ref().unwrap().custom_tags;
        assert_eq!(tag, &["Pearl_Skill03_ExtraTurn"]);
        println!(
            "{} {:?} cursor={} insert={tag:?} mapped={:?}",
            d.anchor.occurrence,
            d.anchor.window,
            paused.world.random_cursor(),
            d.confirmation
        );
        if i > 0 {
            assert_eq!(d.legal, [Command::Confirm]);
            assert_eq!(d.anchor.window, Window::Confirm);
            assert_eq!(
                d.anchor.source,
                Some(SourceAnchor::Confirm {
                    insert: Some(parent.clone()),
                    step: 0,
                    press: i
                })
            );
            let cursor = paused.world.random_cursor();
            for invalid in [&Command::Wait, d.confirmation.as_ref().unwrap()] {
                assert!(matches!(
                    paused.submit_strict(&d.anchor, invalid),
                    Err(Reject::Illegal(_))
                ));
            }
            assert_eq!(paused.decision(), Some(&d));
            assert_eq!(paused.world.random_cursor(), cursor);
            assert!(paused.world.scheduler.continuous_action_hold());
            assert!(paused.world.in_insert_action);
            assert_eq!(paused.world.pending_use_skill_one_more[actor].len(), 1);
            assert_eq!(
                read(&paused, "Skill11_Shoot_LeftCount"),
                [66., 32., 0.][i - 1]
            );
            assert_eq!(read(&paused, "Skill11_Item_LeftCount"), (3 - i) as f64);
        }
        let expected = direct.submit_strict(&step.anchor, &step.command).unwrap();
        if let Some(Command::Cast { skill_key, .. }) = &d.confirmation {
            assert_eq!(
                expected.ability.as_ref(),
                direct.skill_sets[actor]
                    .skill_abilities_by_key
                    .get(skill_key)
            );
        }
        assert_eq!(expected.confirmation, d.confirmation);
        assert_eq!(expected.action, 13);
        let mut receipt = paused.submit_strict(&step.anchor, &step.command).unwrap();
        let mut draws = 0;
        while !receipt.completed {
            let Advance::Chance(point) = paused.advance_strict(input.max_turns).unwrap() else {
                panic!("a draw must precede the button")
            };
            assert_eq!(paused.turn_log.len(), log_len);
            assert_eq!(paused.world.scheduler.action_frame_depth, 1);
            assert!(paused.decision().is_none());
            if i == 0 && point.id.kind == RandomKind::RandomConfig {
                println!("first item {point:?}");
                assert_eq!(draws, 34);
                for (choice, key) in [("2", "Skill14"), ("1", "Skill13"), ("0", "Skill12")] {
                    let mut branch = paused.clone();
                    let done = branch
                        .resume_strict(&point.id, Some(choice))
                        .unwrap()
                        .unwrap();
                    assert!(done.completed);
                    let menu = next(&mut branch);
                    assert_eq!(menu.anchor, steps[5].anchor);
                    assert!(
                        matches!(&menu.confirmation, Some(Command::Cast{skill_key,..}) if skill_key==key)
                    );
                    let confirm = branch
                        .submit_strict(&menu.anchor, &Command::Confirm)
                        .unwrap();
                    assert_eq!(confirm.confirmation, menu.confirmation);
                    assert!(!confirm.completed);
                    assert_eq!(branch.turn_log.len(), log_len);
                    assert_eq!(branch.world.random_cursor(), point.cursor + 1);
                    assert_eq!(paused.world.pending_random(), Some(point.clone()));
                }
            }
            receipt = paused.resume_strict(&point.id, None).unwrap().unwrap();
            draws += 1;
        }
        assert_eq!(draws, [35, 35, 33, 0][i]);
        assert_eq!(receipt, expected);
        assert_eq!(paused.world.task_count, direct.world.task_count);
        assert_eq!(paused.world.random_events(), direct.world.random_events());
    }
    assert_eq!(paused.turn_log.len(), log_len + 1);
    assert_eq!(
        paused.turn_log.last().unwrap().ability_name,
        "Avatar_SilverWolf999_00_Skill11_Entry"
    );
    assert!(!paused.world.scheduler.continuous_action_hold());
    assert!(!paused.world.in_insert_action);
    assert!(paused.paused_insert_action.is_none());
    assert!(paused.world.pending_use_skill_one_more[actor].is_empty());
    let after = next(&mut paused);
    assert_eq!(after, next(&mut direct));
    assert_eq!(after.anchor.window, Window::Insert);
    let Some(SourceAnchor::Insert(rank)) = &after.anchor.source else {
        panic!("missing Rank02 insert")
    };
    assert_eq!(rank.site.ability, None);
    assert_eq!(
        rank.site.callback,
        Some(crate::scheduler::InsertListener::DynamicValue {
            watch: 0,
            range: 0,
            event: crate::scheduler::RangeEvent::OnChange,
        })
    );
    assert_eq!(rank.site.path, [2, 0, 0]);
    assert_eq!(
        paused.paused_insert_action.as_ref().unwrap().custom_tags,
        ["SilverWolf999_Rank02"]
    );
    assert_eq!(
        serde_json::to_value(&paused.turn_log).unwrap(),
        serde_json::to_value(&direct.turn_log).unwrap()
    );
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data; set HSR_AXIS_DATA"]
fn nihilux_480_interleaved_ultimate_keeps_the_enemy_cursor_and_pays_once() {
    use crate::vm::random::RandomKind;
    let (input, mut loader) = axis480_data();
    let steps = axis_sources::peak_timeout();
    let mut direct = input.build(&mut loader, 71).unwrap();
    for step in &steps[..11] {
        assert_eq!(next(&mut direct).anchor, step.anchor);
        direct.submit_strict(&step.anchor, &step.command).unwrap();
    }
    let step = &steps[11];
    assert_eq!(next(&mut direct).anchor, step.anchor);
    let mut paused = direct.clone();
    let expected = direct.submit_strict(&step.anchor, &step.command).unwrap();
    let pre = paused.turn_log.len();
    paused.world.pause_bounces(true).unwrap();
    paused.world.pause_crits(true).unwrap();
    let mut receipt = paused.submit_strict(&step.anchor, &step.command).unwrap();
    let mut bounces = 0;
    while !receipt.completed {
        let Advance::Chance(point) = paused.advance_strict(input.max_turns).unwrap() else {
            panic!("expected a draw before the next enemy action")
        };
        assert_eq!(point.id.actor, "UID_1511");
        assert_eq!(point.id.ability, "Avatar_Nihilux_10_Skill03_Phase02");
        assert_eq!(point.id.kind, RandomKind::Bounce);
        assert_eq!(receipt.phase, ReceiptPhase::InSkill);
        assert_eq!(receipt.energy_spent, 8.);
        assert_eq!(receipt.energy_before, Some(8.));
        assert_eq!(receipt.energy_after, Some(0.));
        assert_eq!(receipt.dmg_log_end, paused.world.damage_log.len());
        assert_eq!(pre, paused.turn_log.len());
        assert_eq!(paused.world.scheduler.action_frame_depth, 1);
        assert_eq!(
            paused.world.current_turn_entity.as_deref(),
            Some(step.anchor.actor.as_str())
        );
        assert!(paused.enemy_sub_action_pending(&step.anchor.actor));
        assert_eq!(receipt.action, step.anchor.action + 1);
        if bounces == 0 {
            println!(
                "interleaved ultimate {point:?} energy={:?}",
                receipt.energy_after
            );
            let mut branch = paused.clone();
            branch
                .resume_strict(&point.id, Some(&point.candidates[1].value))
                .unwrap();
            assert_eq!(branch.world.random_cursor(), point.cursor + 1);
            assert_eq!(paused.world.pending_random(), Some(point.clone()));
            assert_eq!(paused.world.random_cursor(), point.cursor);
        }
        bounces += 1;
        receipt = paused.resume_strict(&point.id, None).unwrap().unwrap();
    }
    assert_eq!(receipt, expected);
    assert_eq!(paused.turn_log.len(), pre + 1);
    assert_eq!(bounces, 5);
    paused.world.pause_bounces(false).unwrap();
    paused.world.pause_crits(false).unwrap();
    let menu = next(&mut direct);
    assert_eq!(menu.anchor, steps[12].anchor);
    check_natural_tail(&mut paused, &direct, &menu);
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data; set HSR_AXIS_DATA"]
fn sparxie_480_paid_control_resumes_wolf_listener_before_prize() {
    use crate::vm::random::RandomKind;
    let (input, mut loader) = axis480_data();
    let steps = axis_sources::peak_verdict();
    let mut direct = input.build(&mut loader, 71).unwrap();
    for step in &steps[..17] {
        assert_eq!(next(&mut direct).anchor, step.anchor);
        direct.submit_strict(&step.anchor, &step.command).unwrap();
    }
    let step = &steps[17];
    assert_eq!(next(&mut direct).anchor, step.anchor);
    let mut paused = direct.clone();
    let expected = direct.submit_strict(&step.anchor, &step.command).unwrap();
    let skills = paused.world.continuous_skill_uses;
    let log_len = paused.turn_log.len();
    let spent = paused.world.sp.total_consumed;
    let cursor = paused.world.random_cursor();
    paused.world.pause_random_chances(true).unwrap();
    paused.world.pause_random_configs(true).unwrap();
    let receipt = paused.submit_strict(&step.anchor, &step.command).unwrap();
    assert!(!receipt.completed);
    assert_eq!(receipt.phase, ReceiptPhase::BeforeSkill);
    assert!(receipt.ability.is_none() && receipt.executed_targets.is_none());
    assert_eq!((receipt.bp_spent, receipt.boost_spent), (1, 0));
    assert_eq!((receipt.bp_before, receipt.bp_after), (8, 7));
    let Some(point) = paused.world.pending_random() else {
        panic!("missing BP listener chance")
    };
    println!("BP {receipt:?} point={point:?}");
    assert_eq!(point.id.kind, RandomKind::ByRandomChance);
    assert_eq!(point.cursor, cursor);
    assert_eq!(point.id.actor, "UID_1506");
    assert_eq!(point.id.target.as_deref(), Some("UID_1501"));
    assert_eq!(point.candidates[0].probability, 0.2);
    assert_eq!(paused.world.scheduler.action_frame_depth, 0);
    assert_eq!(paused.turn_log.len(), log_len);
    let paid = paused.world.sp.history.clone();
    let tasks = paused.world.task_count;
    let boxes = |s: &TurnSimulator| {
        s.world
            .scheduler
            .count_pending_actions("UID_1506", "Avatar_SilverWolf999_00_Item_Insert")
    };
    let old_boxes = boxes(&paused);
    assert!(matches!(
        paused.resume_strict(&point.id, Some("0")),
        Err(Reject::Illegal(_))
    ));
    assert_eq!(paused.world.pending_random(), Some(point.clone()));
    assert_eq!(paused.world.sp.history, paid);
    assert_eq!(paused.world.task_count, tasks);
    for choice in [Some("true"), Some("false"), None] {
        let mut branch = paused.clone();
        let mid = branch.resume_strict(&point.id, choice).unwrap().unwrap();
        assert!(!mid.completed);
        assert_eq!(mid.phase, ReceiptPhase::InSkill);
        assert_eq!(mid.ability, expected.ability);
        assert_eq!(mid.executed_targets, expected.executed_targets);
        assert_eq!((mid.bp_spent, mid.boost_spent), (1, 0));
        assert_eq!(branch.world.sp.history, paid);
        assert_eq!(branch.world.scheduler.action_frame_depth, 1);
        assert_eq!(branch.turn_log.len(), log_len);
        let prize = branch.world.pending_random().unwrap();
        assert_eq!(prize.id.kind, RandomKind::RandomConfig);
        assert_eq!(prize.id.ability, "Avatar_Sparxie_00_Skill21_Phase02");
        assert_eq!(prize.cursor, cursor + 1);
        let done = branch.resume_strict(&prize.id, None).unwrap().unwrap();
        assert!(done.completed);
        assert_eq!(done.phase, ReceiptPhase::Resolved);
        assert_eq!((done.bp_spent, done.boost_spent), (1, 0));
        assert_eq!(branch.world.continuous_skill_uses, skills + 1);
        assert_eq!(branch.world.sp.total_consumed, spent + 1);
        assert_eq!(branch.turn_log.len(), log_len + 1);
        assert_eq!(done.action, receipt.action);
        if let Some(value) = choice {
            let won = value == "true";
            assert_eq!(boxes(&branch), old_boxes + usize::from(won));
            assert_eq!(
                branch
                    .world
                    .entity_dynamics
                    .get_str("UID_1506", crate::expr::dotnet_hash("TriggerItemChance")),
                Some(if won { 0.2 * 0.2 } else { 0.2 })
            );
        } else {
            assert_eq!(done, expected);
            let menu = next(&mut direct);
            check_natural_tail(&mut branch, &direct, &menu);
        }
        assert_eq!(paused.world.task_count, tasks);
        assert_eq!(paused.world.sp.history, paid);
        assert_eq!(paused.world.pending_random(), Some(point.clone()));
    }
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data; set HSR_AXIS_DATA"]
fn gluttony_480_pauses_after_grabbing_before_hiding_without_restarting_the_enemy() {
    let (input, mut loader) = axis480_data();
    let steps = axis_sources::peak_verdict();
    let mut paused = input.build(&mut loader, 71).unwrap();
    for step in &steps[..34] {
        assert_eq!(next(&mut paused).anchor, step.anchor);
        assert!(
            paused
                .submit_strict(&step.anchor, &step.command)
                .unwrap()
                .completed
        );
    }
    let mut direct = paused.clone();
    let Advance::Decision(menu) = direct.advance_strict(input.max_turns).unwrap() else {
        panic!("expected a cup selection")
    };
    assert_eq!(menu.anchor, steps[34].anchor);
    paused.world.pause_random_configs(true).unwrap();
    let Advance::Chance(point) = paused.advance_strict(input.max_turns).unwrap() else {
        panic!("expected a roll before hiding")
    };
    assert_eq!(
        (point.id.turn, paused.action_seq, point.cursor),
        (5, 37, 385)
    );
    assert_eq!(point.id.ability, "Monster_W5_Gluttony_00_Skill03_Phase02");
    assert_eq!(point.id.path, [0, 0, 11]);
    assert_eq!(point.candidates.len(), 2);
    assert_eq!(paused.world.scheduler.action_frame_depth, 1);
    assert!(!paused.turn_primary_action_done);
    assert_eq!(paused.turn_log.last().unwrap().action_seq, 36);
    let selection = paused.world.target_selections();
    assert_eq!(selection.len(), 1);
    assert_eq!(
        selection[0].candidates[selection[0].selected].entity,
        "UID_1506"
    );
    let cups = ["Monster_503202301_1", "Monster_503203301_1"];
    let hidden = |sim: &TurnSimulator| {
        cups.map(|cup| {
            sim.world.modifier_engine.has_modifier(
                cup,
                "MMonster_W5_Gluttony_00_Part1_Game_Cup",
                None,
            )
        })
    };
    assert_eq!(hidden(&paused), [false, false]);
    let tasks = paused.world.task_count;
    assert!(matches!(
        paused.resume_strict(&point.id, Some("unknown")),
        Err(Reject::Illegal(_))
    ));
    for (i, candidate) in point.candidates.iter().enumerate().rev() {
        let mut branch = paused.clone();
        assert_eq!(candidate.probability, 0.5);
        assert_eq!(
            branch.resume_strict(&point.id, Some(&candidate.value)),
            Ok(None)
        );
        assert_eq!(hidden(&branch), [i == 0, i == 1]);
        assert!(branch.turn_primary_action_done);
        assert_eq!(branch.world.target_selections(), selection);
        assert_eq!(branch.world.random_cursor(), point.cursor + 1);
        assert_eq!(branch.world.scheduler.action_frame_depth, 0);
        assert_eq!(branch.turn_log.len(), paused.turn_log.len() + 1);
        let last = branch.turn_log.last().unwrap();
        assert_eq!(last.action_seq, 37);
        assert_eq!(last.ability_name, "Monster_W5_Gluttony_00_Skill03_Phase01");
        branch.world.pause_random_configs(false).unwrap();
        let Advance::Decision(cup) = branch.advance_strict(input.max_turns).unwrap() else {
            panic!("missing cup window")
        };
        assert_eq!(cup.anchor, menu.anchor);
    }
    assert_eq!(paused.world.pending_random(), Some(point.clone()));
    assert_eq!(paused.world.task_count, tasks);
    assert_eq!(hidden(&paused), [false, false]);
    assert_eq!(paused.resume_strict(&point.id, None), Ok(None));
    paused.world.pause_random_configs(false).unwrap();
    assert_eq!(
        paused.advance_strict(input.max_turns).unwrap(),
        Advance::Decision(menu.clone())
    );
    check_natural_tail(&mut paused, &direct, &menu);
    println!(
        "Enemy {point:?} both forks consumed a single roll; next {:?}",
        menu.anchor
    );
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data; set HSR_AXIS_DATA"]
fn xuanlu_480_outrage_is_not_a_manual_turn_or_a_guessed_target() {
    use crate::axis::{
        session::{Boundary, Session},
        ChallengeOptions, Endgame,
    };
    let (mut input, mut loader) = axis480_data();
    input.stage_id = 420601;
    input.pre_battle = None;
    input.avatars.drain(..3);
    input.endgame = Endgame::ApocalypticShadow(ChallengeOptions {
        group_id: 3024,
        tierce: false,
        selected_buff_id: Some(3111092),
    });
    let mut natural = Session::new(&input, &mut loader, 3301).unwrap();
    let mut paused = natural.fork();
    paused.pause_modifier_chances(true).unwrap();
    let Boundary::Chance(hit) = paused.advance() else {
        panic!("expected Outrage check")
    };
    assert_eq!((hit.cursor, hit.id.path.as_slice()), (0, &[0, 2][..]));
    assert_eq!(hit.id.ability, "Monster_W2_Xuanlu_01_Skill01_Phase02_RL");
    let mut resisted = paused.fork();
    for (branch, choice) in [(&mut paused, None), (&mut resisted, Some("false"))] {
        assert_eq!(branch.resolve_random(&hit.id, choice), Ok(None));
        let Boundary::Chance(poison) = branch.advance() else {
            panic!("expected a separate DoT check")
        };
        assert_eq!((poison.cursor, poison.id.path.as_slice()), (1, &[0, 3][..]));
        assert_eq!(branch.resolve_random(&poison.id, None), Ok(None));
    }
    let Boundary::Unknown(gap) = paused.advance() else {
        panic!("expected forced attack Gap")
    };
    let Boundary::Unknown(direct) = natural.advance() else {
        panic!("expected the same Gap without stops")
    };
    assert_eq!(gap.event, direct.event);
    assert_eq!(gap.unresolved_target, direct.unresolved_target);
    assert_eq!(paused.trace().random, natural.trace().random);
    assert!(paused.prefix().is_empty() && paused.decision().is_none());
    assert!(gap.pending_random.is_none());
    let state = gap.unresolved_target.unwrap();
    assert_eq!((state.id.turn, state.cursor), (3, 2));
    assert_eq!(state.id.actor, "UID_1503");
    assert_eq!(state.selector, "STAT_Crazy");
    assert_eq!(
        state.config["sources"],
        json!([{"modifier":"MCommon_CTRL_Crazy","caster":hit.id.actor,"ability":hit.id.ability}])
    );
    assert!(state.skill.is_empty());
    assert_eq!(
        state.config["bindings"][0]["target_info"]["TargetType"],
        "EnemySelect"
    );
    assert_eq!(
        state.config["bindings"][1]["target_info"]["TargetType"],
        "AllTeamMember"
    );
    assert_eq!(state.candidates.len(), 5);
    assert!(state.candidates.iter().all(|c| c.probability.is_none()));
    let Boundary::Decision(d) = resisted.advance() else {
        panic!("resistance must allow player control")
    };
    assert_eq!((d.anchor.turn, d.anchor.window), (3, Window::Primary));
    let view = resisted.player_view().unwrap();
    let targets = view.target_options("UID_1503", ActionKind::Basic, "Skill01");
    assert_eq!(targets.len(), 5);
    assert!(state
        .candidates
        .iter()
        .all(|c| targets.contains(&std::slice::from_ref(&c.entity))));
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data; set HSR_AXIS_DATA"]
fn mecha_480_taunt_only_restricts_the_hit_players_enemy_selection() {
    use crate::axis::{
        session::{Boundary, Session},
        ChallengeOptions, Endgame,
    };
    let (mut input, mut loader) = axis480_data();
    input.stage_id = 30128011;
    input.pre_battle = None;
    input.avatars.drain(..2);
    input.endgame = Endgame::MemoryOfChaos(ChallengeOptions {
        group_id: 1038,
        tierce: false,
        selected_buff_id: None,
    });
    let steps = axis_sources::moc_upper();
    let mut parent = Session::new(&input, &mut loader, 3301).unwrap();
    for step in &steps[..35] {
        assert!(matches!(parent.advance(),Boundary::Decision(d) if d.anchor==step.anchor));
        parent.submit(step).unwrap();
    }
    let mut direct = parent.fork();
    parent.pause_modifier_chances(true).unwrap();
    let Boundary::Chance(first) = parent.advance() else {
        panic!("expected Taunt check")
    };
    assert_eq!(first.cursor, 26);
    assert_eq!(first.id.target.as_deref(), Some("UID_1511"));
    for hit1 in [true, false] {
        let mut mid = parent.fork();
        let choose = |hit| if hit { Some("true") } else { Some("false") };
        assert_eq!(mid.resolve_random(&first.id, choose(hit1)), Ok(None));
        let Boundary::Chance(second) = mid.advance() else {
            panic!("expected the second Taunt check")
        };
        assert_eq!(second.cursor, 27);
        assert_eq!(second.id.target.as_deref(), Some("UID_1503"));
        for hit2 in [true, false] {
            let mut s = mid.fork();
            assert_eq!(s.resolve_random(&second.id, choose(hit2)), Ok(None));
            for (i, p) in steps.iter().enumerate().take(42).skip(35) {
                let Boundary::Decision(d) = s.advance() else {
                    panic!("expected step {}", i + 1)
                };
                assert_eq!(d.anchor, p.anchor);
                let view = s.player_view().unwrap();
                assert_eq!(
                    view.target_options("UID_1511", ActionKind::Ultimate, "Skill03")[0],
                    ["Monster_1013010", "Monster_2023020"]
                );
                assert_eq!(
                    view.target_options("UID_1503", ActionKind::Ultimate, "Skill03")[0],
                    ["UID_1511"]
                );
                if d.anchor.window == Window::Primary {
                    let actor = &d.anchor.actor;
                    let hit = if actor == "UID_1511" { hit1 } else { hit2 };
                    let basics = view.target_options(actor, ActionKind::Basic, "Skill01");
                    assert_eq!(basics.len(), if hit { 1 } else { 2 });
                    assert_eq!(basics[0], ["Monster_1013010"]);
                    if actor == "UID_1511" {
                        assert_eq!(
                            view.target_options(actor, ActionKind::Skill, "Skill02")[0],
                            ["UID_1503"]
                        );
                    } else {
                        assert_eq!(
                            view.target_options(actor, ActionKind::Skill, "Skill02")[0],
                            ["UID_1511", "UID_1503"]
                        );
                    }
                    let mut alt = p.clone();
                    let Command::Cast { targets, .. } = &mut alt.command else {
                        unreachable!()
                    };
                    targets[0] = "Monster_2023020".into();
                    let mut test = s.fork();
                    if hit {
                        assert!(matches!(test.submit(&alt), Err(Reject::Illegal(_))));
                        assert_eq!(test.decision(), Some(&d));
                    } else {
                        assert_eq!(test.submit(&alt).unwrap().command, alt.command);
                    }
                } else {
                    assert!(d.legal.contains(&Command::Wait));
                }
                s.submit(p).unwrap();
            }
        }
        assert_eq!(mid.advance(), Boundary::Chance(second));
    }
    assert_eq!(parent.resolve_random(&first.id, None), Ok(None));
    let Boundary::Chance(second) = parent.advance() else {
        unreachable!()
    };
    assert_eq!(parent.resolve_random(&second.id, None), Ok(None));
    assert_eq!(parent.advance(), direct.advance());
    assert_eq!(parent.trace().random, direct.trace().random);
}

fn add_assist_event(
    sim: &mut TurnSimulator,
    id: u32,
    sub_type: &str,
    player_controlled: bool,
    use_type: &str,
    energy: f64,
    auto_register: bool,
) -> String {
    use crate::vm::world::BattleEventSkillMeta;
    let name = format!("BattleEvent_{id}");
    sim.world
        .bundle_mut()
        .load_ability_value(
            "assist_burst",
            &json!({
                "OnStart": [{
                    "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                    "TargetType": {"Alias": "Caster"},
                    "DynamicKey": {"Hash": 60051},
                    "AddValue": 1
                }]
            }),
        );
    let mut ent = Entity::new(EntityId(id), name.clone(), 1.0, 100.0, false);
    ent.avatar_id = id;
    ent.is_battle_event = true;
    ent.is_countdown = false;
    ent.have_action_delay = false;
    ent.distance_remaining = 1e12;
    ent.is_player_controlled = player_controlled;
    ent.battle_event_sub_type = sub_type.into();
    ent.max_energy = 100.0;
    ent.energy = energy;
    sim.world.add_entity(ent);
    sim.world.battle_event_skills.insert(
        name.clone(),
        [(
            "Skill03".to_string(),
            BattleEventSkillMeta {
                skill_id: (id * 100 + 1) as i32,
                entry_ability: "assist_burst".into(),
                skill_type: "Ultra".into(),
                attack_type: "Ultra".into(),
                use_type: use_type.into(),
                target_info: Some(json!({"TargetType": "AllEnemy"})),
                always_auto_lock: false,
                sp_need: 100.0,
            },
        )]
        .into_iter()
        .collect(),
    );
    if auto_register {
        sim.world
            .auto_use_entity_ultra_skills
            .insert(name.clone(), Some(json!({"Alias": "AllEnemy"})));
    }
    name
}

#[test]
fn manual_assist_ultra_gating_defer_cast_validation_and_mode_separation() {
    let cast_count = |s: &TurnSimulator, actor: &str| {
        s.world
            .entity_dynamics
            .get_str(actor, 60051)
            .unwrap_or(0.0)
    };
    let assist_cmd = |actor: &str, targets: Vec<&str>| Command::Cast {
        actor: actor.into(),
        kind: ActionKind::Ultimate,
        skill_key: "Skill03".into(),
        targets: targets.into_iter().map(str::to_owned).collect(),
    };

    // 1. Default mode preserves legacy automatic ResetTurn settlement and does not expose menu item.
    let mut legacy = battle(71);
    legacy.world.native_challenge = true;
    legacy.world.get_entity_mut("hero").unwrap().energy = 0.0;
    let be = add_assist_event(&mut legacy, 60051, "AssistEvent", true, "SelectEntity", 100.0, true);
    let primary = next(&mut legacy);
    assert_eq!(primary.anchor.window, Window::Primary);
    assert!(!primary.legal.iter().any(|c| matches!(c, Command::Cast { actor, .. } if actor == &be)));
    let basic = primary
        .legal
        .iter()
        .find(|c| matches!(c, Command::Cast { kind: ActionKind::Basic, .. }))
        .unwrap()
        .clone();
    legacy.submit_strict(&primary.anchor, &basic).unwrap();
    let _next_turn = next(&mut legacy);
    assert_eq!(legacy.auto_ultra_log.len(), 1);
    assert_eq!(legacy.auto_ultra_log[0].actor, be);
    assert_eq!(legacy.world.get_entity(&be).unwrap().energy, 0.0);
    assert_eq!(cast_count(&legacy, &be), 1.0);
    assert!(legacy.set_manual_assist_ultra(true).is_err());

    // 2. Manual mode: below SPNeed does not appear; non-manual events are never exposed.
    let mut sim = battle(71);
    sim.world.native_challenge = true;
    sim.set_manual_assist_ultra(true).unwrap();
    sim.world.get_entity_mut("hero").unwrap().energy = 0.0;
    let be = add_assist_event(&mut sim, 60051, "AssistEvent", true, "SelectEntity", 96.0, true);
    let npc = add_assist_event(&mut sim, 60052, "AssistEvent", false, "SelectEntity", 100.0, true);
    let select = add_assist_event(&mut sim, 20053, "SelectAvatar", true, "SelectEntity", 100.0, false);
    let auto_only = add_assist_event(&mut sim, 60099, "AssistEvent", true, "AutoUse", 100.0, false);
    let primary = next(&mut sim);
    assert_eq!(primary.anchor.window, Window::Primary);
    for actor in [&be, &npc, &select, &auto_only] {
        assert!(!primary.legal.iter().any(|c| matches!(c, Command::Cast { actor: a, .. } if a == actor)));
    }
    assert!(primary.unavailable.iter().any(|u| u.actor == be && u.reason.contains("energy")));
    let expected = assist_cmd(&be, vec!["target2", "target3"]);
    assert!(matches!(
        sim.submit_strict(&primary.anchor, &expected),
        Err(Reject::Illegal(msg)) if msg.contains("energy")
    ));

    // 3. Manual mode at full SP: branch press-now vs defer across ResetTurn, check targets & CC.
    let mut full = battle(71);
    full.world.native_challenge = true;
    full.set_manual_assist_ultra(true).unwrap();
    full.world.get_entity_mut("hero").unwrap().energy = 0.0;
    let be = add_assist_event(&mut full, 60051, "AssistEvent", true, "SelectEntity", 100.0, true);
    let npc = add_assist_event(&mut full, 60052, "AssistEvent", false, "SelectEntity", 100.0, true);
    let open = next(&mut full);
    assert_eq!(open.anchor.window, Window::Opening);
    assert_eq!(open.legal, [expected.clone(), Command::Wait]);
    // Wrong targets rejected without mutating state.
    for bad in [
        assist_cmd(&be, vec![]),
        assist_cmd(&be, vec!["target2"]),
        assist_cmd(&be, vec!["hero"]),
        assist_cmd(&npc, vec!["target2", "target3"]),
    ] {
        assert!(matches!(full.submit_strict(&open.anchor, &bad), Err(Reject::Illegal(_))));
    }
    assert_eq!(full.world.get_entity(&be).unwrap().energy, 100.0);

    // Branch A: press immediately; consumes energy once, no auto-ultra duplicate.
    let mut press_now = full.clone();
    let receipt = press_now.submit_strict(&open.anchor, &expected).unwrap();
    assert_eq!(receipt.ability.as_deref(), Some("assist_burst"));
    assert_eq!(receipt.executed_targets.as_deref(), Some(&["target2".into(), "target3".into()][..]));
    assert_eq!((receipt.energy_before, receipt.energy_after, receipt.energy_spent), (Some(100.0), Some(0.0), 100.0));
    assert!(receipt.completed);
    let after_press = next(&mut press_now);
    assert_eq!(after_press.anchor.window, Window::Primary);
    assert!(!after_press.legal.contains(&expected));
    assert!(matches!(press_now.submit_strict(&after_press.anchor, &expected), Err(Reject::Illegal(_))));
    assert!(press_now.auto_ultra_log.is_empty());
    assert_eq!(cast_count(&press_now, &be), 1.0);

    // Branch B: defer via Wait -> Primary basic -> AfterAction Wait -> ResetTurn -> AfterTurn!
    // Must NOT be auto-consumed in ResetTurn; non-player NPC still auto-fires in ResetTurn.
    let mut defer = full.clone();
    defer.submit_strict(&open.anchor, &Command::Wait).unwrap();
    let primary = next(&mut defer);
    assert_eq!(primary.anchor.window, Window::Primary);
    assert!(primary.legal.contains(&expected));
    let basic = primary
        .legal
        .iter()
        .find(|c| matches!(c, Command::Cast { kind: ActionKind::Basic, .. }))
        .unwrap()
        .clone();
    defer.submit_strict(&primary.anchor, &basic).unwrap();
    let after_act = next(&mut defer);
    assert_eq!(after_act.anchor.window, Window::AfterAction);
    assert_eq!(after_act.legal, [expected.clone(), Command::Wait]);
    defer.submit_strict(&after_act.anchor, &Command::Wait).unwrap();
    let after_turn = next(&mut defer);
    assert_eq!(after_turn.anchor.window, Window::AfterTurn);
    assert_eq!(after_turn.legal, [expected.clone(), Command::Wait]);
    assert_eq!(defer.world.get_entity(&be).unwrap().energy, 100.0);
    assert_eq!(cast_count(&defer, &be), 0.0);
    // Non-player-controlled AssistEvent 60052 STILL auto-fired in ResetTurn, while 60051 waited!
    assert_eq!(defer.auto_ultra_log.len(), 1);
    assert_eq!(defer.auto_ultra_log[0].actor, npc);
    // Hold even further into the next turn's Primary, then past it to the enemy's BeforeAction.
    defer.world.get_entity_mut("target2").unwrap().base_speed = 200.0;
    defer.submit_strict(&after_turn.anchor, &Command::Wait).unwrap();
    let before_enemy = next(&mut defer);
    assert_eq!(before_enemy.anchor.window, Window::BeforeAction);
    assert_eq!(before_enemy.anchor.actor, "target2");
    assert_eq!(before_enemy.legal, [expected.clone(), Command::Wait]);
    let receipt = defer.submit_strict(&before_enemy.anchor, &expected).unwrap();
    assert_eq!((receipt.energy_before, receipt.energy_after, receipt.energy_spent), (Some(100.0), Some(0.0), 100.0));
    assert_eq!(cast_count(&defer, &be), 1.0);
    assert_eq!(defer.auto_ultra_log.len(), 1);

    // 4. Control / Disable gating blocks manual assist ultra even at 100 energy.
    for (flag, disable_type) in [(Some("STAT_CTRL"), None), (Some("DisableAction"), None), (None, Some("Ultra"))] {
        let mut blocked = battle(71);
        blocked.set_manual_assist_ultra(true).unwrap();
        blocked.world.get_entity_mut("hero").unwrap().energy = 0.0;
        let be = add_assist_event(&mut blocked, 60051, "AssistEvent", true, "SelectEntity", 100.0, true);
        if let Some(f) = flag {
            blocked.world.bundle_mut().load_global_modifier_value("cc", &json!({"BehaviorFlagList": [f]}));
            blocked.world.grant_modifier_simple(&be, "target2", "cc").unwrap();
        }
        if let Some(ty) = disable_type {
            blocked.world.direct_skill_type_disables.entry(be.clone()).or_default().insert(ty.into());
        }
        let d = next(&mut blocked);
        assert_eq!(d.anchor.window, Window::Primary);
        assert!(!d.legal.contains(&expected));
        assert!(d.unavailable.iter().any(|u| u.actor == be));
    }
}

#[test]
fn insert_aborts_cleanly_when_interrupting_ult_clears_battle_wave_or_actor() {
    use crate::stage::director::WaveSpec;

    let build_point_b2_sim = |with_wave2: bool, ult_kills_insert_actor: bool| {
        let mut sim = TurnSimulator::new();
        sim.world.set_free_run_rng_seed(Some(202641));
        sim.world.bundle_mut().load_ability_value(
            "attack_basic",
            &json!({"OnStart": [{
                "$type": "RPG.GameCore.DamageByAttackProperty",
                "TargetType": {"Alias": "AbilityTargetEntity"},
                "AttackProperty": {"DamageProperty": "Attack", "DamagePercentage": 0.1}
            }]}),
        );
        sim.world
            .bundle_mut()
            .load_ability_value("skill_ally", &json!({"OnStart": []}));
        sim.world
            .bundle_mut()
            .load_ability_value("ult_noop", &json!({"OnStart": []}));
        sim.world.bundle_mut().load_ability_value(
            "trigger_insert",
            &json!({"OnStart": [{
                "$type": "RPG.GameCore.TurnInsertAction",
                "TargetType": {
                    "$type": "RPG.GameCore.TargetSequence",
                    "Sequence": [
                        {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllTeamMember"},
                        {"$type": "RPG.GameCore.TargetFilter", "Predicate": {
                            "$type": "RPG.GameCore.ByIsContainModifier",
                            "TargetType": {"Alias": "ParamEntity"},
                            "ModifierName": {"Value": "MPointB2_Watcher"}
                        }}
                    ]
                },
                "CanInsertUltraSkill": true,
                "OnInsertAbort": [{
                    "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                    "TargetType": {"Alias": "Caster"},
                    "DynamicKey": {"Hash": 41001},
                    "AddValue": 1
                }],
                "CustomTags": [{"Value": "PointB2_Test"}]
            }]}),
        );
        let ult_tasks = if ult_kills_insert_actor {
            json!([{"$type": "RPG.GameCore.ForceKill", "TargetType": {
                "$type": "RPG.GameCore.TargetSequence",
                "Sequence": [
                    {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllTeamMember"},
                    {"$type": "RPG.GameCore.TargetFilter", "Predicate": {
                        "$type": "RPG.GameCore.ByIsContainModifier",
                        "TargetType": {"Alias": "ParamEntity"},
                        "ModifierName": {"Value": "MPointB2_Active"}
                    }}
                ]
            }}])
        } else {
            json!([{
                "$type": "RPG.GameCore.DamageByAttackProperty",
                "TargetType": {"Alias": "AllEnemy"},
                "AttackProperty": {"DamageProperty": "Attack", "DamagePercentage": 10.0}
            }])
        };
        sim.world
            .bundle_mut()
            .load_ability_value("ult_lethal", &json!({"OnStart": ult_tasks}));
        sim.world.bundle_mut().load_global_modifier_value(
            "MSpecialArea",
            &json!({"BehaviorFlagList": ["SpecialBattleArea"]}),
        );
        sim.world
            .bundle_mut()
            .load_global_modifier_value("MPointB2_Active", &json!({}));
        sim.world.bundle_mut().load_global_modifier_value(
            "MPointB2_Watcher",
            &json!({"_CallbackList": [
                {"Event": "OnInsertActionStart", "CallbackConfig": [{
                    "$type": "RPG.GameCore.AddModifier",
                    "TargetType": {"Alias": "ModifierOwnerEntity"},
                    "ModifierName": {"Value": "MPointB2_Active"}
                }]},
                {"Event": "OnInsertActionFinish", "CallbackConfig": [{
                    "$type": "RPG.GameCore.RemoveModifier",
                    "TargetType": {"Alias": "ModifierOwnerEntity"},
                    "ModifierName": {"Value": "MPointB2_Active"}
                }]}
            ]}),
        );

        let mut hero_a_skills = ActorSkillSet::ally("attack_basic", "skill_ally", "ult_noop");
        hero_a_skills
            .skill_target_infos
            .insert("Skill01".into(), json!({"TargetType": "EnemySelect"}));
        hero_a_skills
            .skill_target_infos
            .insert("Skill02".into(), json!({"TargetType": "AllTeamMember"}));
        hero_a_skills
            .skill_target_infos
            .insert("Skill03".into(), json!({"TargetType": "AllEnemy"}));
        hero_a_skills.skill_usable_conditions.insert(
            "Skill02".into(),
            vec![json!({
                "$type": "RPG.GameCore.ByTargetListAny",
                "TargetType": {"Alias": "AllTeamMember"},
                "Predicate": {
                    "$type": "RPG.GameCore.ByContainBehaviorFlag",
                    "TargetType": {"Alias": "ParamEntity"},
                    "Flag": "SpecialBattleArea"
                },
                "Inverse": true
            })],
        );
        let mut hero_a = Entity::new(EntityId(1), "hero_a", 120.0, 1000.0, false);
        hero_a.energy = 0.0;
        hero_a.max_energy = 100.0;
        sim.add_entity(hero_a, hero_a_skills);

        let mut hero_b_skills = ActorSkillSet::ally("trigger_insert", "skill_ally", "ult_lethal");
        hero_b_skills
            .skill_target_infos
            .insert("Skill01".into(), json!({"TargetType": "EnemySelect"}));
        hero_b_skills
            .skill_target_infos
            .insert("Skill02".into(), json!({"TargetType": "Caster"}));
        hero_b_skills
            .skill_target_infos
            .insert("Skill03".into(), json!({"TargetType": "AllEnemy"}));
        let mut hero_b = Entity::new(EntityId(2), "hero_b", 160.0, 1000.0, false);
        hero_b.base_atk = 5000.0;
        hero_b.energy = 100.0;
        hero_b.max_energy = 100.0;
        sim.add_entity(hero_b, hero_b_skills);

        sim.add_entity(
            Entity::new(EntityId(3), "foe_w1", 80.0, 500.0, true),
            ActorSkillSet::enemy(vec![]),
        );
        if with_wave2 {
            let mut wave2 = WaveSpec::default();
            wave2.wave_index = 2;
            wave2.is_moc = true;
            wave2.enemies.push((
                Entity::new(EntityId(4), "foe_w2", 70.0, 1000.0, true),
                ActorSkillSet::enemy(vec![]),
            ));
            sim.add_wave(wave2);
        }
        sim.world
            .grant_modifier_simple("hero_a", "hero_a", "MSpecialArea")
            .unwrap();
        sim.world
            .grant_modifier_simple("hero_a", "hero_a", "MPointB2_Watcher")
            .unwrap();
        sim
    };

    let enter_insert_and_cast_ult = |sim: &mut TurnSimulator| {
        let open = next(sim);
        assert_eq!(open.anchor.window, Window::Opening);
        sim.submit_strict(&open.anchor, &Command::Wait).unwrap();
        let primary = next(sim);
        assert_eq!(primary.anchor.window, Window::Primary);
        assert_eq!(primary.anchor.actor, "hero_b");
        let basic = primary
            .legal
            .iter()
            .find(|c| matches!(c, Command::Cast { actor, kind: ActionKind::Basic, .. } if actor == "hero_b"))
            .unwrap()
            .clone();
        sim.submit_strict(&primary.anchor, &basic).unwrap();
        let insert = next(sim);
        assert_eq!(insert.anchor.window, Window::Insert);
        assert_eq!(insert.anchor.actor, "hero_a");
        assert!(sim
            .world
            .modifier_engine
            .has_modifier("hero_a", "MPointB2_Active", None));
        assert!(!insert
            .legal
            .iter()
            .any(|c| matches!(c, Command::Cast { actor, kind: ActionKind::Skill, .. } if actor == "hero_a")));
        let ult = insert
            .legal
            .iter()
            .find(|c| matches!(c, Command::Cast { actor, kind: ActionKind::Ultimate, .. } if actor == "hero_b"))
            .unwrap()
            .clone();
        sim.submit_strict(&insert.anchor, &ult).unwrap();
    };

    // Subcase A: Single wave cleared by interrupting Ultimate -> aborts stale insert & settles Victory.
    let mut win_sim = build_point_b2_sim(false, false);
    enter_insert_and_cast_ult(&mut win_sim);
    assert_eq!(win_sim.advance_strict(5).unwrap(), Advance::SideEnded);
    assert!(win_sim.paused_insert_action.is_none());
    assert!(!win_sim.has_living_side(true));
    assert!(win_sim.has_living_side(false));
    assert!(!win_sim.world.scheduler.has_pending());
    assert!(!win_sim.world.scheduler.continuous_action_hold());
    assert!(!win_sim
        .world
        .modifier_engine
        .has_modifier("hero_a", "MPointB2_Active", None));
    assert_eq!(
        win_sim.world.entity_dynamics.get_str("hero_a", 41001),
        Some(1.0)
    );

    // Subcase B: Wave 1 cleared with Wave 2 pending -> aborts stale insert & transitions cleanly to Wave 2.
    let mut wave_sim = build_point_b2_sim(true, false);
    enter_insert_and_cast_ult(&mut wave_sim);
    let w2_menu = next(&mut wave_sim);
    assert_eq!(wave_sim.world.current_wave, 2);
    assert_eq!(w2_menu.anchor.wave, 2);
    assert_eq!(w2_menu.anchor.window, Window::Primary);
    assert!(wave_sim.paused_insert_action.is_none());
    assert!(!wave_sim
        .world
        .modifier_engine
        .has_modifier("hero_a", "MPointB2_Active", None));
    assert!(w2_menu
        .legal
        .iter()
        .any(|c| matches!(c, Command::Cast { targets, .. } if targets == &["foe_w2"])));
    assert!(!w2_menu
        .legal
        .iter()
        .any(|c| matches!(c, Command::Cast { targets, .. } if targets == &["foe_w1"])));

    // Subcase C: Interrupting Ult kills the insert actor while foe_w1 survives -> insert aborts, battle continues.
    let mut dead_actor_sim = build_point_b2_sim(false, true);
    enter_insert_and_cast_ult(&mut dead_actor_sim);
    let after = next(&mut dead_actor_sim);
    assert_eq!(after.anchor.window, Window::Primary);
    assert_eq!(after.anchor.actor, "hero_b");
    assert!(dead_actor_sim.paused_insert_action.is_none());
    assert_eq!(
        dead_actor_sim
            .world
            .get_entity("hero_a")
            .unwrap()
            .death_state(),
        crate::entity::DeathState::Dead
    );

    // Subcase D: OnInsertActionStart callback itself kills the sole enemy before Window::Insert opens.
    let mut start_kill_sim = build_point_b2_sim(false, false);
    start_kill_sim
        .world
        .get_entity_mut("hero_b")
        .unwrap()
        .energy = 0.0;
    start_kill_sim.world.bundle_mut().load_global_modifier_value(
        "MStartKill",
        &json!({"_CallbackList": [{
            "Event": "OnInsertActionStart",
            "CallbackConfig": [{"$type": "RPG.GameCore.ForceKill", "TargetType": {"Alias": "AllEnemy"}}]
        }]}),
    );
    start_kill_sim
        .world
        .grant_modifier_simple("hero_a", "hero_a", "MStartKill")
        .unwrap();
    let primary = next(&mut start_kill_sim);
    assert_eq!(primary.anchor.window, Window::Primary);
    let basic = primary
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
        .unwrap()
        .clone();
    start_kill_sim
        .submit_strict(&primary.anchor, &basic)
        .unwrap();
    assert_eq!(
        start_kill_sim.advance_strict(5).unwrap(),
        Advance::SideEnded
    );
    assert!(start_kill_sim.paused_insert_action.is_none());
    assert!(!start_kill_sim
        .world
        .modifier_engine
        .has_modifier("hero_a", "MPointB2_Active", None));
}

#[test]
fn insert_selectability_matches_cast_targets_and_preserves_legitimate_ally_inserts() {
    use crate::priority_table::ActionScheduleCategory;
    use crate::vm::world::PendingInsertAction;

    let setup_insert_sim = |bp: i32, skill_ty: &str| {
        let mut sim = TurnSimulator::new();
        sim.world.set_free_run_rng_seed(Some(202642));
        sim.world.sp.current_sp = bp;
        for ab in ["basic_e", "skill_any", "ult_e"] {
            sim.world
                .bundle_mut()
                .load_ability_value(ab, &json!({"OnStart": []}));
        }
        sim.world.bundle_mut().load_global_modifier_value(
            "MTrackStart",
            &json!({"_CallbackList": [{
                "Event": "OnInsertActionStart",
                "CallbackConfig": [{
                    "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                    "TargetType": {"Alias": "ModifierOwnerEntity"},
                    "DynamicKey": {"Hash": 42001},
                    "AddValue": 1
                }]
            }]}),
        );
        let mut skills = ActorSkillSet::ally("basic_e", "skill_any", "ult_e");
        skills
            .skill_target_infos
            .insert("Skill01".into(), json!({"TargetType": "EnemySelect"}));
        skills
            .skill_target_infos
            .insert("Skill02".into(), json!({"TargetType": skill_ty}));
        skills
            .skill_target_infos
            .insert("Skill03".into(), json!({"TargetType": "AllEnemy"}));
        let mut hero = Entity::new(EntityId(1), "hero", 150.0, 1000.0, false);
        hero.energy = 0.0;
        hero.max_energy = 100.0;
        sim.add_entity(hero, skills);
        sim.add_entity(
            Entity::new(EntityId(2), "foe", 60.0, 1000.0, true),
            ActorSkillSet::enemy(vec![]),
        );
        sim.world
            .grant_modifier_simple("hero", "hero", "MTrackStart")
            .unwrap();
        sim
    };

    let enqueue_hero_insert = |sim: &mut TurnSimulator| {
        sim.world.enqueue_insert_action(PendingInsertAction {
            actor_id: "hero".into(),
            name: "hero_extra".into(),
            action_kind: ActionKind::Basic,
            category: ActionScheduleCategory::ReservedExtraTurn,
            target_ids: Vec::new(),
            custom_tags: vec!["ExtraTurn".into()],
            active_predicate: None,
            on_insert_abort: Some(json!([{
                "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                "TargetType": {"Alias": "Caster"},
                "DynamicKey": {"Hash": 42002},
                "AddValue": 1
            }])),
            pred_ctx: ExecutionContext::new("hero", ""),
            abort_on_wave_clear: true,
            emit_insert_events: true,
            can_insert_ultra_skill: true,
            override_ability: None,
            abort_behavior_flags: Vec::new(),
            dynamic_values: FxHashMap::default(),
            custom_strings: FxHashMap::default(),
        });
    };

    // Subcase A: Every non-selectable enemy flag must abort an enemy-only insert in drain_scheduler.
    for mode in [
        "departed",
        "removed",
        "stage_controller",
        "team_light_unselectable",
        "unselectable",
        "phase_limbo",
        "deathrattle_limbo",
    ] {
        let mut sim = setup_insert_sim(0, "AllTeamMember");
        sim.strict.active = true;
        sim.manual_pause_on_insert = true;
        {
            let foe = sim.world.get_entity_mut("foe").unwrap();
            match mode {
                "departed" => foe.is_departed = true,
                "removed" => foe.removed_from_battle = true,
                "stage_controller" => foe.is_stage_controller = true,
                "team_light_unselectable" => {
                    foe.unselectable_by_teams.insert("TeamLight".into());
                }
                "unselectable" => foe.is_unselectable = true,
                "phase_limbo" => foe.vm_limbo_pending = true,
                "deathrattle_limbo" => {
                    foe.current_hp = 0.0;
                    foe.in_deathrattle_limbo = true;
                }
                _ => unreachable!(),
            }
        }
        assert!(
            !sim.has_selectable_enemy(false),
            "mode {mode} must not be selectable"
        );
        enqueue_hero_insert(&mut sim);
        sim.drain_scheduler().unwrap();
        assert!(
            sim.paused_insert_action.is_none(),
            "mode {mode} must not pause uncastable Window::Insert"
        );
        assert_eq!(
            sim.world.entity_dynamics.get_str("hero", 42001),
            None,
            "mode {mode} must abort before OnInsertActionStart"
        );
        assert_eq!(
            sim.world.entity_dynamics.get_str("hero", 42002),
            Some(1.0),
            "mode {mode} must run OnInsertAbort"
        );
    }

    // Subcase B (IRON RULE): When enemies are temporarily unselectable (has_living_side == true)
    // AND Skill02 (AllTeamMember) is affordable & usable, Window::Insert MUST open and offer Skill02.
    let mut ally_insert = setup_insert_sim(1, "AllTeamMember");
    ally_insert
        .world
        .get_entity_mut("foe")
        .unwrap()
        .is_unselectable = true;
    assert!(ally_insert.has_living_side(true));
    assert!(!ally_insert.has_selectable_enemy(false));
    enqueue_hero_insert(&mut ally_insert);
    let menu = next(&mut ally_insert);
    assert_eq!(menu.anchor.window, Window::Insert);
    assert_eq!(
        menu.legal,
        [Command::Cast {
            actor: "hero".into(),
            kind: ActionKind::Skill,
            skill_key: "Skill02".into(),
            targets: vec!["hero".into()],
        }]
    );
    // Reject casting Basic onto the unselectable enemy.
    assert!(matches!(
        ally_insert.submit_strict(
            &menu.anchor,
            &Command::Cast {
                actor: "hero".into(),
                kind: ActionKind::Basic,
                skill_key: "Skill01".into(),
                targets: vec!["foe".into()],
            }
        ),
        Err(Reject::Illegal(_))
    ));

    // Subcase C: Same actor with BP = 1 and AllTeamMember Skill02 when enemy is DEAD (!has_living_side)
    // MUST abort the insert and settle SideEnded instead of opening Window::Insert on an empty board.
    let mut dead_enemy_ally = setup_insert_sim(1, "AllTeamMember");
    dead_enemy_ally
        .world
        .get_entity_mut("foe")
        .unwrap()
        .current_hp = 0.0;
    assert!(!dead_enemy_ally.has_living_side(true));
    enqueue_hero_insert(&mut dead_enemy_ally);
    assert_eq!(
        dead_enemy_ally.advance_strict(5).unwrap(),
        Advance::SideEnded
    );
    assert!(dead_enemy_ally.paused_insert_action.is_none());
    assert_eq!(
        dead_enemy_ally.world.entity_dynamics.get_str("hero", 42002),
        Some(1.0)
    );
}

#[test]
fn confirm_window_aborts_when_no_selectable_enemy_remains_and_preserves_limbo_chains() {
    use crate::stage::director::WaveSpec;

    // Subcase A: ControlSkill01 UseSkillOneMore (SelectEntity & UIButtonClick) kills the final enemy
    // without SkipAttackSettlement -> aborts Confirm cleanly (single-wave SideEnded + multi-wave transition).
    for (use_type, ty, with_wave2) in [
        ("SelectEntity", "EnemySelect", false),
        ("UIButtonClick", "AllEnemy", false),
        ("SelectEntity", "EnemySelect", true),
    ] {
        let mut sim = battle(202643);
        sim.world.get_entity_mut("hero").unwrap().base_atk = 5000.0;
        sim.world.get_entity_mut("hero").unwrap().energy = 0.0;
        sim.world.get_entity_mut("target3").unwrap().current_hp = 0.0;
        sim.world.bundle_mut().load_ability_value(
            "hit_and_one_more",
            &json!({"OnStart": [
                {"$type": "RPG.GameCore.DamageByAttackProperty",
                 "TargetType": {"Alias": "AllEnemy"},
                 "AttackProperty": {"DamageProperty": "Attack", "DamagePercentage": 2.0}},
                {"$type": "RPG.GameCore.SetControlSkillMapping",
                 "TargetType": {"Alias": "Caster"},
                 "SkillTriggerKey": "Skill12"},
                {"$type": "RPG.GameCore.UseSkillOneMore", "SkillType": "ControlSkill01"}
            ]}),
        );
        sim.world.bundle_mut().load_global_modifier_value(
            "MConfirmEndWatch",
            &json!({"_CallbackList": [{
                "Event": "OnActionEnd",
                "CallbackConfig": [{
                    "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                    "TargetType": {"Alias": "ModifierOwnerEntity"},
                    "DynamicKey": {"Hash": 43001},
                    "AddValue": 1
                }]
            }]}),
        );
        sim.world
            .grant_modifier_simple("hero", "hero", "MConfirmEndWatch")
            .unwrap();
        let ss = sim.skill_sets.get_mut("hero").unwrap();
        ss.basic_ability = "hit_and_one_more".into();
        ss.skill_abilities_by_key
            .insert("Skill01".into(), "hit_and_one_more".into());
        ss.skill_abilities_by_key
            .insert("Skill12".into(), "attack".into());
        ss.skill_target_infos.insert(
            "Skill12".into(),
            json!({"TargetType": ty, "AliveState": "AliveOrLimbo"}),
        );
        sim.set_skill_use_type("hero", "Skill12", use_type);
        if with_wave2 {
            let mut wave2 = WaveSpec::default();
            wave2.wave_index = 2;
            wave2.is_moc = true;
            wave2.enemies.push((
                Entity::new(EntityId(9), "foe_w2", 70.0, 1000.0, true),
                ActorSkillSet::enemy(vec![]),
            ));
            sim.add_wave(wave2);
        }

        let primary = next(&mut sim);
        assert_eq!(primary.anchor.window, Window::Primary);
        let basic = primary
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
            .unwrap()
            .clone();
        sim.submit_strict(&primary.anchor, &basic).unwrap();
        assert!(sim.strict.confirm.is_some());

        if with_wave2 {
            let w2 = next(&mut sim);
            assert_eq!(sim.world.current_wave, 2);
            assert_eq!(w2.anchor.window, Window::Primary);
        } else {
            assert_eq!(sim.advance_strict(5).unwrap(), Advance::SideEnded);
        }
        assert!(sim.strict.confirm.is_none());
        assert!(sim
            .world
            .pending_use_skill_one_more
            .get("hero")
            .is_none_or(Vec::is_empty));
        assert!(!sim.world.scheduler.continuous_action_hold());
        assert_eq!(sim.world.entity_dynamics.get_str("hero", 43001), Some(1.0));
        assert_eq!(sim.turn_log.len(), 1);
        assert_eq!(sim.turn_log[0].actor_name, "hero");
        assert_eq!(sim.turn_log[0].action_kind, "Basic");
        assert_eq!(sim.turn_log[0].ability_name, "hit_and_one_more");
        assert_eq!(sim.turn_log[0].targets, vec!["target2"]);
        assert!(sim.turn_log[0].damage_dealt > 0.0);
        assert!(sim.turn_log[0].dmg_log_end > sim.turn_log[0].dmg_log_start);
    }

    // Subcase A2: BPSkill originating ControlTail abort preserves "Skill"/"BPSkill" metadata,
    // end-event targets, and score_only turn recording.
    for score_only in [false, true] {
        let mut bp_sim = battle(202643);
        bp_sim.world.score_only = score_only;
        bp_sim.world.get_entity_mut("hero").unwrap().base_atk = 5000.0;
        bp_sim.world.get_entity_mut("hero").unwrap().energy = 0.0;
        bp_sim.world.get_entity_mut("target3").unwrap().current_hp = 0.0;
        bp_sim.world.bundle_mut().load_ability_value(
            "skill_one_more",
            &json!({"OnStart": [
                {"$type": "RPG.GameCore.DamageByAttackProperty",
                 "TargetType": {"Alias": "AllEnemy"},
                 "AttackProperty": {"DamageProperty": "Attack", "DamagePercentage": 2.0}},
                {"$type": "RPG.GameCore.SetControlSkillMapping",
                 "TargetType": {"Alias": "Caster"},
                 "SkillTriggerKey": "Skill12"},
                {"$type": "RPG.GameCore.UseSkillOneMore", "SkillType": "ControlSkill01"}
            ]}),
        );
        bp_sim.world.bundle_mut().load_global_modifier_value(
            "MBpEndCheck",
            &json!({"_CallbackList": [{
                "Event": "OnAfterSkillUse",
                "CallbackConfig": [{
                    "$type": "RPG.GameCore.PredicateTaskList",
                    "Predicate": {
                        "$type": "RPG.GameCore.ByAttackType",
                        "AttackType": "BPSkill"
                    },
                    "SuccessTaskList": [{
                        "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                        "TargetType": {"Alias": "ModifierOwnerEntity"},
                        "DynamicKey": {"Hash": 43011},
                        "AddValue": 1
                    }]
                }]
            }]}),
        );
        bp_sim
            .world
            .grant_modifier_simple("hero", "hero", "MBpEndCheck")
            .unwrap();
        let ss = bp_sim.skill_sets.get_mut("hero").unwrap();
        ss.skill_ability = "skill_one_more".into();
        ss.skill_abilities_by_key
            .insert("Skill02".into(), "skill_one_more".into());
        ss.skill_target_infos
            .insert("Skill02".into(), json!({"TargetType": "EnemySelect"}));
        ss.skill_abilities_by_key
            .insert("Skill12".into(), "attack".into());
        ss.skill_target_infos.insert(
            "Skill12".into(),
            json!({"TargetType": "EnemySelect", "AliveState": "AliveOrLimbo"}),
        );
        bp_sim.set_skill_use_type("hero", "Skill12", "SelectEntity");

        let primary = next(&mut bp_sim);
        let skill = primary
            .legal
            .iter()
            .find(|c| {
                matches!(
                    c,
                    Command::Cast {
                        kind: ActionKind::Skill,
                        ..
                    }
                )
            })
            .unwrap()
            .clone();
        bp_sim.submit_strict(&primary.anchor, &skill).unwrap();
        assert!(bp_sim.strict.confirm.is_some());
        assert_eq!(bp_sim.advance_strict(5).unwrap(), Advance::SideEnded);
        assert_eq!(
            bp_sim.world.entity_dynamics.get_str("hero", 43011),
            Some(1.0)
        );
        if score_only {
            assert!(bp_sim.turn_log.is_empty());
            assert_eq!(bp_sim.action_seq, 1);
            assert_eq!(bp_sim.world.score_turn_count, 1);
        } else {
            assert_eq!(bp_sim.turn_log.len(), 1);
            assert_eq!(bp_sim.turn_log[0].action_kind, "Skill");
            assert_eq!(bp_sim.turn_log[0].ability_name, "skill_one_more");
            assert_eq!(bp_sim.turn_log[0].targets, vec!["target2"]);
        }
    }

    // Subcase B (420104 pattern): Ultimate UseSkillOneMore (strict.ultimate) when the surviving
    // enemy becomes unselectable/off-formation mid-chain -> aborts Confirm cleanly, fires OnActionEnd,
    // and releases continuous_action_hold so OnActionEnd restores the enemy cleanly.
    let mut ult_sim = battle(202643);
    ult_sim.world.get_entity_mut("target3").unwrap().current_hp = 0.0;
    ult_sim.world.bundle_mut().load_ability_value(
        "ult_hide_and_confirm",
        &json!({"OnStart": [
            {"$type": "RPG.GameCore.RemoveEntityFromTeamFormation", "TargetType": {"Alias": "AllEnemy"}},
            {"$type": "RPG.GameCore.SetControlSkillMapping", "ControlSkillType": "ControlSkill03",
             "TargetType": {"Alias": "Caster"}, "SkillTriggerKey": "combo"},
            {"$type": "RPG.GameCore.UseSkillOneMore", "SkillType": "ControlSkill03", "ChildSkillIndex": 0}
        ]}),
    );
    ult_sim.world.bundle_mut().load_global_modifier_value(
        "MUltEndRestore",
        &json!({"_CallbackList": [{
            "Event": "OnActionEnd",
            "CallbackConfig": [
                {
                    "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                    "TargetType": {"Alias": "ModifierOwnerEntity"},
                    "DynamicKey": {"Hash": 43002},
                    "AddValue": 1
                },
                {
                    "$type": "RPG.GameCore.AddEntityToTeamFormation",
                    "TargetType": {"Alias": "AllDarkTeamWithAllDarkTeamUnselectable"}
                },
                {
                    "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                    "TargetType": {"Alias": "AbilityTargetEntity"},
                    "DynamicKey": {"Hash": 43012},
                    "AddValue": 1
                }
            ]
        }]}),
    );
    ult_sim
        .world
        .grant_modifier_simple("hero", "hero", "MUltEndRestore")
        .unwrap();
    {
        let ss = ult_sim.skill_sets.get_mut("hero").unwrap();
        ss.ult_ability = "ult_hide_and_confirm".into();
        ss.skill_abilities_by_key
            .insert("Skill03".into(), "ult_hide_and_confirm".into());
        ss.skill_child_lists
            .insert("combo".into(), vec!["Skill11".into(), "Skill21".into()]);
        for key in ["Skill11", "Skill21"] {
            ss.skill_abilities_by_key
                .insert(key.into(), "attack".into());
            ss.skill_target_infos.insert(
                key.into(),
                json!({"TargetType": "AllEnemy", "AliveState": "AliveOrLimbo"}),
            );
        }
    }
    ult_sim.set_skill_use_type("hero", "Skill11", "UIButtonClick");
    ult_sim.set_skill_use_type("hero", "Skill21", "UIButtonClick");

    let open = next(&mut ult_sim);
    assert_eq!(open.anchor.window, Window::Opening);
    let ult = open
        .legal
        .iter()
        .find(|c| {
            matches!(
                c,
                Command::Cast {
                    kind: ActionKind::Ultimate,
                    ..
                }
            )
        })
        .unwrap()
        .clone();
    ult_sim.submit_strict(&open.anchor, &ult).unwrap();
    assert!(ult_sim.strict.ultimate.is_some());
    assert!(ult_sim.world.get_entity("target2").unwrap().is_unselectable);
    assert!(ult_sim.has_living_side(true));
    assert!(!ult_sim.has_selectable_enemy(true));
    let after = next(&mut ult_sim);
    assert!(ult_sim.strict.ultimate.is_none());
    assert!(!ult_sim.world.scheduler.continuous_action_hold());
    assert_eq!(
        ult_sim.world.entity_dynamics.get_str("hero", 43002),
        Some(1.0)
    );
    assert_eq!(
        ult_sim.world.entity_dynamics.get_str("target2", 43012),
        Some(1.0)
    );
    assert!(!ult_sim.world.get_entity("target2").unwrap().is_unselectable);
    assert_eq!(ult_sim.turn_log.len(), 1);
    assert_eq!(ult_sim.turn_log[0].actor_name, "hero");
    assert_eq!(ult_sim.turn_log[0].action_kind, "Ultimate");
    assert_eq!(ult_sim.turn_log[0].ability_name, "ult_hide_and_confirm");
    assert_eq!(ult_sim.turn_log[0].targets, vec!["target2"]);
    assert_eq!(after.anchor.window, Window::Primary);

    // Subcase C: Multi-hit Ultimate interrupting Window::Insert where Hit 1 puts sole enemy into
    // AttackLimbo (SkipAttackSettlement: true) -> Window::Confirm STILL opens legitimately for Hit 2,
    // and after Hit 2 settles the kill, the outer paused_insert_action aborts cleanly to SideEnded!
    let mut nested = battle(202643);
    nested.world.get_entity_mut("hero").unwrap().base_atk = 5000.0;
    nested.world.get_entity_mut("target3").unwrap().current_hp = 0.0;
    nested.world.bundle_mut().load_ability_value(
        "ult_hit1_limbo",
        &json!({"OnStart": [
            {"$type": "RPG.GameCore.DamageByAttackProperty",
             "TargetType": {"Alias": "AllEnemy"},
             "AttackProperty": {"DamageProperty": "Attack", "DamagePercentage": 2.0}},
            {"$type": "RPG.GameCore.SetControlSkillMapping", "ControlSkillType": "ControlSkill03",
             "TargetType": {"Alias": "Caster"}, "SkillTriggerKey": "combo"},
            {"$type": "RPG.GameCore.UseSkillOneMore", "SkillType": "ControlSkill03", "ChildSkillIndex": 0},
            {"$type": "RPG.GameCore.SkillPerformFinish", "SkipAttackSettlement": true}
        ]}),
    );
    nested.world.bundle_mut().load_ability_value(
        "ult_hit2_finish",
        &json!({"OnStart": [
            {"$type": "RPG.GameCore.DamageByAttackProperty",
             "TargetType": {"Alias": "AllEnemy"},
             "AttackProperty": {"DamageProperty": "Attack", "DamagePercentage": 1.0}},
            {"$type": "RPG.GameCore.SkillPerformFinish"}
        ]}),
    );
    {
        let ss = nested.skill_sets.get_mut("hero").unwrap();
        ss.ult_ability = "ult_hit1_limbo".into();
        ss.skill_abilities_by_key
            .insert("Skill03".into(), "ult_hit1_limbo".into());
        ss.skill_child_lists
            .insert("combo".into(), vec!["Skill11".into()]);
        ss.skill_abilities_by_key
            .insert("Skill11".into(), "ult_hit2_finish".into());
        ss.skill_target_infos.insert(
            "Skill11".into(),
            json!({"TargetType": "AllEnemy", "AliveState": "AliveOrLimbo"}),
        );
    }
    nested.set_skill_use_type("hero", "Skill11", "UIButtonClick");
    nested
        .world
        .enqueue_insert_action(crate::vm::world::PendingInsertAction {
            actor_id: "hero".into(),
            name: "hero_insert".into(),
            action_kind: ActionKind::Basic,
            category: crate::priority_table::ActionScheduleCategory::ReservedExtraTurn,
            target_ids: Vec::new(),
            custom_tags: vec!["NestedInsert".into()],
            active_predicate: None,
            on_insert_abort: None,
            pred_ctx: ExecutionContext::new("hero", ""),
            abort_on_wave_clear: true,
            emit_insert_events: true,
            can_insert_ultra_skill: true,
            override_ability: None,
            abort_behavior_flags: Vec::new(),
            dynamic_values: FxHashMap::default(),
            custom_strings: FxHashMap::default(),
        });
    let ins = next(&mut nested);
    assert_eq!(ins.anchor.window, Window::Insert);
    let ult = ins
        .legal
        .iter()
        .find(|c| {
            matches!(
                c,
                Command::Cast {
                    kind: ActionKind::Ultimate,
                    ..
                }
            )
        })
        .unwrap()
        .clone();
    nested.submit_strict(&ins.anchor, &ult).unwrap();
    let conf = next(&mut nested);
    assert_eq!(conf.anchor.window, Window::Confirm);
    assert_eq!(
        nested.world.get_entity("target2").unwrap().death_state(),
        crate::entity::DeathState::AttackLimbo
    );
    let fin = conf.legal[0].clone();
    nested.submit_strict(&conf.anchor, &fin).unwrap();
    assert_eq!(nested.advance_strict(5).unwrap(), Advance::SideEnded);
    assert!(nested.paused_insert_action.is_none());
    assert!(nested.strict.ultimate.is_none());
    assert!(!nested.world.scheduler.continuous_action_hold());
}

#[test]
fn continuous_turn_exits_when_all_enemies_unselectable_and_preserves_ally_or_ult_options() {
    // Subcase A: Normal-turn Window::Continuous with nested hold_depth == 2, merged_attack_scope_active,
    // and stale pending_use_skill_one_more when all living enemies become unselectable and no
    // Basic/Skill/Ultimate is castable -> exits cleanly to EndTurn, drains hold_depth & settles scope.
    let mut sim = battle(202644);
    sim.world.sp.current_sp = 0;
    sim.world.get_entity_mut("hero").unwrap().energy = 0.0;
    sim.world.bundle_mut().load_global_modifier_value(
        "MRevealOnTurnEnd",
        &json!({"_CallbackList": [{
            "Event": "OnTurnEnd",
            "CallbackConfig": [{
                "$type": "RPG.GameCore.AddEntityToTeamFormation",
                "TargetType": {"Alias": "AllDarkTeamWithAllDarkTeamUnselectable"}
            }]
        }]}),
    );
    sim.world
        .grant_modifier_simple("hero", "hero", "MRevealOnTurnEnd")
        .unwrap();
    let primary = next(&mut sim);
    assert_eq!(primary.anchor.window, Window::Primary);
    sim.strict.decision = None;
    sim.world.scheduler.acquire_continuous_action_hold();
    sim.world.scheduler.acquire_continuous_action_hold();
    sim.world.merged_attack_scope_active = true;
    sim.world
        .pending_use_skill_one_more
        .entry("hero".into())
        .or_default()
        .push(("ControlSkill01".into(), None, false));
    for target in ["target2", "target3"] {
        let foe = sim.world.get_entity_mut(target).unwrap();
        foe.is_unselectable = true;
        foe.not_in_formation = true;
    }
    sim.world.get_entity_mut("target3").unwrap().current_hp = 0.0;
    sim.world.get_entity_mut("target3").unwrap().in_attack_limbo = true;
    sim.world
        .pending_skip_dead_enemies
        .push(("target3".into(), "hero".into()));
    assert!(sim.has_living_side(true));
    assert!(!sim.has_selectable_enemy(false));

    let next_menu = next(&mut sim);
    assert!(!sim.world.scheduler.continuous_action_hold());
    assert_eq!(sim.world.scheduler.hold_depth, 0);
    assert!(!sim.world.merged_attack_scope_active);
    assert!(sim
        .world
        .pending_use_skill_one_more
        .get("hero")
        .is_none_or(Vec::is_empty));
    assert_eq!(
        sim.world.get_entity("target3").unwrap().death_state(),
        crate::entity::DeathState::Dead
    );
    assert!(!sim.world.get_entity("target2").unwrap().is_unselectable);
    assert_eq!(next_menu.anchor.window, Window::Primary);

    // Subcase B (IRON RULE): Enemies unselectable during Window::Continuous, BUT ally/self-targeted
    // Skill02 (Caster) is castable (BP >= 1) -> Window::Continuous MUST open and offer Skill02.
    let mut ally_skill_sim = battle(202644);
    ally_skill_sim.world.sp.current_sp = 1;
    ally_skill_sim.world.get_entity_mut("hero").unwrap().energy = 0.0;
    let primary = next(&mut ally_skill_sim);
    assert_eq!(primary.anchor.window, Window::Primary);
    ally_skill_sim.strict.decision = None;
    ally_skill_sim
        .world
        .scheduler
        .acquire_continuous_action_hold();
    for target in ["target2", "target3"] {
        ally_skill_sim
            .world
            .get_entity_mut(target)
            .unwrap()
            .is_unselectable = true;
    }
    let cont = next(&mut ally_skill_sim);
    assert_eq!(cont.anchor.window, Window::Continuous);
    assert_eq!(
        cont.legal,
        [Command::Cast {
            actor: "hero".into(),
            kind: ActionKind::Skill,
            skill_key: "Skill02".into(),
            targets: vec!["hero".into()],
        }]
    );

    // Subcase C (IRON RULE): Enemies unselectable during Window::Continuous, Basic & Skill uncastable,
    // BUT a ready ally/self-targeted Ultimate (Caster) IS castable -> Window::Continuous MUST open.
    let mut ally_ult_sim = battle(202644);
    ally_ult_sim.world.sp.current_sp = 0;
    ally_ult_sim
        .skill_sets
        .get_mut("hero")
        .unwrap()
        .skill_target_infos
        .insert("Skill03".into(), json!({"TargetType": "Caster"}));
    let open = next(&mut ally_ult_sim);
    ally_ult_sim
        .submit_strict(&open.anchor, &Command::Wait)
        .unwrap();
    let primary = next(&mut ally_ult_sim);
    assert_eq!(primary.anchor.window, Window::Primary);
    ally_ult_sim.strict.decision = None;
    ally_ult_sim
        .world
        .scheduler
        .acquire_continuous_action_hold();
    for target in ["target2", "target3"] {
        ally_ult_sim
            .world
            .get_entity_mut(target)
            .unwrap()
            .is_unselectable = true;
    }
    let cont = next(&mut ally_ult_sim);
    assert_eq!(cont.anchor.window, Window::Continuous);
    assert_eq!(
        cont.legal,
        [Command::Cast {
            actor: "hero".into(),
            kind: ActionKind::Ultimate,
            skill_key: "Skill03".into(),
            targets: vec!["hero".into()],
        }]
    );

    // Subcase D: Wave clear (!has_living_side(true)) with nested hold_depth == 2,
    // merged_attack_scope_active, and stale pending_use_skill_one_more settles cleanly.
    let mut clear_sim = battle(202644);
    clear_sim.world.get_entity_mut("hero").unwrap().energy = 0.0;
    let primary = next(&mut clear_sim);
    assert_eq!(primary.anchor.window, Window::Primary);
    clear_sim.strict.decision = None;
    clear_sim.world.scheduler.acquire_continuous_action_hold();
    clear_sim.world.scheduler.acquire_continuous_action_hold();
    clear_sim.world.merged_attack_scope_active = true;
    clear_sim
        .world
        .pending_use_skill_one_more
        .entry("hero".into())
        .or_default()
        .push(("ControlSkill01".into(), None, false));
    for target in ["target2", "target3"] {
        clear_sim.world.get_entity_mut(target).unwrap().current_hp = 0.0;
    }
    assert_eq!(clear_sim.advance_strict(5).unwrap(), Advance::SideEnded);
    assert!(!clear_sim.world.scheduler.continuous_action_hold());
    assert_eq!(clear_sim.world.scheduler.hold_depth, 0);
    assert!(!clear_sim.world.merged_attack_scope_active);
    assert!(clear_sim
        .world
        .pending_use_skill_one_more
        .get("hero")
        .is_none_or(Vec::is_empty));
}
