//! Single-pass events keep their original listener snapshot across a draw.
use super::{BattleWorld, ExecutionContext, FxHashMap, RunResult, Stop, Tasks};
use crate::scheduler::InsertListener;
use crate::vm::modifier_engine::{AddModifierOutcome, CompactCallbackRef, VmModifierInstance};
use std::sync::Arc;

#[derive(Clone, Debug)]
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

    fn enter(
        &self,
        ctx: &mut ExecutionContext,
        listener: &VmModifierInstance,
        site: (InsertListener, usize),
    ) {
        // Siblings start from the same parent locals, but can reuse the previous buffers.
        ctx.caster_id.clone_from(&listener.caster_id);
        ctx.modifier_owner_id.get_or_insert_default().clone_from(&listener.owner_id);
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

#[derive(Clone, Debug)]
pub(super) struct ListenerTail {
    scope: ListenerScope,
    guard: Option<(u64, u8)>,
    rest: Arc<[CompactCallbackRef]>,
}

impl ListenerTail {
    pub(super) fn resume(
        self,
        world: &mut BattleWorld,
        ctx: &mut ExecutionContext,
        result: RunResult,
    ) -> RunResult {
        if let Some(key) = self.guard {
            world.active_listener_events.remove(&key);
        }
        self.scope.restore(ctx);
        result?;
        world.run_listener_pass(
            &self.rest,
            ctx,
            self.guard.map(|(_, tag)| tag),
            false,
            None,
            None,
            false,
            true,
        )?;
        Ok(())
    }
}

#[derive(Clone, Debug)]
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

#[derive(Clone, Debug)]
pub(super) struct FinishAdd {
    owner: String,
    name: String,
    reference: String,
    callback: ExecutionContext,
    outcome: AddModifierOutcome,
}

impl FinishAdd {
    pub(super) fn resume(self, world: &mut BattleWorld, result: RunResult) -> RunResult {
        world.finish_add_modifier(
            &self.owner,
            &self.name,
            &self.reference,
            &self.callback.ability_name,
            || &self.callback,
            &self.outcome,
            result,
        )
    }
}

impl BattleWorld {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_listener_pass(
        &mut self,
        callbacks: &[CompactCallbackRef],
        ctx: &mut ExecutionContext,
        tag: Option<u8>,
        phase1: bool,
        attacked_owner: Option<&str>,
        mut dispatched: Option<&mut Vec<(u64, usize)>>,
        skip_dispatched: bool,
        can_suspend: bool,
    ) -> Result<bool, Stop> {
        let mut ran_any = false;
        let scope = ListenerScope::save(ctx);
        for (index, cb) in callbacks.iter().enumerate() {
            if let Some(done) = dispatched.as_deref_mut() {
                let key = (cb.mod_uid, cb.cb_idx);
                if skip_dispatched && done.contains(&key) {
                    continue;
                }
                done.push(key);
            }
            ran_any = true;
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
            let phase1_top = phase1 && self.attack_scope_depth == 0;
            if phase1 {
                self.in_modifier_phase1_depth += 1;
                self.attack_scope_depth += 1;
            }
            let tasks = match cb.raw_tasks.as_deref() {
                Some(raw) => Tasks::Raw(raw),
                None => Tasks::Compiled(&cb.compiled_tasks),
            };
            // Hit propagation and phase 1 need their own cursors and settlement tails.
            let resumable = can_suspend && !phase1 && dispatched.is_none();
            let mut result = self.run_tasks(tasks, ctx, resumable, 0);
            if let Err(Stop::Paused(p)) = &mut result {
                p.push_listener(ListenerTail {
                    scope,
                    guard,
                    rest: Arc::from(&callbacks[index + 1..]),
                });
                return result.map(|_| ran_any);
            }
            if phase1 {
                self.attack_scope_depth = self.attack_scope_depth.saturating_sub(1);
                if phase1_top && result.is_ok() && !self.merged_attack_scope_active {
                    result = self.settle_attack_boundary().map_err(Stop::Error);
                }
                self.in_modifier_phase1_depth = self.in_modifier_phase1_depth.saturating_sub(1);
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
        Ok(ran_any)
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
    ) -> RunResult {
        if let Err(Stop::Paused(p)) = &mut result {
            p.push_finish_add(FinishAdd {
                owner: owner.to_owned(),
                name: name.to_owned(),
                reference: reference.to_owned(),
                callback: callback().clone(),
                outcome: outcome.clone(),
            });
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
            self.flush_dirty_apc()?;
        }
        self.attach_sub_modifiers(outcome.uid, name, reference, ability, &callback)?;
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
