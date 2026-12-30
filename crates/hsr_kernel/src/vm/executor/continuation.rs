//! Saved Rust call tails, innermost first. A paused list keeps its live path and
//! depth in the world; only a new list (offset zero) enters another task scope.
use super::condition::{Condition, ConditionConsumer};
use super::listeners::{AddEvents, EventTail, FinishAdd, ListenerTail};
use super::trigger::{Timeline, TriggerCall};
use super::{AfterAttack, BattleWorld, ExecutionContext, FxHashMap, InitStep, Value};
use crate::vm::{
    ir::CompiledTask,
    ops::{
        combat::DamageFrame,
        dynamic::DynamicTargets,
        modifier::{
            AddBody, DestroyModifier, DynamicTail, ModifierStep, PreparedModifier,
            SingleCallbacks, WatchTail,
        },
    },
    random::{RandomId, RetargetDraw, RetargetMatches},
};
use std::{collections::VecDeque, sync::Arc};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct AbilityContinuation {
    task: PendingTask,
    ctx: Box<ExecutionContext>,
    rest: VecDeque<Frame>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
enum PendingTask {
    RandomConfig(Arc<Value>),
    SequenceTargets { slots: Arc<[Value]>, pool: Vec<String>, selected: Vec<String> },
    Targets(Box<super::targets::PendingTargets>),
    RandomRange {
        task: Arc<serde_json::Map<String, Value>>,
        key: i32,
        min: i32,
    },
    MonsterPool {
        task: Arc<serde_json::Map<String, Value>>,
        key: i32,
        ids: Vec<u64>,
    },
    RandomTargetIndex,
    Crit(Box<DamageFrame>),
    Modifier {
        task: Arc<serde_json::Map<String, Value>>,
        prepared: Box<PreparedModifier>,
        index: usize,
    },
    Chance(Box<Condition>),
    Retarget {
        draw: RetargetDraw,
        body: Arc<[Value]>,
        retry: Option<Box<ExecutionContext>>,
    },
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
enum Frame {
    Raw(Arc<[Value]>, usize),
    Compiled(Arc<[CompiledTask]>, usize),
    EndAbility,
    Initialize(VecDeque<InitStep>),
    AfterAttack(Box<AfterAttack>),
    DyingBoundary(Box<crate::vm::death::DyingBatch>),
    Damage(Box<DamageFrame>),
    Parent(Arc<ExecutionContext>),
    TriggerCalls(Vec<TriggerCall>, bool),
    TriggerEntries(Arc<[Value]>),
    Timeline(Box<Timeline>),
    EndTemplate(Box<TemplateScope>),
    TargetList(Box<TargetListTail>),
    Visit(Box<super::targets::VisitScope>),
    Listener(Box<ListenerTail>),
    Event(Box<EventTail>),
    EventParams(
        Option<String>,
        #[serde(with = "crate::vm::checkpoint_option")] Option<Option<String>>,
    ),
    PeakTurnEnd(u32, i64),
    LimboCleanup(String, bool, Option<String>),
    DeathModifiers(Box<crate::vm::death::DeathModifiers>),
    AttackDeaths(Option<String>, Vec<String>, bool),
    BpChange(String, i32, i32),
    LayerHint(Option<(Vec<String>, i32)>),
    AddEvents(Box<AddEvents>),
    FinishAdd(Box<FinishAdd>),
    SubLink(u64, u64, String, String),
    Watches(Box<WatchTail>),
    DynamicWatches(Box<DynamicTail>),
    DynamicChange((crate::scheduler::InsertListener, usize), Arc<[CompiledTask]>),
    DynamicTargets(Box<DynamicTargets>),
    Derived(String, i32, f64, usize),
    DirtyApc(Vec<String>),
    AddBody(Box<AddBody>),
    DestroyModifier(Box<DestroyModifier>),
    Callbacks(Box<SingleCallbacks>),
    ModifierEvents(Arc<[u64]>, String),
    ModifierTargets(
        Arc<serde_json::Map<String, Value>>,
        Box<PreparedModifier>,
        Box<ModifierStep>,
    ),
    ModifierScope(Box<ModifierScope>),
    Repeat {
        body: Arc<[Value]>,
        #[serde(with = "crate::vm::checkpoint_option")]
        predicate: Option<Arc<Value>>,
        remaining: usize,
    },
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct ModifierScope {
    param: Option<String>,
    locals: FxHashMap<i32, f64>,
    dynamics: Option<Arc<FxHashMap<i32, f64>>>,
    strings: FxHashMap<String, String>,
}

impl ModifierScope {
    fn restore(self, ctx: &mut ExecutionContext) {
        ctx.param_entity_id = self.param;
        ctx.local_dynamics = self.locals;
        ctx.template_dynamics = self.dynamics;
        ctx.custom_strings = self.strings;
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
enum TargetOverride {
    Inherent,
    Owner,
    Nested(Vec<String>),
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct TargetScope {
    selection: Option<usize>,
    targets: TargetOverride,
    dynamics: Option<Arc<FxHashMap<i32, f64>>>,
    strings: FxHashMap<String, String>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct TargetListTail {
    scope: Option<TargetScope>,
    remaining: VecDeque<String>,
    body: Option<Arc<[Value]>>,
    retry_parent: Option<Box<ExecutionContext>>,
    loop_locals: Option<FxHashMap<i32, f64>>,
    batch: bool,
    sequence: Option<bool>,
}

/// Template locals are scoped; damage, healing and unrelated context writes pass through.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(in crate::vm) struct TemplateScope {
    compiled: bool,
    dynamics: Option<Arc<FxHashMap<i32, f64>>>,
    shadowed: Vec<(i32, Option<f64>)>,
    strings: FxHashMap<String, String>,
    sequences: Option<Arc<FxHashMap<String, Arc<[Value]>>>>,
    param: Option<String>,
    targets: Vec<String>,
    #[serde(with = "crate::vm::checkpoint_option")]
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
pub(in crate::vm) enum Tasks<'a> {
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

    pub(in crate::vm) fn pause_random_range(
        task: &serde_json::Map<String, Value>,
        key: i32,
        min: i32,
        ctx: &mut ExecutionContext,
    ) -> Self {
        Self::suspend(
            PendingTask::RandomRange {
                task: Arc::new(task.clone()),
                key,
                min,
            },
            ctx,
        )
    }

    pub(in crate::vm) fn pause_monster_pool(
        task: &serde_json::Map<String, Value>, key: i32, ids: Vec<u64>, ctx: &mut ExecutionContext,
    ) -> Self {
        Self::suspend(PendingTask::MonsterPool { task: Arc::new(task.clone()), key, ids }, ctx)
    }

    pub(in crate::vm) fn pause_random_target_index(ctx: &mut ExecutionContext) -> Self {
        Self::suspend(PendingTask::RandomTargetIndex, ctx)
    }

    pub(super) fn pause_condition(condition: Condition, ctx: &mut ExecutionContext) -> Self {
        Self::suspend(PendingTask::Chance(Box::new(condition)), ctx)
    }

    #[cfg(test)]
    pub(in crate::vm) fn into_crit_for_test(
        self,
        ctx: &mut ExecutionContext,
    ) -> Result<Box<DamageFrame>, String> {
        match self {
            Self::Paused(AbilityContinuation {
                task: PendingTask::Crit(frame),
                ctx: hit,
                rest,
            }) if rest.is_empty() => {
                *ctx = *hit;
                Ok(frame)
            }
            other => Err(other.error()),
        }
    }

    pub(in crate::vm) fn pause_damage(frame: Box<DamageFrame>, ctx: &mut ExecutionContext) -> Self {
        Self::suspend(PendingTask::Crit(frame), ctx)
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

    pub(super) fn pause_targets(pending: super::targets::PendingTargets, ctx: &mut ExecutionContext) -> Self {
        Self::suspend(PendingTask::Targets(Box::new(pending)), ctx)
    }

    pub(super) fn pause_retarget(
        task: &Value,
        ctx: &mut ExecutionContext,
        retry: Option<ExecutionContext>,
        draw: RetargetDraw,
    ) -> Self {
        let body = task["TaskList"].as_array().map(Vec::as_slice).unwrap_or_default();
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
    pub(crate) fn valid_checkpoint(&self, point: &crate::vm::random::RandomPoint, path: &[usize]) -> bool {
        use crate::vm::random::{target_slot_values, RandomKind};
        let valid_ctx = |ctx: &ExecutionContext| ctx.ability_target_selection
            .is_none_or(|i| i < ctx.owner_ability_targets().len());
        let mut parents = path.iter().rev();
        if !valid_ctx(&self.ctx) || !self.rest.iter().all(|frame| match frame {
            // A nonzero offset resumes the suffix of one already-entered task list.
            Frame::Raw(_, offset) | Frame::Compiled(_, offset) if *offset != 0 => {
                parents.next() == Some(&(offset - 1))
            }
            Frame::Parent(ctx) => valid_ctx(ctx),
            Frame::Damage(frame) => frame.valid(false),
            Frame::Repeat { remaining, .. } => *remaining <= 256,
            Frame::ModifierTargets(_, prepared, step) => prepared.valid_checkpoint(step),
            _ => true,
        }) || parents.next().is_some() {
            return false;
        }
        let kind = point.id.kind;
        let n = point.candidates.len();
        match &self.task {
            PendingTask::SequenceTargets { slots, pool, selected } => kind == RandomKind::Retarget
                && selected.len() < slots.len() && n > 0 && pool.len() == n
                && pool.iter().zip(&point.candidates).all(|(id, c)| id == &c.value && c.probability == 1. / n as f64),
            PendingTask::Targets(frame) => frame.valid_checkpoint(point),
            PendingTask::Retarget { draw, .. } => matches!(kind, RandomKind::Retarget | RandomKind::Bounce)
                && draw.valid_checkpoint(point),
            PendingTask::Modifier { prepared, index, .. } => kind == RandomKind::ModifierChance
                && prepared.valid_checkpoint(&ModifierStep::Chance(*index, false)),
            PendingTask::Chance(_) => kind == RandomKind::ByRandomChance,
            PendingTask::Crit(frame) => kind == RandomKind::Crit && frame.valid(true),
            PendingTask::RandomConfig(task) => kind == RandomKind::RandomConfig
                && task["TaskList"].as_array().is_some_and(|v| v.len() == n)
                && point.candidates.iter().enumerate().all(|(i, c)| c.value == i.to_string()),
            PendingTask::RandomRange { min, .. } => kind == RandomKind::SetDynamicValueByRandom
                && n <= 65_536 && point.candidates.iter().enumerate().all(|(i, c)| {
                    min.checked_add(i as i32).is_some_and(|v| c.value == v.to_string())
                        && c.probability == 1.0 / n as f64
                }),
            PendingTask::MonsterPool { ids, .. } => kind == RandomKind::SetDynamicValueByRandom
                && ids.len() == n && point.candidates.iter().enumerate().all(|(i, c)| {
                    c.value == format!("{i}:{}", ids[i]) && c.probability == 1.0 / n as f64
                }),
            PendingTask::RandomTargetIndex => {
                let pool = self.ctx.owner_ability_targets();
                kind == RandomKind::RandomSelectInTargetList && pool.len() == n
                    && target_slot_values(pool).zip(&point.candidates).all(|(v, c)| {
                        c.value == v && c.probability == 1.0 / n as f64
                    })
            }
        }
    }

    pub(in crate::vm) fn push_dynamic_watches(&mut self, tail: DynamicTail) {
        self.rest.push_back(Frame::DynamicWatches(Box::new(tail)));
    }

    pub(in crate::vm) fn push_dynamic_change(
        &mut self, site: (crate::scheduler::InsertListener, usize), tasks: Arc<[CompiledTask]>,
    ) {
        self.rest.push_back(Frame::DynamicChange(site, tasks));
    }

    pub(in crate::vm) fn push_dynamic_targets(&mut self, tail: DynamicTargets) {
        self.rest.push_back(Frame::DynamicTargets(Box::new(tail)));
    }

    pub(in crate::vm) fn push_derived(&mut self, entity: &str, key: i32, value: f64, start: usize) {
        self.rest.push_back(Frame::Derived(entity.to_owned(), key, value, start));
    }

    pub(in crate::vm) fn push_watches(&mut self, tail: WatchTail) {
        self.rest.push_back(Frame::Watches(Box::new(tail)));
    }

    pub(in crate::vm) fn push_dirty_apc(&mut self, rest: Vec<String>) {
        self.rest.push_back(Frame::DirtyApc(rest));
    }

    pub(in crate::vm) fn push_tasks(&mut self, tasks: Tasks<'_>, offset: usize) {
        self.rest.push_back(match tasks {
            Tasks::Raw(raw) => Frame::Raw(Arc::from(raw), offset),
            Tasks::Compiled(compiled) => Frame::Compiled(Arc::from(compiled), offset),
        });
    }

    pub(super) fn push_init(&mut self, rest: VecDeque<InitStep>) {
        self.rest.push_back(Frame::Initialize(rest));
    }

    pub(super) fn push_visit(&mut self, scope: super::targets::VisitScope) {
        self.rest.push_back(Frame::Visit(Box::new(scope)));
    }

    pub(super) fn push_ability_end(&mut self) {
        self.rest.push_back(Frame::EndAbility);
    }

    pub(in crate::vm) fn push_damage(&mut self, frame: Box<DamageFrame>) {
        self.rest.push_back(Frame::Damage(frame));
    }

    pub(super) fn push_dying_boundary(&mut self, batch: crate::vm::death::DyingBatch) {
        self.rest.push_back(Frame::DyingBoundary(Box::new(batch)));
    }

    pub(super) fn push_after_attack(&mut self, tail: AfterAttack) {
        self.rest.push_back(Frame::AfterAttack(Box::new(tail)));
    }

    pub(super) fn push_trigger_entries(&mut self, rest: &[Value]) {
        self.rest.push_back(Frame::TriggerEntries(Arc::from(rest)));
    }

    pub(super) fn push_trigger_calls(&mut self, calls: Vec<TriggerCall>, parallel: bool) {
        self.rest.push_back(Frame::TriggerCalls(calls, parallel));
    }

    pub(super) fn push_timeline(&mut self, tail: Timeline) {
        self.rest.push_back(Frame::Timeline(Box::new(tail)));
    }

    pub(super) fn push_listener(&mut self, tail: ListenerTail) {
        self.rest.push_back(Frame::Listener(Box::new(tail)));
    }

    pub(super) fn push_event(&mut self, tail: EventTail) {
        self.rest.push_back(Frame::Event(Box::new(tail)));
    }

    pub(super) fn push_event_params(&mut self, p1: Option<String>, p2: Option<Option<String>>) {
        self.rest.push_back(Frame::EventParams(p1, p2));
    }

    pub(in crate::vm) fn push_death_modifiers(&mut self, tail: crate::vm::death::DeathModifiers) {
        self.rest.push_back(Frame::DeathModifiers(Box::new(tail)));
    }

    pub(in crate::vm) fn push_attack_deaths(&mut self, sprite: Option<String>, rest: Vec<String>, flush: bool) {
        self.rest.push_back(Frame::AttackDeaths(sprite, rest, flush));
    }

    pub(in crate::vm) fn push_limbo_cleanup(&mut self, tid: &str, is_memosprite: bool, killer: Option<String>) {
        self.rest.push_back(Frame::LimboCleanup(tid.to_owned(), is_memosprite, killer));
    }

    pub(super) fn push_peak_turn_end(&mut self, (avatar, turn): (u32, i64)) {
        self.rest.push_back(Frame::PeakTurnEnd(avatar, turn));
    }

    pub(super) fn push_bp_change(&mut self, actor: String, delta: i32, raw: i32) {
        self.rest.push_back(Frame::BpChange(actor, delta, raw));
    }

    pub(super) fn push_layer_hint(&mut self, previous: Option<(Vec<String>, i32)>) {
        self.rest.push_back(Frame::LayerHint(previous));
    }

    pub(super) fn push_add_events(&mut self, tail: AddEvents) {
        self.rest.push_back(Frame::AddEvents(Box::new(tail)));
    }

    pub(in crate::vm) fn push_add_body(&mut self, tail: AddBody) {
        self.rest.push_back(Frame::AddBody(Box::new(tail)));
    }

    pub(in crate::vm) fn push_destroy_modifier(&mut self, tail: DestroyModifier) {
        self.rest.push_back(Frame::DestroyModifier(Box::new(tail)));
    }

    pub(in crate::vm) fn push_callbacks(&mut self, tail: SingleCallbacks) {
        self.rest.push_back(Frame::Callbacks(Box::new(tail)));
    }

    pub(in crate::vm) fn push_modifier_events(&mut self, uids: &[u64], event: &str) {
        self.rest
            .push_back(Frame::ModifierEvents(Arc::from(uids), event.into()));
    }

    pub(in crate::vm) fn push_modifier_targets(
        &mut self,
        task: &serde_json::Map<String, Value>,
        prepared: PreparedModifier,
        step: ModifierStep,
    ) {
        self.rest.push_back(Frame::ModifierTargets(
            Arc::new(task.clone()),
            Box::new(prepared),
            Box::new(step),
        ));
    }

    pub(in crate::vm) fn push_sub_link(&mut self, parent: u64, child: u64, target: &str, name: &str) {
        self.rest.push_back(Frame::SubLink(parent, child, target.into(), name.into()));
    }

    pub(super) fn push_finish_add(&mut self, tail: FinishAdd) {
        self.rest.push_back(Frame::FinishAdd(Box::new(tail)));
    }

    pub(in crate::vm) fn push_parent(&mut self, ctx: &mut ExecutionContext) {
        self.rest.push_back(Frame::Parent(Arc::new(std::mem::take(ctx))));
    }

    pub(in crate::vm) fn from_result(result: RunResult) -> Result<Option<Self>, String> {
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

    pub(crate) fn dispatch_resumable_event(
        &mut self,
        event: &str,
        owner: Option<&str>,
        ctx: &mut ExecutionContext,
    ) -> Result<Option<AbilityContinuation>, String> {
        if self.pending_random().is_some() {
            return Err(format!("cannot dispatch {event} while a random event is pending"));
        }
        AbilityContinuation::from_result(self.run_event(event, owner, None, ctx, true))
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
        AbilityContinuation::from_result(self.run_bp_change(actor_id, actual_delta, unclamped_delta, true))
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

    pub(in crate::vm) fn run_damage_task(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
        can_suspend: bool,
    ) -> RunResult {
        self.sync_views_fast();
        let atk_prop = map.get("AttackProperty").and_then(Value::as_object);
        let formula_type = atk_prop
            .and_then(|p| p.get("FormulaType"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let prev_include_pending_dead = self.include_pending_dead_enemies;
        if formula_type != "ByBreakDamage"
            && (!self.pending_dying_entities.is_empty()
                || !self.pending_skip_dead_enemies.is_empty()
                || self.entities.iter().any(|e| {
                    e.is_enemy
                        && (e.vm_limbo_pending || (e.in_deathrattle_limbo && e.pending_deathrattle_actions > 0))
                }))
        {
            self.include_pending_dead_enemies = true;
        }
        let targets = self.task_targets(map.get("TargetType"), ctx, can_suspend, || {
            super::TargetConsumer::Damage(Arc::new(map.clone()))
        });
        self.include_pending_dead_enemies = prev_include_pending_dead;
        self.run_damage_targets(map, ctx, targets?, can_suspend)
    }

    /// A rejected choice leaves both the world and the continuation untouched.
    pub(crate) fn resume_ability(
        &mut self,
        paused: &mut Option<AbilityContinuation>,
        id: &RandomId,
        choice: Option<&str>,
    ) -> Result<(), String> {
        self.resume_with_context(paused, id, choice).map(|_| ())
    }

    /// The stage driver needs the listener's restored caller context for the next event.
    pub(crate) fn resume_with_context(
        &mut self,
        paused: &mut Option<AbilityContinuation>,
        id: &RandomId,
        choice: Option<&str>,
    ) -> Result<Box<ExecutionContext>, String> {
        paused.as_ref().ok_or("no suspended ability")?;
        let index = self.resolve_random(id, choice)?;
        let mut current = paused.take().unwrap();
        let mut result = match current.task {
            PendingTask::SequenceTargets { slots, pool, mut selected } => {
                selected.push(pool[index].clone());
                self.run_sequence_targets(&mut current.ctx, &slots, pool, selected, true)
            }
            PendingTask::Targets(pending) => pending.resume(self, &mut current.ctx, index),
            PendingTask::RandomConfig(task) => self.execute_random_branch(&task, index, &mut current.ctx, true),
            PendingTask::RandomRange { task, key, min } => self
                .run_dynamic_scoped(&task, &mut current.ctx, key, min as f64 + index as f64, true),
            PendingTask::MonsterPool { task, key, ids } => {
                self.run_dynamic_scoped(&task, &mut current.ctx, key, ids[index] as f64, true)
            }
            PendingTask::RandomTargetIndex => {
                current.ctx.ability_target_selection = Some(index);
                Ok(())
            }
            PendingTask::Chance(condition) => condition.resume(self, &mut current.ctx, index == 0),
            PendingTask::Modifier {
                task,
                prepared,
                index: target,
            } => self.run_modifier_targets(
                &task,
                &mut current.ctx,
                *prepared,
                true,
                Some(ModifierStep::Chance(target, index == 0)),
            ),
            PendingTask::Crit(frame) => self.resume_damage(frame, &mut current.ctx, index == 0),
            PendingTask::Retarget {
                mut draw,
                body,
                retry,
            } => {
                draw.accept(index)?;
                let ctx = retry.as_deref().unwrap_or(&current.ctx);
                match self.draw_retarget(ctx, id.kind, draw, true) {
                    Ok(RetargetMatches::Ready(selected)) => {
                        self.execute_retarget_tasks(&body, &mut current.ctx, selected, retry.map(|c| *c), true)
                    }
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
                Frame::Initialize(steps) if result.is_ok() => result = self.run_initialization(steps, true),
                Frame::Parent(ctx) => *current.ctx = Arc::unwrap_or_clone(ctx),
                Frame::TriggerCalls(calls, parallel) if result.is_ok() => {
                    result = self.run_trigger_calls(calls, &mut current.ctx, parallel, true);
                }
                Frame::TriggerEntries(entries) if result.is_ok() => {
                    result = self.run_trigger_entries(&entries, &mut current.ctx, None, None, true);
                }
                Frame::Timeline(tail) if result.is_ok() => result = tail.resume(self, &mut current.ctx, None),
                Frame::EndAbility => result = self.finish_ability(result, true),
                Frame::DyingBoundary(batch) if result.is_ok() => {
                    result = self.run_dying_boundary(*batch, true);
                }
                Frame::AfterAttack(tail) => {
                    result = self.finish_after_attack(*tail, &mut current.ctx, result, true)
                }
                Frame::Damage(frame) => {
                    result = self.resume_damage_listener(frame, &mut current.ctx, result);
                }
                Frame::EndTemplate(scope) => scope.restore(self, &mut current.ctx),
                Frame::Visit(scope) => result = scope.finish(&mut current.ctx, result),
                Frame::TargetList(tail) => {
                    result = self.run_target_list(&[], &mut current.ctx, *tail, true, result);
                }
                Frame::Listener(tail) => result = tail.resume(self, &mut current.ctx, result),
                Frame::Event(tail) if result.is_ok() => result = tail.resume(self, &mut current.ctx),
                Frame::EventParams(p1, p2) => {
                    current.ctx.param_entity_id = p1;
                    if let Some(value) = p2 {
                        current.ctx.param_entity2_id = value;
                    }
                }
                Frame::DeathModifiers(tail) if result.is_ok() => {
                    result = self.resume_death_modifiers(*tail, true);
                }
                Frame::AttackDeaths(sprite, rest, flush) if result.is_ok() => {
                    if sprite.is_some() && self.current_turn_entity == sprite {
                        self.current_turn_entity = None;
                    }
                    result = self.finalize_attack_deaths(rest, flush, true);
                }
                Frame::LimboCleanup(tid, is_memosprite, killer) if result.is_ok() => {
                    result = self.finish_limbo_cleanup(&tid, is_memosprite, killer, true);
                }
                Frame::PeakTurnEnd(avatar, turn) if result.is_ok() => {
                    if !self.peak_turn_ends.contains(&(avatar, turn)) {
                        self.peak_turn_ends.push((avatar, turn));
                    }
                }
                Frame::BpChange(actor, delta, raw) if result.is_ok() => {
                    result = self.run_bp_change(&actor, delta, raw, true);
                }
                Frame::LayerHint(prev) => self.pending_layer_bonus_hint = prev,
                Frame::AddEvents(tail) if result.is_ok() => result = tail.resume(self, &mut current.ctx),
                Frame::Watches(tail) => result = tail.resume(self, result),
                Frame::DynamicWatches(tail) => result = tail.resume(self, result),
                Frame::DynamicChange(site, tasks) if result.is_ok() => {
                    current.ctx.listener_site = Some(site);
                    result = self.run_tasks(Tasks::Compiled(&tasks), &mut current.ctx, true, 0);
                }
                Frame::DynamicTargets(tail) if result.is_ok() => result = tail.resume(self, &mut current.ctx),
                Frame::Derived(entity, key, value, start) if result.is_ok() => {
                    result = self.run_derived(&entity, key, value, start, true);
                }
                Frame::DirtyApc(rest) if result.is_ok() => result = self.run_dirty_apc(rest, true),
                Frame::FinishAdd(tail) => result = tail.resume(self, result),
                Frame::SubLink(parent, child, target, name) if result.is_ok() => {
                    self.modifier_engine.record_sub_modifier_link(parent, target, name, child);
                }
                Frame::AddBody(tail) => result = tail.resume(self, &mut current.ctx, result),
                Frame::DestroyModifier(tail) => result = tail.resume(self, &mut current.ctx, result),
                Frame::Callbacks(tail) => result = tail.resume(self, &mut current.ctx, result),
                Frame::ModifierEvents(uids, event) if result.is_ok() => {
                    result = self.run_event_to_modifiers(&uids, &event, &mut current.ctx, true);
                }
                Frame::ModifierTargets(map, prepared, step) if result.is_ok() => {
                    result = self.run_modifier_targets(&map, &mut current.ctx, *prepared, true, Some(*step));
                }
                Frame::ModifierScope(scope) => scope.restore(&mut current.ctx),
                Frame::Repeat {
                    body,
                    predicate,
                    remaining,
                } if result.is_ok() => {
                    result = self.run_loop(&body, predicate.as_deref(), remaining, &mut current.ctx, true);
                }
                Frame::Compiled(tasks, offset) if result.is_ok() => {
                    result = self.run_tasks(Tasks::Compiled(&tasks), &mut current.ctx, true, offset);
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
        Ok(current.ctx)
    }

    pub(in crate::vm) fn run_modifier_branch(
        &mut self,
        tasks: &[Value],
        resisted: Option<&[Value]>,
        target: &str,
        ctx: &mut ExecutionContext,
        can_suspend: bool,
    ) -> RunResult {
        let scope = ModifierScope {
            param: ctx.param_entity_id.replace(target.into()),
            locals: ctx.local_dynamics.clone(),
            dynamics: ctx.template_dynamics.clone(),
            strings: ctx.custom_strings.clone(),
        };
        let mut result = resisted.map_or(Ok(()), |list| {
            self.run_tasks(Tasks::Raw(list), ctx, can_suspend, 0)
        });
        if let Err(Stop::Paused(p)) = &mut result {
            p.push_tasks(Tasks::Raw(tasks), 0);
        } else if result.is_ok() {
            result = self.run_tasks(Tasks::Raw(tasks), ctx, can_suspend, 0);
        }
        if let Err(Stop::Paused(p)) = &mut result {
            p.rest.push_back(Frame::ModifierScope(Box::new(scope)));
        } else {
            scope.restore(ctx);
        }
        result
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
                if !self.check_condition(Some(predicate), ctx, can_suspend, || ConditionConsumer::Repeat {
                    body: Arc::from(body),
                    predicate: Arc::new(predicate.clone()),
                    remaining,
                })? {
                    break;
                }
            }
            self.run_loop_body(body, predicate, remaining, ctx, can_suspend)?;
        }
        Ok(())
    }

    pub(super) fn run_loop_body(
        &mut self,
        body: &[Value],
        predicate: Option<&Value>,
        remaining: usize,
        ctx: &mut ExecutionContext,
        can_suspend: bool,
    ) -> RunResult {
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
        result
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
            remaining: matched.into(),
            body: None,
            sequence: None,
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
            remaining: targets.into(),
            body: None,
            sequence: None,
            retry_parent: None,
            loop_locals: Some(ctx.local_dynamics.clone()),
            batch: false,
        };
        self.run_target_list(tasks, ctx, tail, can_suspend, Ok(()))
    }

    // RetargetByCount 0x18f9844d8: draw all slots with replacement before starting any projectile.
    pub(super) fn run_sequence_targets(
        &mut self, ctx: &mut ExecutionContext, slots: &[Value], pool: Vec<String>,
        mut selected: Vec<String>, can_suspend: bool,
    ) -> RunResult {
        while selected.len() < slots.len() {
            let index = if self.free_run_rng_seed.is_some() {
                let Some(i) = self.pick_uniform_index(ctx, crate::vm::random::RandomKind::Retarget,
                    pool.iter().cloned(), can_suspend)? else {
                    return Err(Stop::suspend(PendingTask::SequenceTargets {
                        slots: Arc::from(slots), pool, selected,
                    }, ctx));
                };
                i
            } else {
                return Err("RetargetPerSequence requires battle RNG".to_owned().into());
            };
            selected.push(pool[index].clone());
        }
        let tail = TargetListTail {
            scope: None, remaining: selected.into(), body: None, retry_parent: None,
            loop_locals: None, batch: false,
            sequence: Some(std::mem::replace(&mut ctx.in_target_sequence, true)),
        };
        self.run_target_list(slots, ctx, tail, can_suspend, Ok(()))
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
                ctx.param_entity_id = ctx
                    .param_entity_stack
                    .pop()
                    .ok_or_else(|| "missing target parameter scope".to_owned())?;
                ctx.ability_target_selection = scope.selection;
                match scope.targets {
                    TargetOverride::Inherent => (),
                    TargetOverride::Owner => {
                        ctx.ability_target_ids = ctx
                            .ability_owner_targets
                            .take()
                            .ok_or_else(|| "missing owner ability target list".to_owned())?
                    }
                    TargetOverride::Nested(targets) => ctx.ability_target_ids = targets,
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
            let Some(target) = tail.remaining.pop_front() else {
                break;
            };
            ctx.param_entity_stack
                .push(ctx.param_entity_id.replace(target.clone()));
            // Retarget changes ParamEntity, not the parent ability's targets.
            let selection = ctx.ability_target_selection;
            let targets = if tail.loop_locals.is_none() {
                TargetOverride::Inherent
            } else {
                ctx.ability_target_selection = None;
                let original = std::mem::replace(&mut ctx.ability_target_ids, vec![target]);
                if ctx.ability_owner_targets.is_some() {
                    TargetOverride::Nested(original)
                } else {
                    ctx.ability_owner_targets = Some(original);
                    TargetOverride::Owner
                }
            };
            tail.scope = Some(TargetScope {
                selection,
                targets,
                dynamics: ctx.template_dynamics.clone(),
                strings: ctx.custom_strings.clone(),
            });
            let body = tail.body.as_deref().unwrap_or(tasks);
            let body = if tail.sequence.is_some() {
                let index = body.len() - tail.remaining.len() - 1;
                body[index]["TaskList"].as_array().ok_or_else(|| "missing sequence slot TaskList".to_owned())?.as_slice()
            } else {
                body
            };
            result = self.run_tasks(Tasks::Raw(body), ctx, can_suspend, 0);
            if let Err(Stop::Paused(p)) = &mut result {
                // The selected target is already running. A single bounce needs no copy of its body.
                if !tail.remaining.is_empty() && tail.body.is_none() {
                    tail.body = Some(Arc::from(tasks));
                }
                p.rest.push_back(Frame::TargetList(Box::new(tail)));
                return result;
            }
        }
        if let Some(previous) = tail.sequence {
            ctx.in_target_sequence = previous;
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

    pub(in crate::vm) fn run_tasks(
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
                    self.run_hinted_task(&raw[i], &raw[i + 1..], ctx, can_suspend)
                }
                Tasks::Raw(raw) => self.run_task(&raw[i], ctx, can_suspend),
                Tasks::Compiled(compiled) => self.execute_compiled_task(&compiled[i], ctx, can_suspend),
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
