//! Capture this pass before running it. Only hit propagation can discover more listeners.
use super::{BattleWorld, ExecutionContext, FxHashMap, RunResult, Stop, Tasks};
use crate::scheduler::InsertListener;
use crate::vm::modifier_engine::{AddModifierOutcome, CompactCallbackRef, VmModifierInstance};
use std::sync::Arc;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct ListenerScope {
    caster: String,
    owner: Option<String>,
    uid: Option<u64>,
    site: Option<(InsertListener, usize)>,
    ability: String,
    locals: FxHashMap<i32, f64>,
    template: Option<Arc<FxHashMap<i32, f64>>>,
    strings: FxHashMap<String, String>,
    delay_batch: Vec<String>,
    delay_av: FxHashMap<String, f64>,
}

impl ListenerScope {
    fn save(ctx: &mut ExecutionContext) -> Self {
        Self {
            caster: std::mem::take(&mut ctx.caster_id),
            owner: ctx.modifier_owner_id.take(),
            uid: ctx.modifier_uid,
            site: ctx.listener_site,
            ability: std::mem::take(&mut ctx.ability_name),
            locals: std::mem::take(&mut ctx.local_dynamics),
            template: ctx.template_dynamics.take(),
            strings: std::mem::take(&mut ctx.custom_strings),
            delay_batch: std::mem::take(&mut ctx.set_delay_zero_batch),
            delay_av: std::mem::take(&mut ctx.set_delay_zero_prev_av),
        }
    }

    fn enter(&self, ctx: &mut ExecutionContext, listener: &VmModifierInstance, site: (InsertListener, usize)) {
        // Siblings start from the same parent locals, but can reuse the previous buffers.
        ctx.caster_id.clone_from(&listener.caster_id);
        ctx.modifier_owner_id
            .get_or_insert_default()
            .clone_from(&listener.owner_id);
        ctx.modifier_uid = Some(listener.uid);
        ctx.listener_site = Some(site);
        ctx.ability_name.clone_from(&listener.ability_name);
        ctx.local_dynamics.clone_from(&self.locals);
        ctx.template_dynamics.clone_from(&self.template);
        ctx.custom_strings.clone_from(&self.strings);
        ctx.set_delay_zero_batch.clone_from(&self.delay_batch);
        ctx.set_delay_zero_prev_av.clone_from(&self.delay_av);
    }

    fn restore(self, ctx: &mut ExecutionContext) {
        // Damage and heal data intentionally pass through the listener.
        ctx.caster_id = self.caster;
        ctx.modifier_owner_id = self.owner;
        ctx.modifier_uid = self.uid;
        ctx.listener_site = self.site;
        ctx.ability_name = self.ability;
        ctx.local_dynamics = self.locals;
        ctx.template_dynamics = self.template;
        ctx.custom_strings = self.strings;
        ctx.set_delay_zero_batch = self.delay_batch;
        ctx.set_delay_zero_prev_av = self.delay_av;
    }
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
enum PhaseOne {
    Normal,
    Callback { top: bool },
    Settling,
}

impl PhaseOne {
    fn finish(
        &mut self,
        world: &mut BattleWorld,
        ctx: &mut ExecutionContext,
        mut result: RunResult,
        can_suspend: bool,
    ) -> RunResult {
        if matches!(result, Err(Stop::Paused(_))) || matches!(self, Self::Normal) {
            return result;
        }
        if let Self::Callback { top } = *self {
            world.attack_scope_depth = world.attack_scope_depth.saturating_sub(1);
            if top && result.is_ok() && !world.merged_attack_scope_active {
                result = world.run_attack_boundary(can_suspend);
                if let Err(Stop::Paused(p)) = &mut result {
                    *self = Self::Settling;
                    p.push_parent(ctx);
                    return result;
                }
            }
        }
        world.in_modifier_phase1_depth = world.in_modifier_phase1_depth.saturating_sub(1);
        result
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct ListenerTail {
    scope: ListenerScope,
    guard: Option<(u64, u8)>,
    phase: PhaseOne,
    attacked_owner: Option<String>,
    rest: Arc<[CompactCallbackRef]>,
}

impl ListenerTail {
    pub(super) fn resume(
        mut self,
        world: &mut BattleWorld,
        ctx: &mut ExecutionContext,
        result: RunResult,
    ) -> RunResult {
        let mut result = self.phase.finish(world, ctx, result, true);
        if let Err(Stop::Paused(p)) = &mut result {
            p.push_listener(self);
            return result;
        }
        if let Some(key) = self.guard {
            world.active_listener_events.remove(&key);
        }
        self.scope.restore(ctx);
        result?;
        world.run_listener_pass(
            &self.rest,
            ctx,
            self.guard.map(|(_, tag)| tag),
            !matches!(self.phase, PhaseOne::Normal),
            self.attacked_owner.as_deref(),
            true,
        )
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct EventTail {
    event: String,
    owner: Option<String>,
    exclude: Option<u64>,
    propagation: Option<Propagation>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Propagation {
    next_uid: u64,
    done: Vec<(u64, usize)>,
    passes: usize,
}

impl EventTail {
    pub(super) fn resume(self, world: &mut BattleWorld, ctx: &mut ExecutionContext) -> RunResult {
        let owner = self.owner.as_deref();
        if let Some(propagation) = self.propagation {
            world.run_hit_passes(&self.event, owner, self.exclude, ctx, propagation, true)?;
        }
        world.finish_event(&self.event, owner);
        Ok(())
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct AddEvents {
    owner: String,
    caster: String,
    uid: u64,
    next: usize,
}

impl AddEvents {
    pub(super) fn resume(self, world: &mut BattleWorld, ctx: &mut ExecutionContext) -> RunResult {
        world.run_add_events(&self.owner, &self.caster, self.uid, self.next, ctx, true)
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct FinishAdd {
    owner: String,
    name: String,
    reference: String,
    callback: ExecutionContext,
    outcome: AddModifierOutcome,
    after_watches: bool,
    sub: Option<crate::vm::ops::modifier::SubCursor>,
}

impl FinishAdd {
    pub(super) fn resume(self, world: &mut BattleWorld, result: RunResult) -> RunResult {
        if self.after_watches {
            result?;
            return world.attach_after_watches(
                &self.owner, &self.name, &self.reference, &self.callback.ability_name,
                || &self.callback, &self.outcome, true, self.sub,
            );
        }
        world.finish_add_modifier(
            &self.owner,
            &self.name,
            &self.reference,
            &self.callback.ability_name,
            || &self.callback,
            &self.outcome,
            result,
            true,
        )
    }
}

impl BattleWorld {
    pub(super) fn run_event_ex(
        &mut self,
        event: &str,
        owner: Option<&str>,
        exclude: Option<u64>,
        ctx: &mut ExecutionContext,
        can_suspend: bool,
    ) -> RunResult {
        if !self.modifier_engine.has_event_listeners(event, owner) {
            self.finish_event(event, owner);
            return Ok(());
        }
        if self.internal_trace.is_enabled() {
            self.internal_trace.record(
                self.current_av,
                crate::internal_trace::InternalEventKind::EventDispatch {
                    site: "world.dispatch_event_ex".to_string(),
                    event_name: event.to_string(),
                    numeric_id: None,
                    owner: owner.map(str::to_string),
                    exclude_uid: exclude,
                },
            );
        }
        self.sync_views_fast();
        if matches!(
            event,
            "OnBeforeHitAll" | "OnBeforeBeingHitAll" | "OnBeforeHit" | "OnBeforeBeingHit"
        ) {
            let propagation = Propagation {
                next_uid: self.modifier_engine.next_uid_snapshot(),
                done: Vec::new(),
                passes: 0,
            };
            return self.run_hit_passes(event, owner, exclude, ctx, propagation, can_suspend);
        }
        let positions = (event == "OnEnterBattle").then(|| {
            self.entities
                .iter()
                .enumerate()
                .map(|(i, e)| (e.name.clone(), i))
                .collect()
        });
        let tag = match event {
            "OnListenModifierAdd" => Some(0),
            "OnListenModifierOnStack" => Some(1),
            "OnListenModifierRemove" => Some(2),
            "OnModifierAdd" => Some(3),
            "OnModifierOnStack" => Some(4),
            "OnModifierRemove" => Some(5),
            "OnAddModifierSuc" => Some(6),
            _ => None,
        };
        let cbs = self.modifier_engine.collect_event_callbacks_compact(
            &self.bundle,
            event,
            owner,
            None,
            ctx.param_entity_id.as_deref(),
            exclude,
            None,
            positions.as_ref(),
            Some(&self.entities),
            self.oracle.v2_modifier_oracle_enabled,
        );
        let attacked_owner = if event == "OnBeforeBeingAttacked"
            && self.get_entity(&ctx.caster_id).is_some_and(|e| e.is_enemy)
        {
            owner
        } else {
            None
        };
        let mut result = self.run_listener_pass(
            cbs.iter().as_slice(), ctx, tag, event == "OnPhase1", attacked_owner, can_suspend,
        );
        if result.is_ok() {
            self.finish_event(event, owner);
        } else if event == "OnEndBreak" {
            if let Err(Stop::Paused(p)) = &mut result {
                p.push_event(EventTail {
                    event: event.into(),
                    owner: owner.map(str::to_owned),
                    exclude,
                    propagation: None,
                });
            }
        }
        result
    }

    fn finish_event(&mut self, event: &str, owner: Option<&str>) {
        if event == "OnEndBreak" {
            if let Some(e) = owner
                .and_then(|id| self.get_entity_mut(id))
                .filter(|e| !e.is_broken)
            {
                e.red_stance_active = false;
                e.current_red_stance = 0.0;
                e.red_stance_count = if e.max_red_stance > 0.0 {
                    e.base_red_stance_count.max(0)
                } else {
                    0
                };
            }
        }
    }

    fn run_hit_passes(
        &mut self,
        event: &str,
        owner: Option<&str>,
        exclude: Option<u64>,
        ctx: &mut ExecutionContext,
        mut state: Propagation,
        can_suspend: bool,
    ) -> RunResult {
        while state.passes < 5 {
            let next_uid = self.modifier_engine.next_uid_snapshot();
            if state.passes != 0 && next_uid == state.next_uid {
                break;
            }
            state.next_uid = next_uid;
            let cbs = self.modifier_engine.collect_event_callbacks_compact(
                &self.bundle,
                event,
                owner,
                None,
                ctx.param_entity_id.as_deref(),
                exclude,
                None,
                None,
                Some(&self.entities),
                self.oracle.v2_modifier_oracle_enabled,
            );
            // Commit the snapshot once: the rest of this pass is owned by ListenerTail.
            let filtered;
            let callbacks = if state.passes == 0 {
                state.done.extend(cbs.iter().map(|cb| (cb.mod_uid, cb.cb_idx)));
                cbs.iter().as_slice()
            } else {
                filtered = cbs
                    .into_iter()
                    .filter(|cb| {
                        let key = (cb.mod_uid, cb.cb_idx);
                        if state.done.contains(&key) {
                            return false;
                        }
                        state.done.push(key);
                        true
                    })
                    .collect::<Vec<_>>();
                &filtered
            };
            if callbacks.is_empty() {
                break;
            }
            state.passes += 1;
            let mut result = self.run_listener_pass(callbacks, ctx, None, false, None, can_suspend);
            if let Err(Stop::Paused(p)) = &mut result {
                p.push_event(EventTail {
                    event: event.into(),
                    owner: owner.map(str::to_owned),
                    exclude,
                    propagation: Some(state),
                });
                return result;
            }
            result?;
        }
        Ok(())
    }

    fn run_listener_pass(
        &mut self,
        callbacks: &[CompactCallbackRef],
        ctx: &mut ExecutionContext,
        tag: Option<u8>,
        phase1: bool,
        attacked_owner: Option<&str>,
        can_suspend: bool,
    ) -> RunResult {
        if callbacks.is_empty() {
            return Ok(());
        }
        let scope = ListenerScope::save(ctx);
        for (index, cb) in callbacks.iter().enumerate() {
            let guard = tag.map(|t| (cb.mod_uid, t));
            if guard.is_some_and(|key| self.active_listener_events.contains(&key)) {
                continue;
            }
            // Earlier listeners may remove a later one, including during suspension.
            let Some(listener) = self.modifier_engine.get_modifier(cb.mod_uid) else {
                continue;
            };
            if attacked_owner == Some(listener.owner_id.as_str()) && listener.caster_id != listener.owner_id {
                continue;
            }
            scope.enter(
                ctx,
                listener,
                (InsertListener::Callback(cb.cb_idx), self.task_path.len()),
            );
            if let Some(key) = guard {
                self.active_listener_events.insert(key);
            }
            let mut phase = if phase1 {
                let top = self.attack_scope_depth == 0;
                self.in_modifier_phase1_depth += 1;
                self.attack_scope_depth += 1;
                PhaseOne::Callback { top }
            } else {
                PhaseOne::Normal
            };
            let tasks = match cb.raw_tasks.as_deref() {
                Some(raw) => Tasks::Raw(raw),
                None => Tasks::Compiled(&cb.compiled_tasks),
            };
            let result = self.run_tasks(tasks, ctx, can_suspend, 0);
            let mut result = phase.finish(self, ctx, result, can_suspend);
            if let Err(Stop::Paused(p)) = &mut result {
                p.push_listener(ListenerTail {
                    scope,
                    guard,
                    phase,
                    attacked_owner: attacked_owner.map(str::to_owned),
                    rest: Arc::from(&callbacks[index + 1..]),
                });
                return result;
            }
            if let Some(key) = guard {
                self.active_listener_events.remove(&key);
            }
            if let Err(stop) = result {
                scope.restore(ctx);
                return Err(stop);
            }
        }
        scope.restore(ctx);
        Ok(())
    }

    pub(in crate::vm) fn run_add_events(
        &mut self,
        owner: &str,
        caster: &str,
        uid: u64,
        start: usize,
        ctx: &mut ExecutionContext,
        can_suspend: bool,
    ) -> RunResult {
        let events = [
            ("OnModifierAdd", Some(owner), None),
            ("OnListenModifierAdd", None, None),
            ("OnModifierOnStack", Some(owner), Some(uid)),
            ("OnListenModifierOnStack", None, Some(uid)),
            ("OnAddModifierSuc", Some(caster), Some(uid)),
        ];
        let count = if caster.is_empty() { 4 } else { events.len() };
        for (index, &(event, target, exclude)) in events[..count].iter().enumerate().skip(start) {
            let mut result = self.run_event(event, target, exclude, ctx, can_suspend);
            if let Err(Stop::Paused(p)) = &mut result {
                p.push_add_events(AddEvents {
                    owner: owner.to_owned(),
                    caster: caster.to_owned(),
                    uid,
                    next: index + 1,
                });
            }
            result?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::vm) fn finish_add_modifier<'a>(
        &mut self,
        owner: &str,
        name: &str,
        reference: &str,
        ability: &str,
        callback: impl Fn() -> &'a ExecutionContext,
        outcome: &AddModifierOutcome,
        mut result: RunResult,
        can_suspend: bool,
    ) -> RunResult {
        let tail = |after_watches| FinishAdd {
            owner: owner.to_owned(),
            name: name.to_owned(),
            reference: reference.to_owned(),
            callback: callback().clone(),
            outcome: outcome.clone(),
            after_watches,
            sub: None,
        };
        if let Err(Stop::Paused(p)) = &mut result {
            p.push_finish_add(tail(false));
            return result;
        }
        if result.is_ok()
            && !self.dirty_apc_entities.contains(owner)
            && self.modifier_engine.has_apc_watcher_for_owner(owner)
        {
            self.dirty_apc_entities.insert(owner.to_owned());
        }
        self.apc_defer_depth = self.apc_defer_depth.saturating_sub(1);
        result?;
        if self.apc_defer_depth == 0 || outcome.is_transient_replace_dip {
            let mut flush = self.run_dirty_apc(Vec::new(), can_suspend);
            if let Err(Stop::Paused(p)) = &mut flush {
                p.push_finish_add(tail(true));
            }
            flush?;
        }
        self.attach_after_watches(owner, name, reference, ability, callback, outcome, can_suspend, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn attach_after_watches<'a>(
        &mut self, owner: &str, name: &str, reference: &str, ability: &str,
        callback: impl Fn() -> &'a ExecutionContext, outcome: &AddModifierOutcome,
        can_suspend: bool, mut sub: Option<crate::vm::ops::modifier::SubCursor>,
    ) -> RunResult {
        let mut result = self.attach_sub_modifiers(
            outcome.uid, name, reference, ability, &callback, can_suspend, &mut sub,
        );
        if let Err(Stop::Paused(p)) = &mut result {
            p.push_finish_add(FinishAdd {
                owner: owner.into(), name: name.into(), reference: reference.into(),
                callback: callback().clone(), outcome: outcome.clone(), after_watches: true, sub,
            });
        }
        result?;
        if outcome.is_new {
            self.init_dynamic_value_ranges(outcome.uid)?;
        }
        if !matches!(owner, "__LEVEL__" | "__LIGHT_TEAM__")
            && self
                .modifier_engine
                .get_modifier(outcome.uid)
                .is_some_and(|m| m.behavior_flags.contains("501"))
        {
            let to_clear: Vec<u64> = self
                .modifier_engine
                .get_owner_modifier_uids(owner, None)
                .into_iter()
                .filter(|&uid| {
                    uid != outcome.uid
                        && self.modifier_engine.get_modifier(uid).is_some_and(|m| {
                            !m.destroyed
                                && (m.behavior_flags.contains("STAT_CTRL")
                                    || m.behavior_flags.contains("DisableAction"))
                                && !m.behavior_flags.contains("STAT_ForceControl")
                        })
                })
                .collect();
            for rem_uid in to_clear {
                let need_dispel_event = self
                    .modifier_engine
                    .has_event_listeners("OnModifierDispel", Some(owner))
                    || self
                        .modifier_engine
                        .has_event_listeners("OnListenModifierDispel", None);
                let dispel_meta = if need_dispel_event {
                    self.modifier_engine.get_modifier(rem_uid).map(|m| {
                        (
                            m.name.clone(),
                            m.behavior_flags.iter().cloned().collect::<Vec<_>>(),
                            m.status_type.clone(),
                        )
                    })
                } else {
                    None
                };
                self.destroy_modifier_with_lifecycle(rem_uid)?;
                if let Some((mod_name, mod_flags, mod_status)) = dispel_meta {
                    let ctx = callback();
                    let mut dispel_ctx = ExecutionContext::new(&ctx.caster_id, &ctx.ability_name);
                    dispel_ctx.param_entity_id = Some(owner.to_string());
                    dispel_ctx.param_entity2_id = Some(ctx.caster_id.clone());
                    dispel_ctx.callback_modifier_name = mod_name;
                    dispel_ctx.callback_behavior_flags = mod_flags;
                    dispel_ctx.callback_status_type = mod_status;
                    dispel_ctx.callback_modifier_uid = Some(rem_uid);
                    self.dispatch_event_ex(
                        "OnModifierDispel",
                        Some(owner),
                        None,
                        &mut dispel_ctx,
                    )?;
                    self.dispatch_event_ex(
                        "OnListenModifierDispel",
                        None,
                        None,
                        &mut dispel_ctx,
                    )?;
                }
            }
        }
        Ok(())
    }
}
