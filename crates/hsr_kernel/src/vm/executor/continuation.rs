//! Saved Rust call tails, innermost first. A paused list keeps its live path and
//! depth in the world; only a new list (offset zero) enters another task scope.
use super::listeners::{AddEvents, FinishAdd, ListenerTail};
use super::{eval_predicate, AfterAttack, BattleWorld, ExecutionContext, FxHashMap, Value};
use crate::vm::{
    ir::CompiledTask,
    ops::{combat::DamageFrame, modifier::PreparedModifier},
    random::{RandomId, RetargetDraw, RetargetMatches},
};
use std::{collections::VecDeque, sync::Arc};

#[derive(Clone, Debug)]
pub struct AbilityContinuation {
    task: PendingTask,
    ctx: Box<ExecutionContext>,
    rest: VecDeque<Frame>,
}

#[derive(Clone, Debug)]
enum PendingTask {
    RandomConfig(Arc<Value>),
    Crit(Box<DamageFrame>),
    Modifier {
        task: Arc<serde_json::Map<String, Value>>,
        prepared: Box<PreparedModifier>,
        index: usize,
    },
    Chance([Option<Arc<[Value]>>; 2]),
    Retarget {
        draw: RetargetDraw,
        body: Arc<[Value]>,
        retry: Option<Box<ExecutionContext>>,
    },
}

#[derive(Clone, Debug)]
enum Frame {
    Raw(Arc<[Value]>, usize),
    Compiled(Arc<[CompiledTask]>, usize),
    EndAbility,
    AfterAttack(Box<AfterAttack>),
    Parent(Arc<ExecutionContext>),
    EndTemplate(Box<TemplateScope>),
    TargetList(Box<TargetListTail>),
    Listener(Box<ListenerTail>),
    AddEvents(Box<AddEvents>),
    FinishAdd(Box<FinishAdd>),
    Repeat {
        body: Arc<[Value]>,
        predicate: Option<Arc<Value>>,
        remaining: usize,
    },
}

#[derive(Clone, Debug)]
struct TargetScope {
    targets: Option<Vec<String>>,
    dynamics: Option<Arc<FxHashMap<i32, f64>>>,
    strings: FxHashMap<String, String>,
}

#[derive(Clone, Debug)]
struct TargetListTail {
    scope: Option<TargetScope>,
    remaining: std::vec::IntoIter<String>,
    body: Option<Arc<[Value]>>,
    retry_parent: Option<Box<ExecutionContext>>,
    loop_locals: Option<FxHashMap<i32, f64>>,
    batch: bool,
}

/// Template locals are scoped; damage, healing and unrelated context writes pass through.
#[derive(Clone, Debug)]
pub(in crate::vm) struct TemplateScope {
    compiled: bool,
    dynamics: Option<Arc<FxHashMap<i32, f64>>>,
    shadowed: Vec<(i32, Option<f64>)>,
    strings: FxHashMap<String, String>,
    sequences: Option<Arc<FxHashMap<String, Arc<[Value]>>>>,
    param: Option<String>,
    targets: Vec<String>,
    spec: Option<Arc<Value>>,
}

impl TemplateScope {
    pub(in crate::vm) fn save(ctx: &ExecutionContext, compiled: bool) -> Self {
        Self {
            compiled,
            dynamics: ctx.template_dynamics.clone(),
            shadowed: Vec::new(),
            strings: ctx.custom_strings.clone(),
            sequences: ctx.template_param_sequences.clone(),
            param: ctx.param_entity_id.clone(),
            targets: ctx.template_param_targets.clone(),
            spec: ctx.template_param_target_spec.clone(),
        }
    }

    pub(in crate::vm) fn shadow(&mut self, key: i32, previous: Option<f64>) {
        if !self.shadowed.iter().any(|(k, _)| *k == key) {
            self.shadowed.push((key, previous));
        }
    }

    fn restore(self, world: &BattleWorld, ctx: &mut ExecutionContext) {
        let site = if self.compiled { "world.exec_compiled_include_template" } else { "world.exec_include_template" };
        if world.internal_trace.is_enabled() {
            crate::vm::ops::turn::emit_template_map_restore(
                &world.internal_trace, world.current_av, &format!("{site}.template_restore"),
                ctx.template_dynamics.as_deref(), self.dynamics.as_deref(),
            );
        }
        ctx.template_dynamics = self.dynamics;
        for (key, previous) in self.shadowed.into_iter().rev() {
            let before = if let Some(value) = previous {
                ctx.local_dynamics.insert(key, value)
            } else {
                ctx.local_dynamics.remove(&key)
            };
            if world.internal_trace.is_enabled() {
                world.internal_trace.record(
                    world.current_av,
                    crate::internal_trace::InternalEventKind::DynamicContextRestore {
                        site: format!("{site}.local_restore"),
                        key_hash: key,
                        before,
                        restored: previous,
                    },
                );
            }
        }
        ctx.custom_strings = self.strings;
        ctx.template_param_sequences = self.sequences;
        ctx.param_entity_id = self.param;
        ctx.template_param_targets = self.targets;
        ctx.template_param_target_spec = self.spec;
    }
}

#[derive(Clone, Copy)]
pub(super) enum Tasks<'a> {
    Raw(&'a [Value]),
    Compiled(&'a [CompiledTask]),
}

impl<'a> Tasks<'a> {
    pub(super) fn phase(use_raw: bool, raw: &'a [Value], compiled: &'a [CompiledTask]) -> Self {
        if use_raw && raw.len() >= 2 {
            Self::Raw(raw)
        } else {
            Self::Compiled(compiled)
        }
    }
}

pub(in crate::vm) type RunResult = Result<(), Stop>;

pub(in crate::vm) enum Stop {
    Error(String),
    Paused(AbilityContinuation),
}

impl From<String> for Stop {
    fn from(error: String) -> Self {
        Self::Error(error)
    }
}

impl Stop {
    pub(in crate::vm) fn error(self) -> String {
        match self {
            Self::Error(error) => error,
            Self::Paused(_) => "unexpected pause in non-resumable VM task".into(),
        }
    }

    pub(super) fn pause(task: &Value, ctx: &mut ExecutionContext) -> Self {
        Self::suspend(PendingTask::RandomConfig(Arc::new(task.clone())), ctx)
    }

    pub(super) fn pause_chance(
        success: Option<&Value>,
        failed: Option<&Value>,
        inverse: bool,
        ctx: &mut ExecutionContext,
    ) -> Self {
        let mut branches = [success, failed].map(|branch| {
            branch
                .and_then(Value::as_array)
                .map(|a| Arc::from(a.as_slice()))
        });
        if inverse {
            branches.swap(0, 1);
        }
        Self::suspend(PendingTask::Chance(branches), ctx)
    }

    pub(in crate::vm) fn pause_modifier(
        task: &serde_json::Map<String, Value>,
        prepared: PreparedModifier,
        index: usize,
        ctx: &mut ExecutionContext,
    ) -> Self {
        Self::suspend(
            PendingTask::Modifier {
                task: Arc::new(task.clone()),
                prepared: Box::new(prepared),
                index,
            },
            ctx,
        )
    }

    pub(super) fn pause_retarget(
        task: &Value,
        ctx: &mut ExecutionContext,
        retry: Option<ExecutionContext>,
        draw: RetargetDraw,
    ) -> Self {
        let body = task["TaskList"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        Self::suspend(
            PendingTask::Retarget {
                draw,
                body: Arc::from(body),
                retry: retry.map(Box::new),
            },
            ctx,
        )
    }

    fn suspend(task: PendingTask, ctx: &mut ExecutionContext) -> Self {
        Self::Paused(AbilityContinuation {
            task,
            ctx: Box::new(std::mem::take(ctx)),
            rest: VecDeque::new(),
        })
    }
}

impl AbilityContinuation {
    pub(super) fn push_tasks(&mut self, tasks: Tasks<'_>, offset: usize) {
        self.rest.push_back(match tasks {
            Tasks::Raw(raw) => Frame::Raw(Arc::from(raw), offset),
            Tasks::Compiled(compiled) => Frame::Compiled(Arc::from(compiled), offset),
        });
    }

    pub(super) fn push_ability_end(&mut self) {
        self.rest.push_back(Frame::EndAbility);
    }

    pub(super) fn push_after_attack(&mut self, tail: AfterAttack) {
        self.rest.push_back(Frame::AfterAttack(Box::new(tail)));
    }

    pub(super) fn push_listener(&mut self, tail: ListenerTail) {
        self.rest.push_back(Frame::Listener(Box::new(tail)));
    }

    pub(super) fn push_add_events(&mut self, tail: AddEvents) {
        self.rest.push_back(Frame::AddEvents(Box::new(tail)));
    }

    pub(super) fn push_finish_add(&mut self, tail: FinishAdd) {
        self.rest.push_back(Frame::FinishAdd(Box::new(tail)));
    }

    pub(in crate::vm) fn push_parent(&mut self, ctx: &mut ExecutionContext) {
        self.rest
            .push_back(Frame::Parent(Arc::new(std::mem::take(ctx))));
    }

    fn from_result(result: RunResult) -> Result<Option<Self>, String> {
        match result {
            Ok(()) => Ok(None),
            Err(Stop::Paused(p)) => Ok(Some(p)),
            Err(Stop::Error(e)) => Err(e),
        }
    }
}

impl BattleWorld {
    /// Call only from a driver that can also defer the skill and action tails.
    pub(crate) fn execute_resumable_ability(
        &mut self,
        ability_name: &str,
        ctx: ExecutionContext,
        phase: &str,
    ) -> Result<Option<AbilityContinuation>, String> {
        if self.pending_random().is_some() {
            return Err("cannot start an ability while a random event is pending".into());
        }
        AbilityContinuation::from_result(self.run_ability(ability_name, ctx, phase, true, None))
    }

    /// The wave driver must defer OnEnterBattle and the scheduler until all listeners finish.
    pub(crate) fn dispatch_resumable_wave_monster(
        &mut self,
        ctx: &mut ExecutionContext,
    ) -> Result<Option<AbilityContinuation>, String> {
        if self.pending_random().is_some() {
            return Err("cannot dispatch OnWaveMonster while a random event is pending".into());
        }
        AbilityContinuation::from_result(self.run_event("OnWaveMonster", None, None, ctx, true))
    }

    /// Cost is already applied; callers retain the pending action until every listener finishes.
    pub(crate) fn dispatch_resumable_bp_change(
        &mut self,
        actor_id: &str,
        actual_delta: i32,
        unclamped_delta: i32,
    ) -> Result<Option<AbilityContinuation>, String> {
        if self.pending_random().is_some() {
            return Err("cannot dispatch BP change while a random event is pending".into());
        }
        AbilityContinuation::from_result(self.run_bp_change(
            actor_id,
            actual_delta,
            unclamped_delta,
            true,
        ))
    }

    pub(in crate::vm) fn run_bp_change(
        &mut self,
        actor_id: &str,
        actual_delta: i32,
        unclamped_delta: i32,
        can_suspend: bool,
    ) -> RunResult {
        if actual_delta == 0 && unclamped_delta == 0 {
            return Ok(());
        }
        let mut ctx = ExecutionContext::new(actor_id, "");
        ctx.param_entity_id = Some(actor_id.to_owned());
        ctx.change_value = actual_delta as f64;
        ctx.change_raw_delta = unclamped_delta as f64;
        self.run_event("OnListenBpChange", None, None, &mut ctx, can_suspend)
    }

    pub(super) fn run_damage_task(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
        can_suspend: bool,
    ) -> RunResult {
        if let Some(frame) = self.run_damage(map, ctx, can_suspend)? {
            return Err(Stop::suspend(PendingTask::Crit(frame), ctx));
        }
        Ok(())
    }

    /// A rejected choice leaves both the world and the continuation untouched.
    pub(crate) fn resume_ability(
        &mut self,
        paused: &mut Option<AbilityContinuation>,
        id: &RandomId,
        choice: Option<&str>,
    ) -> Result<(), String> {
        paused.as_ref().ok_or("no suspended ability")?;
        let index = self.resolve_random(id, choice)?;
        let mut current = paused.take().unwrap();
        let mut result = match current.task {
            PendingTask::RandomConfig(task) => {
                self.execute_random_branch(&task, index, &mut current.ctx, true)
            }
            PendingTask::Chance(branches) => match &branches[index] {
                Some(list) => self.run_tasks(Tasks::Raw(list), &mut current.ctx, true, 0),
                None => Ok(()),
            },
            PendingTask::Modifier {
                task,
                prepared,
                index: target,
            } => self.run_modifier_targets(
                &task,
                &mut current.ctx,
                *prepared,
                true,
                Some((target, index == 0)),
            ),
            PendingTask::Crit(frame) => {
                match self.resume_damage(frame, &mut current.ctx, index == 0) {
                    Ok(Some(next)) => Err(Stop::suspend(PendingTask::Crit(next), &mut current.ctx)),
                    Ok(None) => Ok(()),
                    Err(error) => Err(Stop::Error(error)),
                }
            }
            PendingTask::Retarget {
                mut draw,
                body,
                retry,
            } => {
                draw.accept(index);
                let ctx = retry.as_deref().unwrap_or(&current.ctx);
                match self.draw_retarget(ctx, id.kind, draw, true) {
                    Ok(RetargetMatches::Ready(selected)) => self.execute_retarget_tasks(
                        &body,
                        &mut current.ctx,
                        selected,
                        retry.map(|c| *c),
                        true,
                    ),
                    Ok(RetargetMatches::Paused(draw)) => Err(Stop::suspend(
                        PendingTask::Retarget { draw, body, retry },
                        &mut current.ctx,
                    )),
                    Err(error) => Err(Stop::Error(error)),
                }
            }
        };
        while !current.rest.is_empty() {
            self.remember_failure(&current.ctx, &result);
            if let Err(Stop::Paused(next)) = &mut result {
                next.rest.append(&mut current.rest);
                break;
            }
            match current.rest.pop_front().unwrap() {
                Frame::Parent(ctx) => *current.ctx = Arc::unwrap_or_clone(ctx),
                Frame::EndAbility => result = self.finish_ability(result, true),
                Frame::AfterAttack(tail) => {
                    result = self.finish_after_attack(*tail, &mut current.ctx, result)
                }
                Frame::EndTemplate(scope) => scope.restore(self, &mut current.ctx),
                Frame::TargetList(tail) => {
                    result = self.run_target_list(&[], &mut current.ctx, *tail, true, result);
                }
                Frame::Listener(tail) => result = tail.resume(self, &mut current.ctx, result),
                Frame::AddEvents(tail) if result.is_ok() => {
                    result = tail.resume(self, &mut current.ctx)
                }
                Frame::FinishAdd(tail) => result = tail.resume(self, result),
                Frame::Repeat {
                    body,
                    predicate,
                    remaining,
                } if result.is_ok() => {
                    result = self.run_loop(
                        &body,
                        predicate.as_deref(),
                        remaining,
                        &mut current.ctx,
                        true,
                    );
                }
                Frame::Compiled(tasks, offset) if result.is_ok() => {
                    result =
                        self.run_tasks(Tasks::Compiled(&tasks), &mut current.ctx, true, offset);
                }
                Frame::Raw(tasks, offset) if result.is_ok() => {
                    result = self.run_tasks(Tasks::Raw(&tasks), &mut current.ctx, true, offset);
                }
                // A failed child unwinds open scopes, but must not start a deferred OnStart.
                Frame::Raw(_, offset) | Frame::Compiled(_, offset) if offset != 0 => {
                    self.leave_tasks();
                }
                _ => {}
            }
        }
        *paused = AbilityContinuation::from_result(result)?;
        Ok(())
    }

    pub(in crate::vm) fn run_template(
        &mut self,
        raw: &[Value],
        compiled: &[CompiledTask],
        scope: TemplateScope,
        ctx: &mut ExecutionContext,
        can_suspend: bool,
    ) -> RunResult {
        let tasks = Tasks::phase(self.oracle.v2_modifier_oracle_enabled, raw, compiled);
        let mut result = self.run_tasks(tasks, ctx, can_suspend, 0);
        if let Err(Stop::Paused(p)) = &mut result {
            p.rest.push_back(Frame::EndTemplate(Box::new(scope)));
        } else {
            scope.restore(self, ctx);
        }
        result
    }

    pub(super) fn run_loop(
        &mut self,
        body: &[Value],
        predicate: Option<&Value>,
        count: usize,
        ctx: &mut ExecutionContext,
        can_suspend: bool,
    ) -> RunResult {
        for remaining in (0..count).rev() {
            if let Some(predicate) = predicate {
                self.sync_views_fast();
                if !eval_predicate(self, Some(predicate), ctx)? {
                    break;
                }
            }
            let mut result = self.run_tasks(Tasks::Raw(body), ctx, can_suspend, 0);
            if let Err(Stop::Paused(p)) = &mut result {
                if remaining > 0 {
                    p.rest.push_back(Frame::Repeat {
                        body: Arc::from(body),
                        predicate: predicate.cloned().map(Arc::new),
                        remaining,
                    });
                }
            }
            result?;
        }
        Ok(())
    }

    pub(super) fn run_triggered_ability(
        &mut self,
        name: &str,
        child: ExecutionContext,
        parent: &mut ExecutionContext,
        can_suspend: bool,
    ) -> RunResult {
        let mut result = self.run_ability(name, child, "OnStart", can_suspend, Some(parent));
        if let Err(Stop::Paused(p)) = &mut result {
            p.push_parent(parent);
        }
        result
    }

    /// Both natural and resumed draws enter here *after* filtering and sampling.
    pub(super) fn execute_retarget_tasks(
        &mut self,
        tasks: &[Value],
        ctx: &mut ExecutionContext,
        matched: Vec<String>,
        retry: Option<ExecutionContext>,
        can_suspend: bool,
    ) -> RunResult {
        let batch = matched.len() > 1 && !self.in_retarget_ready_batch;
        if batch {
            self.in_retarget_ready_batch = true;
            self.retarget_deferred_ready.clear();
        }
        let retry_parent = retry.map(|mut active| {
            active.set_delay_zero_batch = std::mem::take(&mut ctx.set_delay_zero_batch);
            active.set_delay_zero_prev_av = std::mem::take(&mut ctx.set_delay_zero_prev_av);
            Box::new(std::mem::replace(ctx, active))
        });
        let tail = TargetListTail {
            scope: None,
            remaining: matched.into_iter(),
            body: None,
            retry_parent,
            loop_locals: None,
            batch,
        };
        self.run_target_list(tasks, ctx, tail, can_suspend, Ok(()))
    }

    pub(super) fn execute_loop_target_list(
        &mut self,
        tasks: &[Value],
        ctx: &mut ExecutionContext,
        targets: Vec<String>,
        can_suspend: bool,
    ) -> RunResult {
        // Unlike Retarget, LoopTargetList scopes ability locals and never starts a ready batch.
        let tail = TargetListTail {
            scope: None,
            remaining: targets.into_iter(),
            body: None,
            retry_parent: None,
            loop_locals: Some(ctx.local_dynamics.clone()),
            batch: false,
        };
        self.run_target_list(tasks, ctx, tail, can_suspend, Ok(()))
    }

    fn run_target_list(
        &mut self,
        tasks: &[Value],
        ctx: &mut ExecutionContext,
        mut tail: TargetListTail,
        can_suspend: bool,
        mut result: RunResult,
    ) -> RunResult {
        loop {
            if let Some(scope) = tail.scope.take() {
                ctx.param_entity_id = ctx.param_entity_stack.pop().unwrap();
                if let Some(targets) = scope.targets {
                    ctx.ability_target_ids = targets;
                }
                if let Some(locals) = &tail.loop_locals {
                    ctx.local_dynamics.clone_from(locals);
                }
                ctx.template_dynamics = scope.dynamics;
                ctx.custom_strings = scope.strings;
                if result.is_ok() {
                    if let Some(parent) = &mut tail.retry_parent {
                        if ctx.damage_data.is_some() {
                            parent.damage_data = ctx.damage_data.take();
                        }
                        if ctx.heal_data.is_some() {
                            parent.heal_data = ctx.heal_data.take();
                        }
                    }
                }
            }
            if result.is_err() {
                break;
            }
            let Some(target) = tail.remaining.next() else {
                break;
            };
            ctx.param_entity_stack
                .push(ctx.param_entity_id.replace(target.clone()));
            // Retarget changes ParamEntity, not the parent ability's targets.
            tail.scope = Some(TargetScope {
                targets: tail.loop_locals.as_ref().map(|_| std::mem::replace(&mut ctx.ability_target_ids, vec![target])),
                dynamics: ctx.template_dynamics.clone(),
                strings: ctx.custom_strings.clone(),
            });
            let body = tail.body.as_deref().unwrap_or(tasks);
            result = self.run_tasks(Tasks::Raw(body), ctx, can_suspend, 0);
            if let Err(Stop::Paused(p)) = &mut result {
                // The selected target is already running. A single bounce needs no copy of its body.
                if tail.remaining.len() > 0 && tail.body.is_none() {
                    tail.body = Some(Arc::from(tasks));
                }
                p.rest.push_back(Frame::TargetList(Box::new(tail)));
                return result;
            }
        }
        if let Some(mut parent) = tail.retry_parent {
            parent.set_delay_zero_batch = std::mem::take(&mut ctx.set_delay_zero_batch);
            parent.set_delay_zero_prev_av = std::mem::take(&mut ctx.set_delay_zero_prev_av);
            *ctx = *parent;
        }
        if tail.batch {
            self.in_retarget_ready_batch = false;
            for name in std::mem::take(&mut self.retarget_deferred_ready)
                .into_iter()
                .rev()
            {
                if !self.natural_due_names.contains(&name) {
                    self.ready_queue.retain(|x| x != &name);
                }
                self.notify_entity_ready(&name, false);
            }
        }
        result
    }

    pub(super) fn execute_random_branch(
        &mut self,
        task: &Value,
        index: usize,
        ctx: &mut ExecutionContext,
        can_suspend: bool,
    ) -> RunResult {
        match &task["TaskList"][index] {
            branch @ Value::Object(_) => self.run_task(branch, ctx, can_suspend),
            Value::Array(tasks) => self.run_tasks(Tasks::Raw(tasks), ctx, can_suspend, 0),
            _ => Err(Stop::Error(format!("invalid RandomConfig branch {index}"))),
        }
    }

    pub(super) fn run_tasks(
        &mut self,
        tasks: Tasks<'_>,
        ctx: &mut ExecutionContext,
        can_suspend: bool,
        offset: usize,
    ) -> RunResult {
        if offset == 0 {
            if self.task_depth >= 120 {
                let error = Err(Stop::Error(format!(
                    "max task_depth exceeded (ab={}, muid={:?}): {}",
                    ctx.ability_name,
                    ctx.modifier_uid,
                    self.task_trace.join(" -> ")
                )));
                self.remember_failure(ctx, &error);
                return error;
            }
            self.task_depth += 1;
            self.task_path.push(0);
            if self.task_depth >= 100 {
                let kind = match tasks {
                    Tasks::Compiled(_) => "compiled",
                    Tasks::Raw(raw) => raw.first().and_then(|v| v["$type"].as_str()).unwrap_or("?"),
                };
                let modifier = ctx
                    .modifier_uid
                    .and_then(|u| self.modifier_engine.get_modifier(u))
                    .map_or("", |m| m.name.as_str());
                self.task_trace
                    .push(format!("{kind}[{}|{modifier}]", ctx.ability_name));
            }
        }
        let count = match tasks {
            Tasks::Raw(raw) => raw.len(),
            Tasks::Compiled(compiled) => compiled.len(),
        };
        for i in 0..count {
            *self.task_path.last_mut().unwrap() = offset + i;
            let mut result = match tasks {
                Tasks::Raw(raw) if self.oracle.v2_modifier_oracle_enabled && i + 1 < count => {
                    self.run_hinted_task(&raw[i], &raw[i + 1..], ctx)
                }
                Tasks::Raw(raw) => self.run_task(&raw[i], ctx, can_suspend),
                Tasks::Compiled(compiled) => {
                    self.execute_compiled_task(&compiled[i], ctx, can_suspend)
                }
            };
            if let Err(Stop::Paused(p)) = &mut result {
                let rest = match tasks {
                    Tasks::Raw(raw) => Tasks::Raw(&raw[i + 1..]),
                    Tasks::Compiled(compiled) => Tasks::Compiled(&compiled[i + 1..]),
                };
                p.push_tasks(rest, offset + i + 1);
                return result;
            }
            if result.is_err() {
                self.remember_failure(ctx, &result);
                self.leave_tasks();
                return result;
            }
        }
        self.leave_tasks();
        Ok(())
    }

    fn leave_tasks(&mut self) {
        if self.task_depth >= 100 {
            self.task_trace.pop();
        }
        self.task_depth -= 1;
        self.task_path.pop();
    }
}
