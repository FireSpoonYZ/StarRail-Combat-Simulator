//! Sequential triggers resolve the next entry against the live world. Parallel
//! triggers resolve all recipients before the first child is allowed to run.
use super::{
    eval_predicate, str_val, BattleWorld, ConditionConsumer, ExecutionContext, PredicateWorld,
    RunResult, Stop, TargetConsumer, Tasks, Value,
};
use std::sync::Arc;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct TriggerCall {
    ability: String,
    caster: String,
    targets: Vec<String>,
    delay: f64,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(in crate::vm) struct TriggerTargets {
    entries: Arc<[Value]>,
    parallel: Option<Vec<TriggerCall>>,
    casters: Option<Vec<String>>,
}

impl TriggerTargets {
    pub(super) fn resume(
        self,
        world: &mut BattleWorld,
        ctx: &mut ExecutionContext,
        selected: Vec<String>,
    ) -> RunResult {
        let resolved = match self.casters {
            None => (selected, None),
            Some(casters) => (casters, Some(selected)),
        };
        world.run_trigger_entries(&self.entries, ctx, self.parallel, Some(resolved), true)
    }
}

type BranchFrame = (Arc<[Value]>, usize, ExecutionContext);

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct ParallelBranch {
    order: usize,
    base_time: f64,
    wake_time: f64,
    on_add: Option<Arc<[Value]>>,
    frames: Vec<BranchFrame>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(in crate::vm) struct Timeline {
    queue: Vec<ParallelBranch>,
    active: ParallelBranch,
}

impl Timeline {
    pub(super) fn resume(
        mut self,
        world: &mut BattleWorld,
        ctx: &mut ExecutionContext,
        branch: Option<(&Value, bool)>,
    ) -> RunResult {
        let frame = self
            .active
            .frames
            .last_mut()
            .ok_or_else(|| "missing active parallel task".to_owned())?;
        frame.2 = std::mem::take(ctx);
        if let Some((task, passed)) = branch {
            self.active.branch(task, passed);
        }
        world.run_parallel_queue(self.queue, Some(self.active), true)
    }
}

impl ParallelBranch {
    fn branch(&mut self, task: &Value, passed: bool) {
        let list = if passed {
            task.get("SuccessTaskList")
        } else {
            task.get("FailedTaskList").or_else(|| task.get("FailTaskList"))
        };
        if let Some(tasks) = list.and_then(Value::as_array).filter(|tasks| !tasks.is_empty()) {
            let sub = self.frames.last().unwrap().2.clone();
            self.frames.push((Arc::from(tasks.as_slice()), 0, sub));
        }
    }
}

impl BattleWorld {
    pub(super) fn run_trigger(
        &mut self,
        task: &Value,
        ctx: &mut ExecutionContext,
        parallel: bool,
        can_suspend: bool,
    ) -> RunResult {
        let entries = match task["ParallelAbilityList"].as_array() {
            Some(list) if !parallel || list.iter().any(Value::is_object) => list.as_slice(),
            _ if !parallel || task.get("AbilityName").is_some() => std::slice::from_ref(task),
            _ => return Ok(()),
        };
        self.run_trigger_entries(entries, ctx, parallel.then(Vec::new), None, can_suspend)
    }

    pub(super) fn run_trigger_entries(
        &mut self,
        entries: &[Value],
        ctx: &mut ExecutionContext,
        mut parallel: Option<Vec<TriggerCall>>,
        mut resolved: Option<(Vec<String>, Option<Vec<String>>)>,
        can_suspend: bool,
    ) -> RunResult {
        for (i, entry) in entries.iter().enumerate() {
            let Some(entry) = entry.as_object() else { continue };
            let name = str_val(entry.get("AbilityName"));
            if name.is_empty() {
                self.missing_reference("ConfigAbility", &name, ctx)?;
                continue;
            }
            if name.ends_with("_Camera") || name.contains("_Camera_") {
                continue;
            }
            let (mut targets, inherent) = if let Some(pair) = resolved.take() {
                pair
            } else {
                self.sync_views_fast();
                let targets = if parallel.is_none() && !entry.contains_key("TargetType") {
                    vec![ctx.caster_id.clone()]
                } else {
                    self.task_targets(entry.get("TargetType"), ctx, can_suspend, || {
                        TargetConsumer::Trigger(Box::new(TriggerTargets {
                            entries: Arc::from(&entries[i..]),
                            parallel: parallel.take(),
                            casters: None,
                        }))
                    })?
                };
                (targets, None)
            };
            if parallel.is_some() {
                if inherent.is_none() {
                    targets = self.filter_parallel_entry_targets(entry, ctx, targets)?;
                }
                if targets.is_empty() {
                    continue;
                }
                if self.strict_unknown_tasks && !self.bundle.abilities.contains_key(&name) {
                    self.missing_reference("ConfigAbility", &name, ctx)?;
                }
            }
            let inherent = if let Some(ids) = inherent {
                ids
            } else if let Some(spec) = entry.get("AbilityInherentTargetType") {
                self.task_targets(Some(spec), ctx, can_suspend, || {
                    TargetConsumer::Trigger(Box::new(TriggerTargets {
                        entries: Arc::from(&entries[i..]),
                        parallel: parallel.take(),
                        casters: Some(targets.clone()),
                    }))
                })?
            } else {
                Vec::new()
            };
            if let Some(calls) = &mut parallel {
                let delay = self.eval_dynamic_value(entry.get("Delay"), ctx, 0.0);
                for caster in targets {
                    let targets = if inherent.is_empty() {
                        vec![caster.clone()]
                    } else {
                        inherent.clone()
                    };
                    calls.push(TriggerCall {
                        ability: name.clone(),
                        caster,
                        targets,
                        delay,
                    });
                }
                continue;
            }
            let skill = entry
                .get("IsSkillPerform")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let skill_targets = if !ctx.skill_target_ids.is_empty() {
                &ctx.skill_target_ids
            } else {
                &ctx.ability_target_ids
            };
            let allies = !targets.is_empty()
                && targets
                    .iter()
                    .all(|id| self.get_entity(id).is_some_and(|e| !e.is_enemy));
            let enemies = !targets.is_empty()
                && self.get_entity(&ctx.caster_id).is_some_and(|e| e.is_enemy)
                && targets
                    .iter()
                    .all(|id| self.get_entity(id).is_some_and(|e| e.is_enemy));
            let calls = if allies || enemies {
                targets
                    .into_iter()
                    .map(|caster| {
                        let targets = if !inherent.is_empty() {
                            inherent.clone()
                        } else if allies && skill && !skill_targets.is_empty() {
                            skill_targets.clone()
                        } else if enemies
                            && caster == ctx.caster_id
                            && skill
                            && !ctx.ability_target_ids.is_empty()
                        {
                            ctx.ability_target_ids.clone()
                        } else {
                            vec![caster.clone()]
                        };
                        TriggerCall {
                            ability: name.clone(),
                            caster,
                            targets,
                            delay: 0.0,
                        }
                    })
                    .collect()
            } else {
                let targets = if !inherent.is_empty() {
                    inherent
                } else if skill && !skill_targets.is_empty() {
                    skill_targets.clone()
                } else {
                    targets
                };
                vec![TriggerCall {
                    ability: name,
                    caster: ctx.caster_id.clone(),
                    targets,
                    delay: 0.0,
                }]
            };
            let mut result = self.run_trigger_calls(calls, ctx, false, can_suspend);
            if let Err(Stop::Paused(p)) = &mut result {
                if i + 1 < entries.len() {
                    p.push_trigger_entries(&entries[i + 1..]);
                }
            }
            result?;
        }
        if let Some(calls) = parallel {
            let timeline = calls.iter().any(|call| {
                call.delay > 0.0
                    || self
                        .bundle
                        .abilities
                        .get(&call.ability)
                        .is_some_and(|ab| Self::tasks_have_wait_timestamp(&ab.on_start))
            });
            if !timeline {
                return self.run_trigger_calls(calls, ctx, true, can_suspend);
            }
            let mut queue = Vec::new();
            for (order, call) in calls.into_iter().enumerate() {
                let Some(ab) = self.bundle.abilities.get(&call.ability) else {
                    continue;
                };
                let targets =
                    if ab.target_info_type == "SkillTargetEntityList" && !ctx.skill_target_ids.is_empty() {
                        ctx.skill_target_ids.clone()
                    } else {
                        call.targets
                    };
                let mut child = ExecutionContext::new(call.caster, call.ability);
                for &(key, value) in &ab.default_dynamic_floats {
                    child.local_dynamics.entry(key).or_insert(value);
                }
                child.ability_target_ids = targets.clone();
                child.skill_target_ids = if !ctx.skill_target_ids.is_empty() {
                    ctx.skill_target_ids.clone()
                } else {
                    targets
                };
                child.current_skill_type = ctx.current_skill_type.clone();
                child.current_attack_type = ctx.current_attack_type.clone();
                queue.push(ParallelBranch {
                    order,
                    base_time: call.delay,
                    wake_time: call.delay,
                    on_add: (!ab.on_add.is_empty()).then(|| ab.on_add.clone()),
                    frames: vec![(ab.on_start.clone(), 0, child)],
                });
            }
            let mut result = self.run_parallel_queue(queue, None, can_suspend);
            if let Err(Stop::Paused(p)) = &mut result {
                p.push_parent(ctx);
            }
            return result;
        }
        Ok(())
    }

    pub(super) fn run_trigger_calls(
        &mut self,
        calls: Vec<TriggerCall>,
        ctx: &mut ExecutionContext,
        parallel: bool,
        can_suspend: bool,
    ) -> RunResult {
        let mut calls = calls.into_iter();
        while let Some(call) = calls.next() {
            let mut sub = ExecutionContext::new(call.caster, &call.ability);
            sub.ability_target_ids = call.targets;
            sub.skill_target_ids = if !parallel && ctx.skill_target_ids.is_empty() {
                ctx.ability_target_ids.clone()
            } else {
                ctx.skill_target_ids.clone()
            };
            sub.attack_target_ids = ctx.attack_target_ids.clone();
            sub.current_skill_type = ctx.current_skill_type.clone();
            sub.current_attack_type = ctx.current_attack_type.clone();
            let mut result = self.run_triggered_ability(&call.ability, sub, ctx, can_suspend);
            if let Err(Stop::Paused(p)) = &mut result {
                if calls.len() != 0 {
                    p.push_trigger_calls(calls.collect(), parallel);
                }
                return result;
            }
            result?;
        }
        Ok(())
    }

    fn run_parallel_queue(
        &mut self,
        mut queue: Vec<ParallelBranch>,
        mut active: Option<ParallelBranch>,
        can_suspend: bool,
    ) -> RunResult {
        loop {
            let mut br = if let Some(active) = active.take() {
                active
            } else if let Some((index, _)) = queue.iter().enumerate().min_by(|(_, a), (_, b)| {
                a.wake_time
                    .total_cmp(&b.wake_time)
                    .then_with(|| a.order.cmp(&b.order))
            }) {
                queue.swap_remove(index)
            } else {
                return Ok(());
            };
            if let Some(on_add) = br.on_add.take() {
                let ctx = &mut br
                    .frames
                    .last_mut()
                    .ok_or_else(|| "missing parallel OnAdd context".to_owned())?
                    .2;
                if self
                    .added_abilities
                    .insert((ctx.caster_id.clone(), ctx.ability_name.clone()))
                {
                    let mut result = self.run_tasks(Tasks::Raw(&on_add), ctx, can_suspend, 0);
                    if let Err(Stop::Paused(p)) = &mut result {
                        p.push_timeline(Timeline { queue, active: br });
                        return result;
                    }
                    result?;
                }
            }
            while let Some((tasks, pos, ctx)) = br.frames.last_mut() {
                let Some(item) = tasks.get(*pos) else {
                    br.frames.pop();
                    continue;
                };
                *pos += 1;
                let Some(map) = item.as_object() else { continue };
                let kind = map.get("$type").and_then(Value::as_str).unwrap_or("");
                if kind == "RPG.GameCore.WaitParallelTimeStamp" {
                    let time = br.base_time + self.eval_dynamic_value(map.get("WaitTime"), ctx, 0.0);
                    if time > br.wake_time + 1e-9 {
                        br.wake_time = time;
                        queue.push(br);
                        break;
                    }
                    continue;
                }
                if kind == "RPG.GameCore.PredicateTaskList" && Self::value_has_wait_timestamp(item) {
                    self.sync_views_fast();
                    let task = item.clone();
                    let mut active_ctx = std::mem::take(ctx);
                    let passed =
                        self.check_condition(task.get("Predicate"), &mut active_ctx, can_suspend, || {
                            ConditionConsumer::Parallel(
                                Box::new(Timeline {
                                    queue: queue.clone(),
                                    active: br.clone(),
                                }),
                                Arc::new(task.clone()),
                            )
                        })?;
                    br.frames.last_mut().unwrap().2 = active_ctx;
                    br.branch(&task, passed);
                    continue;
                }
                if kind == "RPG.GameCore.IncludeTaskListTemplate" {
                    let name = str_val(map.get("Name").or_else(|| map.get("TemplateName")));
                    let modifier = ctx
                        .modifier_uid
                        .and_then(|id| self.modifier_engine.get_modifier(id))
                        .map(|m| m.name.as_str());
                    if !name.is_empty() {
                        if let Some(template) = self.bundle.find_template(&name, &ctx.ability_name, modifier) {
                            if Self::tasks_have_wait_timestamp(&template) {
                                let sub = self.build_template_sub_ctx(map, ctx, &name);
                                br.frames.push((template, 0, sub));
                                continue;
                            }
                        }
                    }
                }
                let mut result = self.run_task(item, ctx, can_suspend);
                self.remember_failure(ctx, &result);
                if let Err(Stop::Paused(p)) = &mut result {
                    p.push_timeline(Timeline { queue, active: br });
                    return result;
                }
                result?;
            }
        }
    }

    fn filter_parallel_entry_targets(
        &mut self,
        entry: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
        mut targets: Vec<String>,
    ) -> Result<Vec<String>, Stop> {
        if targets.is_empty() {
            return Ok(targets);
        }
        let abort_flags: Vec<&str> = entry
            .get("AbortBehaviorFlags")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let pred = entry.get("Predicate").filter(|p| !p.is_null());
        if abort_flags.is_empty() && pred.is_none() {
            return Ok(targets);
        }
        self.sync_views_fast();
        if !abort_flags.is_empty() {
            targets.retain(|caster| {
                !abort_flags.iter().any(|flag| {
                    <BattleWorld as PredicateWorld>::has_behavior_flag(self, caster, flag, None)
                })
            });
        }
        if let Some(pred) = pred {
            if targets.is_empty() {
                return Ok(targets);
            }
            let mut kept = Vec::with_capacity(targets.len());
            for caster in targets {
                ctx.param_entity_stack
                    .push(ctx.param_entity_id.replace(caster.clone()));
                let passed = eval_predicate(self, Some(pred), ctx);
                ctx.param_entity_id = ctx.param_entity_stack.pop().unwrap();
                let passed = passed?;
                if let Some(err) = self.random_error() {
                    return Err(err.into());
                }
                if passed {
                    kept.push(caster);
                }
            }
            targets = kept;
        }
        Ok(targets)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::{Entity, EntityId};
    use crate::expr::dotnet_hash;
    use serde_json::json;

    fn enemy(id: u32, name: &str, monster_id: i32) -> Entity {
        let mut e = Entity::new(EntityId(id), name, 100.0, 1000.0, true);
        e.monster_id = monster_id;
        e
    }

    fn set_dyn(key: &str, val: i32) -> Value {
        json!({
            "$type": "RPG.GameCore.DefineDynamicValue",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
            "DynamicKey": {"Value": key},
            "ResetValue": {"IsDynamic": false, "FixedValue": {"Value": val}},
            "ContextScope": "TargetEntity"
        })
    }

    fn compare_monster_id(hash: i32) -> Value {
        json!({
            "$type": "RPG.GameCore.ByCompareMonsterID",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
            "TargetMonsterID": {
                "IsDynamic": true,
                "PostfixExpr": {
                    "OpCodes": "AQAR",
                    "FixedValues": [],
                    "DynamicHashes": [hash]
                }
            }
        })
    }

    fn kafka_world(phase: i32, dino1_broken: bool) -> BattleWorld {
        let mut world = BattleWorld::new();
        world.set_free_run_rng_seed(Some(97));
        world.strict_unknown_tasks = true;

        let mut kafka = enemy(1, "kafka", 200401404);
        kafka.monster_phase = phase;
        kafka.max_phase = 2;
        world.add_entity(kafka);
        world.add_entity(enemy(2, "elite1", 800302201));
        world.add_entity(enemy(3, "dino0", 300301401));
        let mut dino1 = enemy(4, "dino1", 301301201);
        dino1.is_broken = dino1_broken;
        world.add_entity(dino1);

        let h_e1 = dotnet_hash("SummonEliteID_1");
        let h_e3 = dotnet_hash("SummonEliteID_3");
        let h_aiflag = dotnet_hash("AIFlag");
        world
            .entity_dynamics
            .insert(("kafka".into(), h_e1), 800302201.0);
        world
            .entity_dynamics
            .insert(("kafka".into(), h_e3), 300301401.0);
        for who in ["elite1", "dino0", "dino1"] {
            world.entity_dynamics.insert((who.into(), h_aiflag), 1.0);
        }

        world
            .bundle_mut()
            .load_global_modifier_value("EX04_Boss", &json!({}));
        if phase == 2 {
            world
                .grant_modifier_simple("kafka", "kafka", "EX04_Boss")
                .unwrap();
        }

        world
            .bundle_mut()
            .load_ability_value("kafka_main", &json!({"OnStart": [set_dyn("RanMain", 1)]}));
        world.bundle_mut().load_ability_value(
            "elite1_assist",
            &json!({"OnStart": [set_dyn("AIFlag", 1), set_dyn("RanE1", 1)]}),
        );
        world.bundle_mut().load_ability_value(
            "dino0_assist",
            &json!({"OnStart": [set_dyn("AIFlag", 8), set_dyn("RanD0", 1)]}),
        );
        world.bundle_mut().load_ability_value(
            "dino1_assist",
            &json!({"OnStart": [set_dyn("AIFlag_IF", 2), set_dyn("RanD1", 1)]}),
        );
        world.bundle_mut().load_ability_value(
            "kafka_skill_if01",
            &json!({
                "OnStart": [{
                    "$type": "RPG.GameCore.TriggerParallelAbility",
                    "ParallelAbilityList": [
                        {
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                            "AbilityName": {"Value": "kafka_main"}
                        },
                        {
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                            "Predicate": compare_monster_id(h_e1),
                            "AbilityName": {"Value": "elite1_assist"}
                        },
                        {
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                            "Predicate": compare_monster_id(h_e3),
                            "AbilityName": {"Value": "dino0_assist"}
                        },
                        {
                            "TargetType": {"$type": "RPG.GameCore.TargetFetchMonsterByID", "MonsterID": 301301201},
                            "Predicate": {
                                "$type": "RPG.GameCore.ByAnd",
                                "PredicateList": [
                                    compare_monster_id(h_e3),
                                    {
                                        "$type": "RPG.GameCore.ByCompareMonsterPhase",
                                        "CompareType": "Equal",
                                        "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 2}}
                                    },
                                    {
                                        "$type": "RPG.GameCore.ByIsContainModifier",
                                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                                        "ModifierName": {"Value": "EX04_Boss"}
                                    },
                                    {
                                        "$type": "RPG.GameCore.ByContainBehaviorFlag",
                                        "TargetType": {"$type": "RPG.GameCore.TargetFetchMonsterByID", "MonsterID": 301301201},
                                        "Flag": "Break",
                                        "Inverse": true
                                    }
                                ]
                            },
                            "AbilityName": {"Value": "dino1_assist"}
                        }
                    ]
                }]
            }),
        );
        world
    }

    #[test]
    fn parallel_trigger_predicate_matches_only_selected_elite_and_blocks_wrong_aiflag() {
        let mut p1 = kafka_world(1, false);
        let mut ctx = ExecutionContext::new("kafka", "kafka_skill_if01");
        ctx.ability_target_ids = vec!["elite1".into()];
        p1.execute_ability("kafka_skill_if01", ctx, "OnStart")
            .unwrap();
        assert_eq!(
            p1.entity_dynamics.get_str("kafka", dotnet_hash("RanMain")),
            Some(1.0)
        );
        assert_eq!(
            p1.entity_dynamics.get_str("elite1", dotnet_hash("RanE1")),
            Some(1.0)
        );
        assert_eq!(
            p1.entity_dynamics.get_str("elite1", dotnet_hash("AIFlag")),
            Some(1.0)
        );
        assert_eq!(
            p1.entity_dynamics.get_str("elite1", dotnet_hash("RanD0")),
            None
        );
        assert_eq!(
            p1.entity_dynamics.get_str("dino1", dotnet_hash("RanD1")),
            None
        );

        let mut p2 = kafka_world(2, false);
        let mut ctx2 = ExecutionContext::new("kafka", "kafka_skill_if01");
        ctx2.ability_target_ids = vec!["dino0".into()];
        p2.execute_ability("kafka_skill_if01", ctx2, "OnStart")
            .unwrap();
        assert_eq!(
            p2.entity_dynamics.get_str("dino0", dotnet_hash("RanD0")),
            Some(1.0)
        );
        assert_eq!(
            p2.entity_dynamics.get_str("dino0", dotnet_hash("AIFlag")),
            Some(8.0)
        );
        assert_eq!(
            p2.entity_dynamics.get_str("dino0", dotnet_hash("RanE1")),
            None
        );
        assert_eq!(
            p2.entity_dynamics.get_str("dino1", dotnet_hash("RanD1")),
            Some(1.0)
        );
        assert_eq!(
            p2.entity_dynamics
                .get_str("dino1", dotnet_hash("AIFlag_IF")),
            Some(2.0)
        );

        let mut p2_broken = kafka_world(2, true);
        let mut ctx3 = ExecutionContext::new("kafka", "kafka_skill_if01");
        ctx3.ability_target_ids = vec!["dino0".into()];
        p2_broken
            .execute_ability("kafka_skill_if01", ctx3, "OnStart")
            .unwrap();
        assert_eq!(
            p2_broken
                .entity_dynamics
                .get_str("dino0", dotnet_hash("RanD0")),
            Some(1.0)
        );
        assert_eq!(
            p2_broken
                .entity_dynamics
                .get_str("dino1", dotnet_hash("RanD1")),
            None
        );
    }

    #[test]
    fn parallel_trigger_turkey_param_entity_predicate_and_abort_behavior_flags() {
        let mut world = BattleWorld::new();
        world.set_free_run_rng_seed(Some(101));
        world.strict_unknown_tasks = true;

        let mut hero = Entity::new(EntityId(1), "hero", 100.0, 1000.0, false);
        hero.is_broken = true;
        world.add_entity(hero);

        world.add_entity(enemy(2, "boss", 4062000));
        world.add_entity(enemy(3, "m0", 4062010));
        world.add_entity(enemy(4, "m1", 4062010));
        world.add_entity(enemy(5, "m2", 4062010));
        let mut m3 = enemy(6, "m3", 4062010);
        m3.is_broken = true;
        world.add_entity(m3);

        world
            .bundle_mut()
            .load_global_modifier_value("Power", &json!({}));
        world
            .bundle_mut()
            .load_global_modifier_value("Frozen", &json!({"BehaviorFlagList": ["STAT_CTRL"]}));
        world.grant_modifier_simple("m1", "boss", "Power").unwrap();
        world.grant_modifier_simple("m2", "hero", "Frozen").unwrap();
        world
            .grant_modifier_simple("hero", "boss", "Frozen")
            .unwrap();

        world.bundle_mut().load_ability_value(
            "turkey_assist",
            &json!({"OnStart": [set_dyn("Assisted", 1)]}),
        );
        world
            .bundle_mut()
            .load_ability_value("asat_assist", &json!({"OnStart": [set_dyn("HitHero", 1)]}));

        let entry = |idx: i32| {
            json!({
                "TargetType": {
                    "$type": "RPG.GameCore.TargetSequence",
                    "Sequence": [
                        {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntityList"},
                        {
                            "$type": "RPG.GameCore.TargetIndex",
                            "IndexType": "IndexStrict",
                            "IndexValue": {"IsDynamic": false, "FixedValue": {"Value": idx}}
                        }
                    ]
                },
                "AbortBehaviorFlags": ["STAT_CTRL", "DisableAction", "Break"],
                "Predicate": {
                    "$type": "RPG.GameCore.ByIsContainModifier",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                    "ModifierName": {"Value": "Power"},
                    "Inverse": true
                },
                "AbilityName": {"Value": "turkey_assist"}
            })
        };

        world.bundle_mut().load_ability_value(
            "turkey_skill02",
            &json!({
                "OnStart": [
                    {
                        "$type": "RPG.GameCore.RetargetList",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
                        "Predicate": {
                            "$type": "RPG.GameCore.ByCompareMonsterID",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                            "TargetMonsterID": {"IsDynamic": false, "FixedValue": {"Value": 4062010}}
                        },
                        "TaskList": [{
                            "$type": "RPG.GameCore.TriggerParallelAbility",
                            "ParallelAbilityList": [entry(0), entry(1), entry(2), entry(3), entry(4)]
                        }]
                    },
                    {
                        "$type": "RPG.GameCore.TriggerParallelAbility",
                        "ParallelAbilityList": [{
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                            "AbortBehaviorFlags": ["STAT_CTRL", "Break", "DisableAction"],
                            "AbilityInherentTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllEnemy"},
                            "AbilityName": {"Value": "asat_assist"}
                        }]
                    }
                ]
            }),
        );

        let mut ctx = ExecutionContext::new("boss", "turkey_skill02");
        ctx.param_entity_id = Some("boss".into());
        world
            .execute_ability("turkey_skill02", ctx, "OnStart")
            .unwrap();
        assert_eq!(
            world.entity_dynamics.get_str("m0", dotnet_hash("Assisted")),
            Some(1.0)
        );
        assert_eq!(
            world.entity_dynamics.get_str("m1", dotnet_hash("Assisted")),
            None
        );
        assert_eq!(
            world.entity_dynamics.get_str("m2", dotnet_hash("Assisted")),
            None
        );
        assert_eq!(
            world.entity_dynamics.get_str("m3", dotnet_hash("Assisted")),
            None
        );
        assert_eq!(
            world
                .entity_dynamics
                .get_str("boss", dotnet_hash("HitHero")),
            Some(1.0)
        );

        // Multi-target single entry filters per candidate without dropping healthy siblings.
        let multi = json!({
            "$type": "RPG.GameCore.TriggerParallelAbility",
            "ParallelAbilityList": [{
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
                "AbortBehaviorFlags": ["STAT_CTRL", "DisableAction", "Break"],
                "Predicate": {
                    "$type": "RPG.GameCore.ByIsContainModifier",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                    "ModifierName": {"Value": "Power"},
                    "Inverse": true
                },
                "AbilityName": {"Value": "asat_assist"}
            }]
        });
        let mut multi_ctx = ExecutionContext::new("boss", "turkey_skill02");
        multi_ctx.param_entity_id = Some("keep_me".into());
        world.execute_task(&multi, &mut multi_ctx).unwrap();
        assert_eq!(multi_ctx.param_entity_id.as_deref(), Some("keep_me"));
        assert_eq!(
            world.entity_dynamics.get_str("m0", dotnet_hash("HitHero")),
            Some(1.0)
        );
        assert_eq!(
            world.entity_dynamics.get_str("m1", dotnet_hash("HitHero")),
            None
        );
        assert_eq!(
            world.entity_dynamics.get_str("m2", dotnet_hash("HitHero")),
            None
        );
        assert_eq!(
            world.entity_dynamics.get_str("m3", dotnet_hash("HitHero")),
            None
        );
    }

    #[test]
    fn parallel_trigger_resumes_cleanly_across_paused_target_and_inherent_draws() {
        let build = || {
            let mut world = BattleWorld::new();
            world.set_free_run_rng_seed(Some(131));
            world.strict_unknown_tasks = true;
            world.add_entity(Entity::new(EntityId(1), "hero_a", 100.0, 1000.0, false));
            world.add_entity(Entity::new(EntityId(2), "hero_b", 100.0, 1000.0, false));
            world.add_entity(enemy(3, "leader", 1000));
            world.add_entity(enemy(4, "ally_ok", 1001));
            world.add_entity(enemy(5, "ally_disabled", 1002));
            world.add_entity(enemy(6, "ally_unmarked", 1003));

            world
                .bundle_mut()
                .load_global_modifier_value("Eligible", &json!({}));
            world.bundle_mut().load_global_modifier_value(
                "Locked",
                &json!({"BehaviorFlagList": ["DisableAction"]}),
            );
            world
                .grant_modifier_simple("ally_ok", "leader", "Eligible")
                .unwrap();
            world
                .grant_modifier_simple("ally_disabled", "leader", "Eligible")
                .unwrap();
            world
                .grant_modifier_simple("ally_disabled", "leader", "Locked")
                .unwrap();

            world.bundle_mut().load_ability_value(
                "assist_child",
                &json!({
                    "OnStart": [
                        set_dyn("RanAssist", 1),
                        {
                            "$type": "RPG.GameCore.DefineDynamicValue",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                            "DynamicKey": {"Value": "Targeted"},
                            "ResetValue": {"IsDynamic": false, "FixedValue": {"Value": 1}},
                            "ContextScope": "TargetEntity"
                        }
                    ]
                }),
            );
            world.bundle_mut().load_ability_value(
                "leader_child",
                &json!({"OnStart": [set_dyn("RanLeader", 1)]}),
            );
            world.bundle_mut().load_ability_value(
                "parallel_suspend",
                &json!({
                    "OnStart": [{
                        "$type": "RPG.GameCore.TriggerParallelAbility",
                        "ParallelAbilityList": [
                            {
                                "TargetType": {
                                    "$type": "RPG.GameCore.TargetSequence",
                                    "Sequence": [
                                        {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllTeammate"},
                                        {"$type": "RPG.GameCore.TargetShuffle"},
                                        {"$type": "RPG.GameCore.TargetTake", "Count": {"IsDynamic": false, "FixedValue": {"Value": 1}}}
                                    ]
                                },
                                "AbortBehaviorFlags": ["DisableAction"],
                                "Predicate": {
                                    "$type": "RPG.GameCore.ByIsContainModifier",
                                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                                    "ModifierName": {"Value": "Eligible"}
                                },
                                "AbilityInherentTargetType": {
                                    "$type": "RPG.GameCore.TargetSequence",
                                    "Sequence": [
                                        {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllEnemy"},
                                        {"$type": "RPG.GameCore.TargetShuffle"},
                                        {"$type": "RPG.GameCore.TargetTake", "Count": {"IsDynamic": false, "FixedValue": {"Value": 1}}}
                                    ]
                                },
                                "AbilityName": {"Value": "assist_child"}
                            },
                            {
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                                "AbilityName": {"Value": "leader_child"}
                            }
                        ]
                    }]
                }),
            );
            world
        };

        let snapshot = |world: &BattleWorld| {
            let h_assist = dotnet_hash("RanAssist");
            let h_leader = dotnet_hash("RanLeader");
            let h_tgt = dotnet_hash("Targeted");
            (
                world.entity_dynamics.get_str("ally_ok", h_assist),
                world.entity_dynamics.get_str("ally_disabled", h_assist),
                world.entity_dynamics.get_str("ally_unmarked", h_assist),
                world.entity_dynamics.get_str("leader", h_leader),
                world.entity_dynamics.get_str("hero_a", h_tgt),
                world.entity_dynamics.get_str("hero_b", h_tgt),
            )
        };

        let ctx = ExecutionContext::new("leader", "parallel_suspend");
        let mut direct = build();
        direct
            .execute_ability("parallel_suspend", ctx.clone(), "OnStart")
            .unwrap();

        // Resuming with default RNG draws matches direct execution bit-for-bit.
        let mut paused = build();
        paused.pause_retargets(true).unwrap();
        let mut cont = paused
            .execute_resumable_ability("parallel_suspend", ctx.clone(), "OnStart")
            .unwrap();
        while let Some(point) = paused.pending_random() {
            paused.resume_ability(&mut cont, &point.id, None).unwrap();
        }
        assert!(cont.is_none());
        assert_eq!(paused.random_events(), direct.random_events());
        assert_eq!(snapshot(&paused), snapshot(&direct));

        let keep_first = |p: &crate::vm::random::RandomPoint, want: &str| -> String {
            p.candidates
                .iter()
                .find(|c| c.value != want)
                .expect("expected alternate candidate to place in tail slot")
                .value
                .clone()
        };

        // Selecting an aborted or predicate-failing caster consumes zero inherent draws,
        // while Entry 1 still runs.
        for rejected in ["ally_disabled", "ally_unmarked"] {
            let mut world = build();
            world.pause_retargets(true).unwrap();
            let mut cont = world
                .execute_resumable_ability("parallel_suspend", ctx.clone(), "OnStart")
                .unwrap();
            while let Some(p) = world.pending_random() {
                assert!(
                    !p.candidates.iter().any(|c| c.value == "hero_a"),
                    "{rejected} caster must skip AbilityInherentTargetType draw: {p:?}"
                );
                let pick = keep_first(&p, rejected);
                world.resume_ability(&mut cont, &p.id, Some(&pick)).unwrap();
            }
            assert!(cont.is_none());
            assert_eq!(
                snapshot(&world),
                (None, None, None, Some(1.0), None, None),
                "unexpected result for rejected caster {rejected}"
            );
        }

        // Selecting the eligible caster advances to AbilityInherentTargetType and resumes cleanly.
        let mut run_eligible = build();
        run_eligible.pause_retargets(true).unwrap();
        let mut cont_ok = run_eligible
            .execute_resumable_ability("parallel_suspend", ctx, "OnStart")
            .unwrap();
        let mut saw_inherent = false;
        while let Some(p) = run_eligible.pending_random() {
            let pick = if p.candidates.iter().any(|c| c.value == "hero_b") {
                saw_inherent = true;
                keep_first(&p, "hero_b")
            } else {
                keep_first(&p, "ally_ok")
            };
            run_eligible
                .resume_ability(&mut cont_ok, &p.id, Some(&pick))
                .unwrap();
        }
        assert!(cont_ok.is_none());
        assert!(saw_inherent);
        assert_eq!(
            snapshot(&run_eligible),
            (Some(1.0), None, None, Some(1.0), None, Some(1.0))
        );
    }

    #[test]
    fn parallel_trigger_predicate_errors_and_unsuspendable_random_chance_fail_closed() {
        let mut world = BattleWorld::new();
        world.set_free_run_rng_seed(Some(149));
        world.strict_unknown_tasks = true;
        world.add_entity(enemy(1, "boss", 1000));
        world
            .bundle_mut()
            .load_ability_value("child", &json!({"OnStart": [set_dyn("Ran", 1)]}));

        let bad_pred = json!({
            "$type": "RPG.GameCore.TriggerParallelAbility",
            "ParallelAbilityList": [{
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                "Predicate": {"$type": "RPG.GameCore.ByUnknownPredicate"},
                "AbilityName": {"Value": "child"}
            }]
        });
        let mut ctx = ExecutionContext::new("boss", "root");
        ctx.param_entity_id = Some("outer_param".into());
        assert!(world.execute_task(&bad_pred, &mut ctx).is_err());
        assert_eq!(ctx.param_entity_id.as_deref(), Some("outer_param"));
        assert!(ctx.param_entity_stack.is_empty());
        assert_eq!(
            world.entity_dynamics.get_str("boss", dotnet_hash("Ran")),
            None
        );

        let mut paused = BattleWorld::new();
        paused.set_free_run_rng_seed(Some(149));
        paused.strict_unknown_tasks = true;
        paused.add_entity(enemy(1, "boss", 1000));
        paused
            .bundle_mut()
            .load_ability_value("child", &json!({"OnStart": [set_dyn("Ran", 1)]}));
        paused.bundle_mut().load_ability_value(
            "rand_pred",
            &json!({
                "OnStart": [{
                    "$type": "RPG.GameCore.TriggerParallelAbility",
                    "ParallelAbilityList": [{
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                        "Predicate": {
                            "$type": "RPG.GameCore.ByRandomChance",
                            "Chance": {"IsDynamic": false, "FixedValue": {"Value": 0.5}}
                        },
                        "AbilityName": {"Value": "child"}
                    }]
                }]
            }),
        );
        paused.pause_random_chances(true).unwrap();
        let err = paused
            .execute_ability(
                "rand_pred",
                ExecutionContext::new("boss", "rand_pred"),
                "OnStart",
            )
            .unwrap_err();
        assert!(err.contains("unsupported random continuation"), "{err}");
        assert_eq!(paused.random_cursor(), 0);
        assert_eq!(
            paused.entity_dynamics.get_str("boss", dotnet_hash("Ran")),
            None
        );
    }
}
