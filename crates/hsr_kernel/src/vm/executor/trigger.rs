//! Sequential triggers resolve the next entry against the live world. Parallel
//! triggers resolve all recipients before the first child is allowed to run.
use super::{
    str_val, BattleWorld, ConditionConsumer, ExecutionContext, RunResult, Stop, TargetConsumer, Tasks, Value,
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
            let (targets, inherent) = if let Some(pair) = resolved.take() {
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
}
