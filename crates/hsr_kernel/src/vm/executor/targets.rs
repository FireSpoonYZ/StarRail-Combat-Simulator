//! Callers of a suspended target expression. Task accounting and any already
//! resolved arguments belong to the caller, not to the next draw.
use super::{
    eval_predicate, str_val, BattleWorld, ExecutionContext, FxHashMap, RetargetMatches, RunResult,
    Stop, Tasks, Value,
};
use crate::vm::{
    ir::pred_contains_random_chance,
    random::RandomKind,
    target_alias::{filter_random_targets, shuffle_targets, TargetResolution, TargetStop},
};
use std::sync::Arc;

type TaskMap = serde_json::Map<String, Value>;
type Task = Arc<TaskMap>;

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub(in crate::vm) enum Visit {
    Each,
    List,
    Retry,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(in crate::vm) enum TargetConsumer {
    Trigger(Box<super::trigger::TriggerTargets>),
    Candidates(Arc<Value>, Visit),
    Filtered(Arc<Value>, Visit),
    List(Arc<Value>),
    Refetch(Arc<Value>),
    Loop(Arc<[Value]>),
    Projectile(Arc<[Value]>),
    Damage(Task),
    Split(Task),
    Modifier(Task),
    Infect(Task),
    InsertActors(Task, String),
    InsertTargets(Task, String, Vec<String>),
    Owners(Task),
    Params(String, Vec<String>, bool),
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct TargetView {
    limbo: bool,
    phase: bool,
    pending_dead: bool,
}

impl TargetView {
    fn save(world: &BattleWorld) -> Self {
        Self {
            limbo: world.include_limbo,
            phase: world.include_phase_limbo,
            pending_dead: world.include_pending_dead_enemies,
        }
    }

    fn restore(self, world: &mut BattleWorld) {
        world.include_limbo = self.limbo;
        world.include_phase_limbo = self.phase;
        world.include_pending_dead_enemies = self.pending_dead;
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct PendingTargets {
    pending: Box<TargetResolution>,
    view: TargetView,
    consumer: TargetConsumer,
}

impl PendingTargets {
    pub(super) fn valid_checkpoint(&self, point: &crate::vm::random::RandomPoint) -> bool {
        self.pending.valid_checkpoint(point)
    }

    pub(super) fn resume(
        self,
        world: &mut BattleWorld,
        ctx: &mut ExecutionContext,
        index: usize,
    ) -> RunResult {
        let Self {
            pending,
            view,
            consumer,
        } = self;
        let prev = TargetView::save(world);
        view.restore(world);
        let result = pending.resume(world, ctx, index);
        prev.restore(world);
        let targets = match result {
            Ok(targets) => targets,
            Err(TargetStop::Paused(pending)) => {
                return Err(Stop::pause_targets(
                    Self {
                        pending,
                        view,
                        consumer,
                    },
                    ctx,
                ))
            }
            Err(TargetStop::Error(error)) => return Err(error.into()),
        };
        match consumer {
            TargetConsumer::Trigger(tail) => tail.resume(world, ctx, targets),
            TargetConsumer::Candidates(task, visit) => {
                world.filter_visit(&task, ctx, visit, targets, true)
            }
            TargetConsumer::Filtered(task, visit) => {
                world.finish_visit(&task, ctx, visit, targets, true)
            }
            TargetConsumer::List(task) => world.visit_body(&task, ctx, Visit::List, targets, true),
            TargetConsumer::Refetch(task) => {
                if !targets.is_empty() {
                    ctx.template_param_targets = targets;
                }
                world.run_visit(&task, ctx, Visit::Retry, true)
            }
            TargetConsumer::Projectile(body) => world.execute_retarget_tasks(&body, ctx, targets, None, true),
            TargetConsumer::Loop(body) => world.execute_loop_target_list(&body, ctx, targets, true),
            TargetConsumer::Damage(map) => world.run_damage_targets(&map, ctx, targets, true),
            TargetConsumer::Split(map) => {
                world.apply_damage_split(&map, ctx, targets);
                Ok(())
            }
            TargetConsumer::Modifier(map) => world.prepare_add_modifier(&map, ctx, targets, true),
            TargetConsumer::Infect(map) => Ok(world.infect_targets(&map, ctx, targets)?),
            TargetConsumer::InsertActors(map, priority) => {
                world.resolve_insert_targets(&map, ctx, priority, targets, true)
            }
            TargetConsumer::InsertTargets(map, priority, actors) => {
                Ok(world.insert_with_targets(&map, ctx, priority, actors, targets)?)
            }
            TargetConsumer::Owners(map) => world.resolve_entity_params(&map, ctx, targets, true),
            TargetConsumer::Params(key, owners, append) => {
                world.set_entity_params(key, owners, targets, append);
                Ok(())
            }
        }
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(super) enum VisitScope {
    Retry(Box<ExecutionContext>),
    List {
        targets: Vec<String>,
        locals: FxHashMap<i32, f64>,
        dynamics: Option<Arc<FxHashMap<i32, f64>>>,
        strings: FxHashMap<String, String>,
    },
}

impl VisitScope {
    pub(super) fn finish(self, ctx: &mut ExecutionContext, mut result: RunResult) -> RunResult {
        if let Err(Stop::Paused(p)) = &mut result {
            p.push_visit(self);
        } else {
            match self {
                Self::Retry(mut parent) => {
                    if result.is_ok() {
                        if ctx.damage_data.is_some() {
                            parent.damage_data = ctx.damage_data.take();
                        }
                        if ctx.heal_data.is_some() {
                            parent.heal_data = ctx.heal_data.take();
                        }
                        parent.set_delay_zero_batch = std::mem::take(&mut ctx.set_delay_zero_batch);
                        parent.set_delay_zero_prev_av =
                            std::mem::take(&mut ctx.set_delay_zero_prev_av);
                    }
                    *ctx = *parent;
                }
                Self::List {
                    targets,
                    locals,
                    dynamics,
                    strings,
                } => {
                    ctx.param_entity_id = ctx
                        .param_entity_stack
                        .pop()
                        .ok_or_else(|| "missing RetargetList param scope".to_owned())?;
                    ctx.template_param_targets = targets;
                    ctx.local_dynamics = locals;
                    ctx.template_dynamics = dynamics;
                    ctx.custom_strings = strings;
                }
            }
        }
        result
    }
}

impl BattleWorld {
    pub(in crate::vm) fn task_targets(
        &mut self,
        spec: Option<&Value>,
        ctx: &mut ExecutionContext,
        can_suspend: bool,
        tail: impl FnOnce() -> TargetConsumer,
    ) -> Result<Vec<String>, Stop> {
        let result = self.resolve_targets_at_draw(spec, ctx, can_suspend);
        self.await_targets(result, ctx, tail)
    }

    fn await_targets(
        &self,
        result: Result<Vec<String>, TargetStop>,
        ctx: &mut ExecutionContext,
        tail: impl FnOnce() -> TargetConsumer,
    ) -> Result<Vec<String>, Stop> {
        match result {
            Ok(targets) => Ok(targets),
            Err(TargetStop::Error(error)) => Err(error.into()),
            Err(TargetStop::Paused(pending)) => Err(Stop::pause_targets(
                PendingTargets {
                    pending,
                    view: TargetView::save(self),
                    consumer: tail(),
                },
                ctx,
            )),
        }
    }

    fn visit_view(&mut self, task: &Value, visit: Visit) -> TargetView {
        let prev = TargetView::save(self);
        if !prev.limbo && task["IncludeLimbo"] == true {
            match visit {
                Visit::List => self.include_limbo = true,
                _ => {
                    self.include_limbo = true;
                    self.include_phase_limbo = true;
                }
            }
        }
        prev
    }

    // Preserve the established dev-seed single draw only when the alias and
    // ByRandom would both choose uniformly from the same unfiltered pool.
    fn equivalent_single(&self, task: &Value, ctx: &ExecutionContext, visit: Visit) -> Result<Option<Vec<String>>, String> {
        if self.free_run_rng_seed.is_none() || !matches!(visit, Visit::Each)
            || task["ByRandom"] != true || task.get("Predicate").is_some()
            || task["IncludeLimbo"] == true || self.include_limbo
            || task["$type"] != "RPG.GameCore.Retarget"
        {
            return Ok(None);
        }
        let spec = &task["TargetType"];
        let Some(alias) = spec["Alias"].as_str() else { return Ok(None) };
        let source = match alias {
            "TauntOrRandomEnemy" => "AllEnemy",
            "TauntOrRandomEnemyWithoutServant" => "AllEnemyIgnoreServant",
            _ => return Ok(None),
        };
        if spec["$type"] != "RPG.GameCore.TargetAlias" || spec.as_object().is_none_or(|o| o.len() != 2)
            || self.bundle.global_target_aliases.contains_key(alias)
            || task.get("MaxNumber").is_none()
            || self.random_number(ctx, RandomKind::Retarget, task.get("MaxNumber"))? != 1.0
        {
            return Ok(None);
        }
        let pool = crate::vm::target_alias::resolve_target_alias(self, source, ctx);
        if pool.iter().any(|id| self.get_entity(id).is_some_and(|e| e.in_deathrattle_limbo)) {
            return Ok(None);
        }
        if let Some(taunt) = self.taunt_random_enemy_override(ctx, &pool)? {
            return Ok(Some(vec![taunt]));
        }
        Ok(Some(pool))
    }

    pub(super) fn run_visit(
        &mut self,
        task: &Value,
        ctx: &mut ExecutionContext,
        visit: Visit,
        can_suspend: bool,
    ) -> RunResult {
        self.sync_views_fast();
        if matches!(visit, Visit::Each) && task["IncludeLimbo"] == true && !self.include_limbo
            && (ctx.template_param_target_spec.is_some()
                || (!ctx.template_param_targets.is_empty()
                    && task["TargetType"]["Alias"] == "TemplateParamEntityList"))
            && ctx.template_param_targets.iter().all(|id| {
                self.get_entity(id).is_some_and(|e| e.current_hp <= 0.0 && !e.is_infinite_hp)
            })
        {
            let scope = VisitScope::Retry(Box::new(ctx.clone()));
            let result = self.retry_visit(task, ctx, can_suspend);
            return scope.finish(ctx, result);
        }
        if let Some(pool) = self.equivalent_single(task, ctx, visit)? {
            return self.finish_visit(task, ctx, visit, pool, can_suspend);
        }
        let prev = self.visit_view(task, visit);
        let suppress = ctx.suppress_damage_retarget_oracle;
        let mut prev_want_mods = None;
        if !matches!(visit, Visit::List) && self.free_run_rng_seed.is_none()
            && !task.get("TaskList").is_some_and(|tl| self.json_task_may_deal_damage(tl, ctx, 0))
        {
            ctx.suppress_damage_retarget_oracle = true;
            if self.has_enemy_retarget_oracle() {
                let mut mods = Vec::new();
                if let Some(tl) = task.get("TaskList") {
                    self.collect_task_modifier_names_with_templates(tl, ctx, 0, &mut mods);
                }
                prev_want_mods = Some(std::mem::replace(&mut ctx.retarget_want_mods, mods));
            }
        }
        let result = self.task_targets(task.get("TargetType"), ctx, can_suspend, || {
            TargetConsumer::Candidates(Arc::new(task.clone()), visit)
        });
        prev.restore(self);
        if !matches!(result, Err(Stop::Paused(_))) {
            ctx.suppress_damage_retarget_oracle = suppress;
            if let Some(previous) = prev_want_mods {
                ctx.retarget_want_mods = previous;
            }
        }
        self.filter_visit(task, ctx, visit, result?, can_suspend)
    }

    fn filter_visit(
        &mut self,
        task: &Value,
        ctx: &mut ExecutionContext,
        visit: Visit,
        mut candidates: Vec<String>,
        can_suspend: bool,
    ) -> RunResult {
        let prev = TargetView::save(self);
        if !matches!(visit, Visit::List) {
            self.visit_view(task, visit);
            let spec = &task["TargetType"];
            let dying = spec["$type"] == "RPG.GameCore.TargetQuery"
                && spec["AliveStateMask"].as_str().is_some_and(|m| {
                    m.contains("Bit_Dying") || m.contains("Bit_Deathrattle") || m.contains("Dead")
                })
                || spec["Alias"]
                    .as_str()
                    .is_some_and(|a| a.contains("DyingCharacter"));
            if !self.include_limbo && !dying {
                candidates.retain(|cid| {
                    !self.get_entity(cid).is_some_and(|e| {
                        e.current_hp <= 0.0 && !e.is_infinite_hp && e.in_deathrattle_limbo
                    })
                });
            }
        }
        // A bounce reselects from live targets first. Only retry a drained pool
        // with IncludeLimbo; fixed and all-target visits use the requested mask.
        if task["$type"] == "GLOABNLLLEL" && matches!(visit, Visit::Each) && !prev.limbo {
            candidates.retain(|id| self.get_entity(id).is_some_and(|e| e.death_state() == crate::entity::DeathState::Alive));
        }
        let pred = task.get("Predicate");
        let matched =
            if can_suspend && self.free_run_rng_seed.is_some() && pred_contains_random_chance(pred)
            {
                let result =
                    filter_random_targets(self, ctx, &task["Predicate"], Vec::new(), candidates);
                self.await_targets(result, ctx, || {
                    TargetConsumer::Filtered(Arc::new(task.clone()), visit)
                })
            } else {
                let mut matched = Vec::with_capacity(candidates.len());
                let result = candidates
                    .into_iter()
                    .try_for_each(|cid| -> Result<(), Stop> {
                        ctx.param_entity_stack
                            .push(ctx.param_entity_id.replace(cid.clone()));
                        let passed = eval_predicate(self, pred, ctx);
                        ctx.param_entity_id = ctx.param_entity_stack.pop().unwrap();
                        if passed? {
                            matched.push(cid);
                        }
                        Ok(())
                    });
                result.map(|()| matched)
            };
        prev.restore(self);
        self.finish_visit(task, ctx, visit, matched?, can_suspend)
    }

    fn finish_visit(
        &mut self,
        task: &Value,
        ctx: &mut ExecutionContext,
        visit: Visit,
        matched: Vec<String>,
        can_suspend: bool,
    ) -> RunResult {
        let map = task
            .as_object()
            .ok_or_else(|| "invalid suspended retarget task".to_owned())?;
        if task["$type"] == "RPG.GameCore.RetargetPerSequence" {
            let slots = task["SequenceList"].as_array().ok_or_else(|| "missing SequenceList".to_owned())?;
            if task["RandomTargetOnlyForBackup"] == true {
                return Err("unsupported RetargetPerSequence backup shuffle".to_owned().into());
            }
            if matched.is_empty() || slots.is_empty() {
                return Ok(());
            }
            return self.run_sequence_targets(ctx, slots, matched, Vec::new(), can_suspend);
        }
        let matched = if matches!(visit, Visit::List) {
            if self.free_run_rng_seed.is_some() && task["ByRandom"] == true {
                // 4.8 wire 2337, 0x18CF470CD..47167: full shuffle before a positive cap.
                let kind = RandomKind::Retarget;
                let limit = match map.get("MaxNumber") {
                    Some(spec) => {
                        let n = self.random_number(ctx, kind, Some(spec))?;
                        if n.fract() != 0.0 {
                            return Err(self.random_gap(ctx, kind, "invalid random MaxNumber").into());
                        }
                        if n > 0.0 { n as usize } else { matched.len() }
                    }
                    None => matched.len(),
                };
                let result = shuffle_targets(self, ctx, matched, can_suspend, Some(limit));
                self.await_targets(result, ctx, || TargetConsumer::List(Arc::new(task.clone())))?
            } else {
                matched
            }
        } else {
            match self.limit_retarget_matches(map, ctx, matched, can_suspend)? {
                RetargetMatches::Ready(targets) => targets,
                RetargetMatches::Paused(draw) => {
                    return Err(Stop::pause_retarget(task, ctx, None, draw))
                }
            }
        };
        self.visit_body(task, ctx, visit, matched, can_suspend)
    }

    fn visit_body(
        &mut self,
        task: &Value,
        ctx: &mut ExecutionContext,
        visit: Visit,
        matched: Vec<String>,
        can_suspend: bool,
    ) -> RunResult {
        if matched.is_empty() {
            if matches!(visit, Visit::Each) && task["IncludeLimbo"] == true && !self.include_limbo {
                let scope = VisitScope::Retry(Box::new(ctx.clone()));
                let result = self.run_visit(task, ctx, Visit::Retry, can_suspend);
                return scope.finish(ctx, result);
            }
            if let Some(body) = task["FailedTaskList"].as_array() {
                self.run_tasks(Tasks::Raw(body), ctx, can_suspend, 0)?;
            }
            return Ok(());
        }
        let Some(body) = task["TaskList"].as_array() else {
            return Ok(());
        };
        if matches!(visit, Visit::List) {
            ctx.param_entity_stack
                .push(ctx.param_entity_id.replace(matched[0].clone()));
            let scope = VisitScope::List {
                targets: std::mem::replace(&mut ctx.template_param_targets, matched),
                locals: ctx.local_dynamics.clone(),
                dynamics: ctx.template_dynamics.clone(),
                strings: ctx.custom_strings.clone(),
            };
            let result = self.run_tasks(Tasks::Raw(body), ctx, can_suspend, 0);
            scope.finish(ctx, result)
        } else {
            self.execute_retarget_tasks(body, ctx, matched, None, can_suspend)
        }
    }

    fn retry_visit(
        &mut self,
        task: &Value,
        ctx: &mut ExecutionContext,
        can_suspend: bool,
    ) -> RunResult {
        if let Some(spec) = ctx
            .template_param_target_spec
            .clone()
        {
            self.sync_views_fast();
            let prev = self.visit_view(task, Visit::Retry);
            let result = self.task_targets(Some(&spec), ctx, can_suspend, || {
                TargetConsumer::Refetch(Arc::new(task.clone()))
            });
            prev.restore(self);
            let targets = result?;
            if !targets.is_empty() {
                ctx.template_param_targets = targets;
            }
        }
        self.run_visit(task, ctx, Visit::Retry, can_suspend)
    }

    pub(super) fn resolve_entity_params(
        &mut self,
        map: &TaskMap,
        ctx: &mut ExecutionContext,
        mut owners: Vec<String>,
        can_suspend: bool,
    ) -> RunResult {
        if owners.is_empty() {
            let fallback = ctx.modifier_owner_id.as_ref().unwrap_or(&ctx.caster_id);
            if !fallback.is_empty() {
                owners.push(fallback.clone());
            }
        }
        let key = str_val(map.get("DynamicKey"));
        let append = matches!(map.get("$type").and_then(Value::as_str),
            Some("RPG.GameCore.AddDynamicEntityParam" | "AddDynamicEntityParam"));
        let vals = if let Some(spec) = map
            .get("ParamTargetType")
            .filter(|spec| spec["Alias"] != "None")
        {
            self.task_targets(Some(spec), ctx, can_suspend, || {
                TargetConsumer::Params(key.clone(), owners.clone(), append)
            })?
        } else {
            Vec::new()
        };
        self.set_entity_params(key, owners, vals, append);
        Ok(())
    }

    fn set_entity_params(&mut self, key: String, owners: Vec<String>, vals: Vec<String>, append: bool) {
        if key.is_empty() || (append && vals.is_empty()) {
            return;
        }
        for owner in owners.into_iter().filter(|id| !id.is_empty()) {
            if append {
                self.dynamic_entity_params.entry((owner, key.clone())).or_default().extend_from_slice(&vals);
            } else if vals.is_empty() {
                self.dynamic_entity_params.remove(&(owner, key.clone()));
            } else {
                self.dynamic_entity_params
                    .insert((owner, key.clone()), vals.clone());
            }
        }
    }

    pub(super) fn apply_damage_split(
        &mut self,
        map: &TaskMap,
        ctx: &ExecutionContext,
        raw_targets: Vec<String>,
    ) {
        let owner = ctx.modifier_owner_id.as_ref().unwrap_or(&ctx.caster_id);
        let mut targets = Vec::new();
        for id in raw_targets {
            if !id.is_empty()
                && id != "__LEVEL__"
                && &id != owner
                && !targets.contains(&id)
                && self
                    .get_entity(&id)
                    .is_some_and(|e| e.current_hp > 0.0 || e.is_infinite_hp)
            {
                targets.push(id);
            }
        }
        if !targets.is_empty() {
            let own = self
                .eval_dynamic_value(map.get("SelfSplitRatio"), ctx, 1.0)
                .max(0.0);
            let other = self
                .eval_dynamic_value(map.get("TargetSplitRatio"), ctx, 0.0)
                .max(0.0);
            if let Some(top) = self.hit_damage_split_stack.last_mut() {
                top.0 *= own;
                top.1.push((targets, other));
            }
        }
    }
}

#[cfg(test)]
mod tests;
