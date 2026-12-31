//! Official ConfigAbility Task Executor (Phase 2 Part 2).
//!
//! Core `BattleWorld` state and view/stat helpers live in `vm::world`; large
//! categorized task handlers live in `vm::ops::{combat,dynamic,modifier,stage,turn}`.

pub use crate::vm::world::*;

mod condition;
mod continuation;
mod initialize;
mod listeners;
mod targets;
pub(in crate::vm) use targets::TargetConsumer;
mod trigger;
pub use continuation::AbilityContinuation;
pub(crate) use initialize::InitStep;
pub(in crate::vm) use continuation::{RunResult, Stop, TemplateScope};
pub(in crate::vm) use continuation::Tasks;
pub(in crate::vm) use condition::ConditionConsumer;
pub(crate) use condition::PredicateCursor;

#[cfg(test)]
mod continuation_tests;

use crate::expr::dotnet_hash;
use crate::status::StatType;
use crate::vm::ir::parse_hash_from_value;
use crate::vm::predicates::{compare_values, eval_predicate, normalize_element, str_val, PredicateWorld};
use crate::vm::random::RetargetMatches;
use crate::vm::target_alias::{resolve_target_type, ExecutionContext, TargetWorld};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct AfterAttack {
    attacker: String,
    targets: Vec<String>,
    previous_targets: Vec<String>,
    previous_in_after: bool,
    next: AfterAttackStep,
    dying: crate::vm::death::DyingBatch,
    defer_deaths: bool,
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
enum AfterAttackStep {
    Listen,
    Attacked(usize),
    AttackedEnd(usize),
    Finish,
    Cleaned,
}

impl BattleWorld {
    /// Execute a compiled `ConfigAbility` (`OnAdd` / `OnStart`) by name.
    pub fn execute_ability(
        &mut self,
        ability_name: &str,
        ctx: ExecutionContext,
        phase: &str,
    ) -> Result<(), String> {
        self.run_ability(ability_name, ctx, phase, false, None).map_err(Stop::error)
    }

    fn run_ability(
        &mut self,
        ability_name: &str,
        mut ctx: ExecutionContext,
        phase: &str,
        can_suspend: bool,
        caller: Option<&ExecutionContext>,
    ) -> RunResult {
        let (
            on_add_tasks,
            on_start_tasks,
            on_insert_abort_tasks,
            c_on_add,
            c_on_start,
            c_on_insert_abort,
            use_skill_targets,
            def_dyns,
        ) = {
            let Some(ab) = self.bundle.abilities.get(ability_name) else {
                return self.missing_reference("ConfigAbility", ability_name, caller.unwrap_or(&ctx))
                    .map_err(Stop::Error);
            };
            (
                ab.on_add.clone(),
                ab.on_start.clone(),
                ab.on_insert_abort.clone(),
                ab.compiled_on_add.clone(),
                ab.compiled_on_start.clone(),
                ab.compiled_on_insert_abort.clone(),
                ab.target_info_type == "SkillTargetEntityList",
                ab.default_dynamic_floats.clone(),
            )
        };
        ctx.ability_name = ability_name.to_string();
        ctx.ability_target_selection = None;
        ctx.ability_owner_targets = None;
        for (dh, dv) in def_dyns {
            ctx.local_dynamics.entry(dh).or_insert(dv);
        }
        if use_skill_targets && !ctx.skill_target_ids.is_empty() {
            ctx.ability_target_ids = ctx.skill_target_ids.clone();
        }
        let is_top_level = self.attack_scope_depth == 0;
        self.attack_scope_depth += 1;
        if is_top_level && !self.merged_attack_scope_active {
            self.attack_seq += 1;
            self.prepare_attack_fired.clear();
            self.before_being_attacked_fired.clear();
            self.attack_blocked_targets.clear();
            self.attack_targets_by_attacker.clear();
            self.pending_after_attack = None;
        }
        let use_raw = self.oracle.v2_modifier_oracle_enabled;
        let add_key = (ctx.caster_id.clone(), ability_name.to_string());
        let mut res = Ok(());
        if phase != "OnInsertAbort" && !c_on_add.is_empty() && self.added_abilities.insert(add_key) {
            let tasks = Tasks::phase(use_raw, &on_add_tasks, &c_on_add);
            res = self.run_tasks(tasks, &mut ctx, can_suspend, 0);
        }
        let (raw, compiled) = if phase == "OnInsertAbort" {
            (on_insert_abort_tasks, c_on_insert_abort)
        } else {
            (on_start_tasks, c_on_start)
        };
        if phase != "OnAdd" && !compiled.is_empty() {
            let tasks = Tasks::phase(use_raw, &raw, &compiled);
            match &mut res {
                Ok(()) => res = self.run_tasks(tasks, &mut ctx, can_suspend, 0),
                Err(Stop::Paused(p)) => p.push_tasks(tasks, 0),
                Err(Stop::Error(_)) => {}
            }
        }
        self.finish_ability(res, can_suspend)
    }

    fn finish_ability(&mut self, mut res: RunResult, can_suspend: bool) -> RunResult {
        if let Err(Stop::Paused(p)) = &mut res {
            p.push_ability_end();
            return res;
        }
        self.attack_scope_depth = self.attack_scope_depth.saturating_sub(1);
        if self.attack_scope_depth == 0 && res.is_ok() {
            if !self.merged_attack_scope_active {
                return self.run_attack_boundary(can_suspend);
            } else if !self.pending_dying_entities.is_empty() {
                let batch = std::mem::take(&mut self.pending_dying_entities);
                for item in batch {
                    if !self.pending_skip_dead_enemies.iter().any(|x| x.0 == item.0) {
                        self.pending_skip_dead_enemies.push(item);
                    }
                }
            }
        }
        res
    }

    /// Flush deferred post-attack lifecycle hooks (`OnAfterAttack` / `OnAfterBeingAttacked` / `End`).
    pub fn settle_attack_boundary(&mut self) -> Result<(), String> {
        self.run_attack_boundary(false).map_err(Stop::error)
    }

    pub(in crate::vm) fn run_attack_boundary(&mut self, can_suspend: bool) -> RunResult {
        self.run_attack_hooks(can_suspend, false)
    }

    fn run_attack_hooks(&mut self, can_suspend: bool, defer_deaths: bool) -> RunResult {
        if !defer_deaths && !self.pending_skip_dead_enemies.is_empty() {
            let skip_batch = std::mem::take(&mut self.pending_skip_dead_enemies);
            let cur_batch = std::mem::take(&mut self.pending_dying_entities);
            let mut merged: Vec<(String, String)> = Vec::with_capacity(skip_batch.len() + cur_batch.len());
            for item in skip_batch.into_iter().chain(cur_batch) {
                if !merged.iter().any(|x| x.0 == item.0) {
                    merged.push(item);
                }
            }
            self.pending_dying_entities = merged;
        }
        let Some(pending) = self.pending_after_attack.take() else {
            if defer_deaths {
                return Ok(());
            }
            if !self.pending_dying_entities.is_empty() {
                return self.run_dying_boundary(Default::default(), can_suspend);
            }
            self.flush_pending_limbo()?;
            return Ok(());
        };
        let prev_in_after = self.in_after_attack;
        self.in_after_attack = true;
        let prev_settling_targets =
            std::mem::replace(&mut self.settling_attack_targets, pending.target_ids.clone());
        let mut after_ctx = ExecutionContext::new(&pending.attacker_id, &pending.ability_name);
        after_ctx.attack_target_ids = pending.target_ids.clone();
        after_ctx.ability_target_ids = pending.target_ids.clone();
        after_ctx.current_attack_type = pending.attack_type;
        after_ctx.current_skill_type = pending.skill_type;
        let mut final_dd = pending.base_ddata;
        final_dd.insert("FinalDamage".to_string(), pending.total_damage);
        final_dd.insert("Result_FinalDamageBase".to_string(), pending.total_damage);
        after_ctx.damage_data = Some(final_dd);

        let tail = AfterAttack {
            attacker: pending.attacker_id,
            targets: pending.target_ids,
            previous_targets: prev_settling_targets,
            previous_in_after: prev_in_after,
            next: AfterAttackStep::Listen,
            dying: Default::default(),
            defer_deaths,
        };
        let mut result = self.run_event(
            "OnAfterAttack", Some(&tail.attacker), None, &mut after_ctx, can_suspend,
        );
        if let Err(Stop::Paused(p)) = &mut result {
            p.push_after_attack(tail);
            return result;
        }
        self.finish_after_attack(tail, &mut after_ctx, result, can_suspend)
    }

    fn finish_after_attack(
        &mut self,
        mut tail: AfterAttack,
        ctx: &mut ExecutionContext,
        result: RunResult,
        can_suspend: bool,
    ) -> RunResult {
        let mut result = result.and_then(|()| loop {
            use AfterAttackStep::*;
            let (event, owner) = match tail.next {
                Listen => {
                    tail.next = Attacked(0);
                    ("OnListenAfterAttack", None)
                }
                Attacked(i) if i < tail.targets.len() => {
                    tail.next = Attacked(i + 1);
                    ("OnAfterBeingAttacked", Some(tail.targets[i].as_str()))
                }
                Attacked(_) => {
                    self.settle_dying_batch(&mut tail, ctx, can_suspend)?;
                    tail.next = AttackedEnd(0);
                    continue;
                }
                AttackedEnd(i) if i < tail.targets.len() => {
                    tail.next = AttackedEnd(i + 1);
                    ("OnAfterBeingAttackedEnd", Some(tail.targets[i].as_str()))
                }
                AttackedEnd(_) => {
                    tail.next = Finish;
                    ("OnListenAfterAttackEnd", None)
                }
                Finish => {
                    self.settle_dying_batch(&mut tail, ctx, can_suspend)?;
                    tail.next = Cleaned;
                    break self.finalize_attack_deaths(std::mem::take(&mut tail.dying.finalized), false, can_suspend);
                }
                Cleaned => break Ok(()),
            };
            self.run_event_with_params(event, owner, ctx, &tail.attacker, None, can_suspend)?;
        });
        if let Err(Stop::Paused(p)) = &mut result {
            p.push_after_attack(tail);
            return result;
        }
        if !tail.previous_in_after {
            self.restore_pending_exit_break_tdr();
        }
        self.settling_attack_targets = tail.previous_targets;
        self.in_after_attack = tail.previous_in_after;
        result
    }

    fn settle_dying_batch(&mut self, tail: &mut AfterAttack, ctx: &mut ExecutionContext, can_suspend: bool) -> RunResult {
        if tail.defer_deaths {
            return Ok(());
        }
        let mut result = self.run_dying_batch(&mut tail.dying, can_suspend);
        if let Err(Stop::Paused(p)) = &mut result {
            p.push_parent(ctx);
        }
        result?;
        self.flush_pending_limbo()?;
        Ok(())
    }

    fn run_dying_boundary(&mut self, mut batch: crate::vm::death::DyingBatch, can_suspend: bool) -> RunResult {
        let mut result = self.run_dying_batch(&mut batch, can_suspend);
        if let Err(Stop::Paused(p)) = &mut result {
            p.push_dying_boundary(batch);
            return result;
        }
        result?;
        self.finalize_attack_deaths(batch.finalized, true, can_suspend)
    }

    fn finalize_attack_deaths(&mut self, finalized_dead: Vec<String>, flush: bool, can_suspend: bool) -> RunResult {
        let mut dead = finalized_dead.into_iter();
        while let Some(dead_tid) = dead.next() {
            let still_dead = self
                .get_entity(&dead_tid)
                .is_some_and(|e| e.current_hp <= 0.0 && !e.is_infinite_hp && !e.in_deathrattle_limbo);
            if still_dead {
                let is_memosprite = self.get_entity(&dead_tid).is_some_and(|e| e.is_memosprite);
                let mut result = self.run_death_modifiers(&dead_tid, can_suspend);
                if let Err(Stop::Paused(p)) = &mut result {
                    p.push_attack_deaths(is_memosprite.then_some(dead_tid), dead.collect(), flush);
                    return result;
                }
                result?;
                if is_memosprite && self.current_turn_entity.as_deref() == Some(dead_tid.as_str()) {
                    self.current_turn_entity = None;
                }
            }
        }
        if flush { self.flush_pending_limbo()?; }
        Ok(())
    }

    pub(crate) fn restore_pending_exit_break_tdr(&mut self) {
        if !self.pending_exit_break_tdr_restore.is_empty() {
            let restores = std::mem::take(&mut self.pending_exit_break_tdr_restore);
            for (rtid, saved_tdr) in restores {
                if let Some(e) = self.get_entity_mut(&rtid) {
                    if !e.is_broken
                        && e.phase_saved_toughness_dmg_reduction.is_none()
                        && e.toughness_dmg_reduction == 0.0
                    {
                        e.toughness_dmg_reduction = saved_tdr;
                    }
                }
            }
        }
    }


    /// Dispatch a modifier lifecycle or combat event in exact official priority order.
    pub fn dispatch_event(
        &mut self,
        event_name: &str,
        owner_id: Option<&str>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.run_event(event_name, owner_id, None, ctx, false).map_err(Stop::error)
    }

    pub(in crate::vm) fn run_event(
        &mut self,
        event_name: &str,
        owner_id: Option<&str>,
        exclude_uid: Option<u64>,
        ctx: &mut ExecutionContext,
        can_suspend: bool,
    ) -> RunResult {
        if event_name == "OnHPChange" && ctx.change_value > 0.0 {
            if let Some(tid) = owner_id {
                self.cancel_hit_death(tid);
            }
        }
        if self.native_challenge {
            match event_name {
                "OnListenTurnEnd" if self.current_turn_id > 0 => {
                    // Peak targets listen to CurrentTurnOwnerEntity, not the OnPhase1 clock.
                    if let Some(event) = self.current_turn_entity.as_deref()
                        .and_then(|name| self.get_entity(name))
                        .filter(|e| e.is_battle_event && e.is_countdown
                            && e.battle_event_sub_type == "BattleVersusBarWarningEvent")
                    {
                        let key = (event.avatar_id, self.current_turn_id);
                        let mut result = self.run_event_ex(event_name, owner_id, exclude_uid, ctx, can_suspend);
                        if let Err(Stop::Paused(p)) = &mut result {
                            p.push_peak_turn_end(key);
                        } else if result.is_ok() && !self.peak_turn_ends.contains(&key) {
                            self.peak_turn_ends.push(key);
                        }
                        return result;
                    }
                }
                "OnListenCharacterDie" => {
                    if let Some(entity) = ctx.param_entity_id.as_deref()
                        .and_then(|id| self.get_entity_mut(id))
                        .filter(|e| crate::vm::death::is_challenge_avatar(e)
                            && e.death_state() == crate::entity::DeathState::Dead)
                    {
                        // ForceKill dispatches directly, bypassing dispatch_listen_die_once.
                        entity.listen_die_dispatched = true;
                        let name = entity.name.clone();
                        self.challenge_avatar_deaths.push(name);
                    }
                }
                "OnHPChange" if ctx.change_value > 0.0 => {
                    if let Some(entity) = owner_id.and_then(|id| self.get_entity_mut(id)) {
                        if entity.current_hp > 0.0 && crate::vm::death::is_challenge_avatar(entity) {
                            entity.listen_die_dispatched = false;
                        }
                    }
                }
                _ => {}
            }
        }
        self.run_event_ex(event_name, owner_id, exclude_uid, ctx, can_suspend)
    }

    // Attack hooks only: check each event after the preceding callbacks, before copying IDs.
    #[inline]
    pub(in crate::vm) fn dispatch_event_with_p1(
        &mut self,
        event_name: &str,
        owner_id: Option<&str>,
        ctx: &mut ExecutionContext,
        p1: &str,
    ) -> Result<(), String> {
        self.run_event_with_params(event_name, owner_id, ctx, p1, None, false).map_err(Stop::error)
    }

    #[inline]
    pub(in crate::vm) fn dispatch_event_with_p12(
        &mut self,
        event_name: &str,
        owner_id: Option<&str>,
        ctx: &mut ExecutionContext,
        p1: &str,
        p2: Option<&str>,
    ) -> Result<(), String> {
        self.run_event_with_params(event_name, owner_id, ctx, p1, Some(p2), false).map_err(Stop::error)
    }

    pub(in crate::vm) fn run_event_with_params(
        &mut self,
        event_name: &str,
        owner_id: Option<&str>,
        ctx: &mut ExecutionContext,
        p1: &str,
        p2: Option<Option<&str>>,
        can_suspend: bool,
    ) -> RunResult {
        if !self.modifier_engine.has_event_listeners(event_name, owner_id) {
            return Ok(());
        }
        let prev_p1 = ctx.param_entity_id.replace(p1.to_owned());
        let prev_p2 = p2.map(|value| std::mem::replace(&mut ctx.param_entity2_id, value.map(str::to_owned)));
        let mut result = self.run_event(event_name, owner_id, None, ctx, can_suspend);
        if let Err(Stop::Paused(p)) = &mut result {
            p.push_event_params(prev_p1, prev_p2);
        } else {
            ctx.param_entity_id = prev_p1;
            if let Some(value) = prev_p2 {
                ctx.param_entity2_id = value;
            }
        }
        result
    }

    pub fn dispatch_param_flag_callback(
        &mut self,
        flag: &str,
        base_ctx: &ExecutionContext,
    ) -> Result<(), String> {
        self.run_param_flag_callback(flag, base_ctx, false).map_err(Stop::error)
    }

    pub(in crate::vm) fn run_param_flag_callback(&mut self, flag: &str, base_ctx: &ExecutionContext, can_suspend: bool) -> RunResult {
        if !self
            .modifier_engine
            .has_event_listeners("CheckParamFlagCallBack", None)
        {
            return Ok(());
        }
        let mut cb_ctx = base_ctx.clone();
        if !cb_ctx.param_flags.iter().any(|f| f == flag) {
            cb_ctx.param_flags.push(flag.to_string());
        }
        self.run_event("CheckParamFlagCallBack", None, None, &mut cb_ctx, can_suspend)
    }

    pub fn dispatch_event_ex(
        &mut self,
        event_name: &str,
        owner_id: Option<&str>,
        exclude_uid: Option<u64>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.run_event_ex(event_name, owner_id, exclude_uid, ctx, false).map_err(Stop::error)
    }

    pub fn execute_compiled_tasks(
        &mut self,
        tasks: &[crate::vm::ir::CompiledTask],
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.run_tasks(Tasks::Compiled(tasks), ctx, false, 0).map_err(Stop::error)
    }

    #[inline]
    fn execute_compiled_task(
        &mut self,
        task: &crate::vm::ir::CompiledTask,
        ctx: &mut ExecutionContext,
        can_suspend: bool,
    ) -> RunResult {
        use crate::vm::ir::CompiledTask as CT;
        match task {
            CT::Sequence(list) => {
                self.task_count += 1;
                self.run_tasks(Tasks::Compiled(list), ctx, can_suspend, 0)
            }
            CT::PredicateTaskList {
                pred,
                success,
                failed,
            } => {
                self.task_count += 1;
                self.sync_views_fast();
                let passed = crate::vm::predicates::eval_compiled_pred_node(self, pred, ctx)?;
                let branch = if passed { success } else { failed };
                if !branch.is_empty() {
                    self.run_tasks(Tasks::Compiled(branch), ctx, can_suspend, 0)?;
                }
                Ok(())
            }
            CT::DamageByAttackProperty(v) => {
                self.task_count += 1;
                if let Some(m) = v.as_object() {
                    return self.run_damage_task(m, ctx, can_suspend);
                }
                Ok(())
            }
            CT::IncludeTemplate(tpl) => {
                self.task_count += 1;
                self.exec_compiled_include_template(tpl, ctx, can_suspend)
            }
            CT::SetDynamicValue(sdv) => {
                self.task_count += 1;
                self.sync_views_fast();
                let mut val = sdv.value.eval(|h| self.resolve_hash_value(h, ctx), 0.0);
                if let Some(map) = sdv.raw.as_object() {
                    if val < 0.0 && !self.non_negative_dynamics.is_empty() {
                        if let Some(tid) = self.dyn_scope_entities(map, ctx).into_iter().next() {
                            if self.non_negative_dynamics.contains(&(tid, sdv.key_hash)) {
                                val = 0.0;
                            }
                        }
                    }
                    self.run_dynamic_scoped(map, ctx, sdv.key_hash, val, can_suspend)?;
                }
                Ok(())
            }
            CT::SetDynamicValueByAddValue(sdv) => {
                self.task_count += 1;
                self.sync_views_fast();
                let Some(map) = sdv.raw.as_object() else {
                    return Ok(());
                };
                let kh = sdv.key_hash;
                let scope = sdv.scope.as_ref();
                let delta = sdv.delta.eval(|h| self.resolve_hash_value(h, ctx), 0.0);
                let lo = sdv
                    .min
                    .as_ref()
                    .map(|s| s.eval(|h| self.resolve_hash_value(h, ctx), -1e18));
                let hi = sdv
                    .max
                    .as_ref()
                    .map(|s| s.eval(|h| self.resolve_hash_value(h, ctx), 1e18));
                if scope == "ContextTaskTemplate"
                    || (scope.is_empty()
                        && ctx
                            .template_dynamics
                            .as_ref()
                            .is_some_and(|td| td.contains_key(&kh)))
                {
                    let cur = self.resolve_hash_value(kh, ctx);
                    let mut nxt = cur + delta;
                    if let Some(mv) = lo {
                        nxt = nxt.max(mv);
                    }
                    if let Some(mv) = hi {
                        nxt = nxt.min(mv);
                    }
                    let (previous, used_template) = if let Some(td) =
                        ctx.template_dynamics.as_mut().map(std::sync::Arc::make_mut)
                    {
                        let previous = td.get(&kh).copied();
                        td.insert(kh, nxt);
                        (previous, true)
                    } else {
                        let previous = ctx.local_dynamics.get(&kh).copied();
                        ctx.local_dynamics.insert(kh, nxt);
                        (previous, false)
                    };
                    self.trace_context_dynamic_write(
                        if used_template {
                            "world.compiled_set_dynamic_value_by_add_value.template_dynamic"
                        } else {
                            "world.compiled_set_dynamic_value_by_add_value.local"
                        },
                        scope,
                        kh,
                        previous,
                        nxt,
                    );
                } else {
                    let targets = self.dyn_scope_entities(map, ctx);
                    self.run_dynamic_targets(map, ctx, kh, crate::vm::ops::dynamic::DynamicWrite::Add { delta, lo, hi }, targets, can_suspend)?;
                }
                Ok(())
            }
            CT::ModifyDamageData(entries) => {
                self.task_count += 1;
                if ctx.damage_data.is_none() || entries.is_empty() {
                    return Ok(());
                }
                let n = entries.len();
                if n <= 8 {
                    let mut vals = [0.0f64; 8];
                    for (i, entry) in entries.iter().enumerate() {
                        vals[i] = entry.value.eval(|h| self.resolve_hash_value(h, ctx), 0.0);
                    }
                    if let Some(dd) = ctx.damage_data.as_mut() {
                        for (entry, &val) in entries.iter().zip(&vals[..n]) {
                            if let Some(slot) = dd.get_mut(entry.key.as_ref()) {
                                *slot = if entry.is_set { val } else { *slot + val };
                            } else {
                                dd.insert(entry.key.to_string(), val);
                            }
                        }
                    }
                } else {
                    let vals: Vec<f64> = entries
                        .iter()
                        .map(|entry| entry.value.eval(|h| self.resolve_hash_value(h, ctx), 0.0))
                        .collect();
                    if let Some(dd) = ctx.damage_data.as_mut() {
                        for (entry, val) in entries.iter().zip(vals) {
                            if let Some(slot) = dd.get_mut(entry.key.as_ref()) {
                                *slot = if entry.is_set { val } else { *slot + val };
                            } else {
                                dd.insert(entry.key.to_string(), val);
                            }
                        }
                    }
                }
                Ok(())
            }
            CT::StackProperty(sp) => {
                self.task_count += 1;
                let val = sp.value.eval(|h| self.resolve_hash_value(h, ctx), 0.0);
                if let Some(uid) = ctx.modifier_uid {
                    let is_deferred = self.deferred_hp_sync_uids.contains(&uid);
                    let owner_opt = self
                        .modifier_engine
                        .get_modifier(uid)
                        .map(|m| m.owner_id.clone());
                    if sp.alive_only_check {
                        if let Some(oid) = owner_opt.as_deref() {
                            if oid != "__LEVEL__"
                                && oid != "__LIGHT_TEAM__"
                                && self.get_entity(oid).is_some_and(|e| e.vm_limbo_pending)
                            {
                                return Ok(());
                            }
                        }
                    }
                    let old_max = if !is_deferred && sp.is_max_hp_prop {
                        owner_opt.as_deref().map(|oid| {
                            self.calculate_entity_stat(oid, StatType::MaxHpPercent, false, None)
                        })
                    } else {
                        None
                    };
                    let property_trace_before = if self.internal_trace.is_enabled() {
                        self.modifier_engine.get_modifier(uid).and_then(|m| {
                            (!m.destroyed).then(|| {
                                (
                                    m.owner_id.clone(),
                                    m.name.clone(),
                                    m.properties.get(sp.prop_name.as_ref()).copied(),
                                )
                            })
                        })
                    } else {
                        None
                    };
                    self.modifier_engine.stack_property(
                        uid,
                        sp.prop_name.as_ref(),
                        val,
                        sp.is_convert,
                        sp.is_refresh || ctx.stack_property_force_refresh,
                    );
                    if let Some((owner, modifier, before)) = property_trace_before {
                        let after = self
                            .modifier_engine
                            .get_modifier(uid)
                            .and_then(|m| m.properties.get(sp.prop_name.as_ref()).copied());
                        let site = "task.StackPropertyOrModifyProperty.compiled";
                        let (shadow_base, shadow_convert) =
                            if let Some(link) = crate::vm::verified_dynamic::official_base_convert_link(
                                sp.prop_name.as_ref(),
                            ) {
                                self.modifier_engine.get_modifier(uid).map_or(
                                    (None, None),
                                    |m| {
                                        (
                                            m.properties.get(link.base_property).copied(),
                                            m.properties.get(link.convert_property).copied(),
                                        )
                                    },
                                )
                            } else {
                                (None, None)
                            };
                        let shadow = crate::internal_trace::preview_property_adsorption(
                            site,
                            Some(owner.clone()),
                            &modifier,
                            uid,
                            sp.prop_name.as_ref(),
                            after,
                            shadow_base,
                            shadow_convert,
                        );
                        self.internal_trace.record(
                            self.current_av,
                            crate::internal_trace::InternalEventKind::PropertyWrite {
                                site: site.to_string(),
                                owner: Some(owner),
                                modifier,
                                uid,
                                property: sp.prop_name.to_string(),
                                requested: val,
                                is_refresh: sp.is_refresh || ctx.stack_property_force_refresh,
                                is_convert: sp.is_convert,
                                before,
                                after,
                            },
                        );
                        if let Some(shadow) = shadow {
                            self.internal_trace.record(self.current_av, shadow);
                        }
                    }
                    if !is_deferred {
                        if let Some(oid) = owner_opt {
                            if sp.is_dirty_hp_ratio {
                                self.recompute_dirty_hp_ratio(&oid)?;
                            } else if sp.is_speed_override {
                                let cur_val = self
                                    .modifier_engine
                                    .get_modifier(uid)
                                    .and_then(|m| m.properties.get("SpeedOverride").copied())
                                    .unwrap_or(val);
                                self.apply_speed_override_side_effect(&oid, cur_val);
                            } else if sp.is_base_speed {
                                self.recompute_countdown_base_speed(&oid);
                            }
                            if let Some(om) = old_max {
                                self.sync_entity_hp_after_max_hp_change(&oid, om, false);
                            }
                            self.check_property_changes(Some(&oid))?;
                        }
                    }
                }
                Ok(())
            }
            CT::SetModifierDynamicValue(smdv) => {
                self.task_count += 1;
                if let Some(uid) = ctx.modifier_uid {
                    let val = smdv.value.eval(|h| self.resolve_hash_value(h, ctx), 0.0);
                    let old_val = self
                        .modifier_engine
                        .get_modifier(uid)
                        .and_then(|m| m.dynamic_values.get(&smdv.key_hash).copied())
                        .unwrap_or(0.0);
                    let new_val = match smdv.func {
                        crate::vm::ir::ModDynFunc::Add => old_val + val,
                        crate::vm::ir::ModDynFunc::Sub => old_val - val,
                        crate::vm::ir::ModDynFunc::Mul => old_val * val,
                        crate::vm::ir::ModDynFunc::MaxSet => old_val.max(val),
                        crate::vm::ir::ModDynFunc::MinSet => old_val.min(val),
                        crate::vm::ir::ModDynFunc::Set => val,
                    };
                    if let Some(m) = self.modifier_engine.get_modifier_mut_preserving_flags(uid) {
                        m.dynamic_values.insert(smdv.key_hash, new_val);
                    }
                    if (new_val - old_val).abs() > 1e-12 {
                        let mut result = self.run_dynamic_changes(
                            None, Some(uid), smdv.key_hash, old_val, new_val, can_suspend,
                        );
                        if let Err(Stop::Paused(p)) = &mut result { p.push_parent(ctx); }
                        result?;
                    }
                }
                Ok(())
            }
            CT::Raw(v) => self.run_task(v, ctx, can_suspend),
        }
    }

    pub fn execute_tasks(&mut self, tasks: &[Value], ctx: &mut ExecutionContext) -> Result<(), String> {
        self.run_tasks(Tasks::Raw(tasks), ctx, false, 0).map_err(Stop::error)
    }

    fn run_hinted_task(&mut self, task: &Value, tail: &[Value], ctx: &mut ExecutionContext, can_suspend: bool) -> RunResult {
        let tt = task.get("$type").and_then(Value::as_str).unwrap_or("");
        if tt == "RPG.GameCore.LoopExecuteTaskList" || tt == "RPG.GameCore.PredicateTaskList" {
            let mut hashes = Vec::new();
            Self::find_random_chance_written_dyn_hashes(task, &mut hashes);
            for kh in hashes {
                let mut mods = Vec::new();
                Self::find_layer_add_mods_for_hash(tail, kh, &mut mods);
                if !mods.is_empty() {
                    let prev = self.pending_layer_bonus_hint.replace((mods, kh));
                    let mut res = self.run_task(task, ctx, can_suspend);
                    if let Err(Stop::Paused(p)) = &mut res {
                        p.push_layer_hint(prev);
                    } else {
                        self.pending_layer_bonus_hint = prev;
                    }
                    return res;
                }
            }
        }
        self.run_task(task, ctx, can_suspend)
    }

    fn eval_predicate_task_list_chance(
        &mut self,
        pred_val: Option<&Value>,
        succ_val: Option<&Value>,
        fail_val: Option<&Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<bool, String> {
        let mut action_delay_override: Option<bool> = None;
        if !self.oracle.enemy_action_delay_deltas.is_empty() {
            if let (Some(Value::Array(succ_l)), Some(Value::Array(fail_l))) = (succ_val, fail_val) {
                if succ_l.len() == 1 && fail_l.len() == 1 {
                    if let (Some(s0), Some(f0)) = (succ_l[0].as_object(), fail_l[0].as_object()) {
                        if s0.get("$type").and_then(Value::as_str)
                            == Some("RPG.GameCore.ModifyActionDelay")
                            && f0.get("$type").and_then(Value::as_str)
                                == Some("RPG.GameCore.ModifyActionDelay")
                            && s0.get("AddNormalizedValue").is_some()
                            && f0.get("AddNormalizedValue").is_some()
                        {
                            let v_s =
                                self.eval_dynamic_value(s0.get("AddNormalizedValue"), ctx, 0.0);
                            let v_f =
                                self.eval_dynamic_value(f0.get("AddNormalizedValue"), ctx, 0.0);
                            if (v_s - v_f).abs() > 1e-6 {
                                let resolved = s0
                                    .get("TargetType")
                                    .map(|ts| resolve_target_type(self, Some(ts), ctx))
                                    .unwrap_or_default();
                                let tgt_id = resolved
                                    .into_iter()
                                    .next()
                                    .or_else(|| ctx.param_entity_id.clone())
                                    .or_else(|| ctx.modifier_owner_id.clone())
                                    .unwrap_or_default();
                                let t_uid = self
                                    .get_entity(&tgt_id)
                                    .map(|e| e.avatar_id as i32)
                                    .unwrap_or(0);
                                let spd = if t_uid != 0 {
                                    self.calculate_entity_stat(
                                        &tgt_id,
                                        StatType::Speed,
                                        false,
                                        None,
                                    )
                                } else {
                                    0.0
                                };
                                if t_uid != 0 && spd > 0.0 {
                                    let cur_av = self.current_av;
                                    for (d_av, d_uid, d_val, used) in
                                        self.oracle.enemy_action_delay_deltas.iter_mut()
                                    {
                                        if *used || *d_uid != t_uid || (cur_av - *d_av).abs() > 0.30
                                        {
                                            continue;
                                        }
                                        let obs_norm = *d_val * spd / 10000.0;
                                        let err_s = (obs_norm - v_s).abs();
                                        let err_f = (obs_norm - v_f).abs();
                                        if err_s.min(err_f) <= 2e-3 {
                                            *used = true;
                                            action_delay_override = Some(err_s <= err_f);
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Some(ov) = action_delay_override {
            return Ok(ov);
        }
        if self.oracle.v2_modifier_oracle_enabled
            || !self.oracle.random_chance_mod_oracle.borrow().is_empty()
        {
            let mut hint_mods = Vec::new();
            if let Some(sl) = succ_val {
                Self::collect_task_modifier_names(sl, &mut hint_mods);
            }
            let prev = std::mem::replace(&mut self.pending_chance_hint_mods, hint_mods);
            let r = eval_predicate(self, pred_val, ctx);
            self.pending_chance_hint_mods = prev;
            return r;
        }
        eval_predicate(self, pred_val, ctx)
    }

    fn check_skipped_random_config_oracle(
        &mut self,
        taken: &[Value],
        skipped: &[Value],
        caster_id: &str,
    ) {
        for sk in skipped {
            let Some(sk_obj) = sk.as_object() else {
                continue;
            };
            if sk_obj.get("$type").and_then(Value::as_str) != Some("RPG.GameCore.RandomConfig") {
                continue;
            }
            let Some(Value::Array(rc_tlist)) = sk_obj.get("TaskList") else {
                continue;
            };
            let mut matched_idx: Option<usize> = None;
            for (idx, rc_item) in rc_tlist.iter().enumerate() {
                let matches = (taken.len() == 1 && rc_item == &taken[0])
                    || rc_item
                        .as_array()
                        .is_some_and(|arr| arr.as_slice() == taken);
                if matches {
                    matched_idx = Some(idx);
                    break;
                }
            }
            if let Some(midx) = matched_idx {
                self.skip_random_config_oracle(caster_id, midx);
                break;
            }
        }
    }

    fn exec_set_dynamic_value_by_add_value(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
        can_suspend: bool,
    ) -> RunResult {
        let mut dk_val: Option<&Value> = None;
        let mut k_val: Option<&Value> = None;
        let mut add_val: Option<&Value> = None;
        let mut val_v: Option<&Value> = None;
        let mut min_v: Option<&Value> = None;
        let mut max_v: Option<&Value> = None;
        let mut scope = "";
        for (k, v) in map {
            let kb = k.as_bytes();
            match (kb.len(), kb.first().copied()) {
                (10, Some(b'D')) if kb == b"DynamicKey" => dk_val = Some(v),
                (3, Some(b'K')) if kb == b"Key" => k_val = Some(v),
                (8, Some(b'A')) if kb == b"AddValue" => add_val = Some(v),
                (5, Some(b'V')) if kb == b"Value" => val_v = Some(v),
                (3, Some(b'M')) if kb == b"Min" => min_v = Some(v),
                (3, Some(b'M')) if kb == b"Max" => max_v = Some(v),
                (12, Some(b'C')) if kb == b"ContextScope" => scope = v.as_str().unwrap_or(""),
                _ => {}
            }
        }
        let kh = dk_val.or(k_val).and_then(parse_hash_from_value).unwrap_or(0);
        let delta = self.eval_dynamic_value(add_val.or(val_v), ctx, 0.0);
        let lo = min_v.map(|v| self.eval_dynamic_value(Some(v), ctx, -1e18));
        let hi = max_v.map(|v| self.eval_dynamic_value(Some(v), ctx, 1e18));
        if scope == "ContextTaskTemplate"
            || (scope.is_empty()
                && ctx
                    .template_dynamics
                    .as_ref()
                    .is_some_and(|td| td.contains_key(&kh)))
        {
            let cur = self.resolve_hash_value(kh, ctx);
            let mut nxt = cur + delta;
            if let Some(mv) = lo {
                nxt = nxt.max(mv);
            }
            if let Some(mv) = hi {
                nxt = nxt.min(mv);
            }
            let (previous, used_template) =
                if let Some(td) = ctx.template_dynamics.as_mut().map(std::sync::Arc::make_mut) {
                    let previous = td.get(&kh).copied();
                    td.insert(kh, nxt);
                    (previous, true)
                } else {
                    let previous = ctx.local_dynamics.get(&kh).copied();
                    ctx.local_dynamics.insert(kh, nxt);
                    (previous, false)
                };
            self.trace_context_dynamic_write(
                if used_template {
                    "world.exec_set_dynamic_value_by_add_value.template_dynamic"
                } else {
                    "world.exec_set_dynamic_value_by_add_value.local"
                },
                scope,
                kh,
                previous,
                nxt,
            );
        } else {
            let targets = self.dyn_scope_entities(map, ctx);
            self.run_dynamic_targets(map, ctx, kh, crate::vm::ops::dynamic::DynamicWrite::Add { delta, lo, hi }, targets, can_suspend)?;
        }
        Ok(())
    }

    /// Strict callers can detect a failed inner task even when a legacy hook ignored its result.
    pub fn first_task_error(&self) -> Option<&str> {
        self.first_task_error.as_deref()
    }

    pub(in crate::vm) fn missing_reference(
        &mut self,
        kind: &str,
        name: &str,
        ctx: &ExecutionContext,
    ) -> Result<(), String> {
        if !self.strict_unknown_tasks {
            return Ok(());
        }
        Err(self.record_task_error(ctx, &format!("missing {kind} {name:?}")))
    }

    fn record_task_error(&mut self, ctx: &ExecutionContext, error: &str) -> String {
        let modifier = ctx.modifier_uid
            .and_then(|uid| self.modifier_engine.get_modifier(uid))
            .map_or("", |m| m.name.as_str());
        let message = format!(
            "{error} (ability={}, caster={}, owner={}, modifier={}, path={:?})",
            ctx.ability_name, ctx.caster_id, ctx.modifier_owner_id.as_deref().unwrap_or(""),
            modifier, self.task_path,
        );
        self.first_task_error.get_or_insert_with(|| message.clone());
        message
    }

    fn remember_failure(&mut self, ctx: &ExecutionContext, result: &RunResult) {
        if let Err(Stop::Error(error)) = result {
            if self.strict_unknown_tasks && self.first_task_error.is_none() {
                self.record_task_error(ctx, error);
            }
        }
    }

    pub fn execute_task(&mut self, task: &Value, ctx: &mut ExecutionContext) -> Result<(), String> {
        let result = self.run_task(task, ctx, false);
        self.remember_failure(ctx, &result);
        result.map_err(Stop::error)
    }

    fn run_task(&mut self, task: &Value, ctx: &mut ExecutionContext, can_suspend: bool) -> RunResult {
        let Some(map) = task.as_object() else {
            return Ok(());
        };
        let t = if let Some((k, v)) = map.iter().next() {
            let kb = k.as_bytes();
            if kb.len() == 5 && kb == b"$type" {
                v.as_str().unwrap_or("")
            } else {
                map.get("$type").and_then(Value::as_str).unwrap_or("")
            }
        } else {
            ""
        };
        if t.is_empty() {
            return Ok(());
        }
        self.task_count += 1;
        let short_t = t.strip_prefix("RPG.GameCore.").unwrap_or(t);
        if let Some(tag) = crate::vm::ir::TaskOpTag::from_type_str(short_t) {
            use crate::vm::ir::TaskOpTag as T;
            match tag {
                T::SequenceConfig | T::ApplyOperation => {
                    if let Some(Value::Array(list)) = map.get("TaskList") {
                        self.run_tasks(Tasks::Raw(list), ctx, can_suspend, 0)?;
                    }
                    return Ok(());
                }
                T::IncludeTaskListTemplate | T::IncludeGlobalTaskListTemplate => {
                    return self.exec_include_template(map, ctx, can_suspend);
                }
                T::DamageByAttackProperty => {
                    return self.run_damage_task(map, ctx, can_suspend);
                }
                T::PredicateTaskList => {
                    self.sync_views_fast();
                    let mut pred_val: Option<&Value> = None;
                    let mut succ_val: Option<&Value> = None;
                    let mut fail_val: Option<&Value> = None;
                    for (k, v) in map {
                        let kb = k.as_bytes();
                        match (kb.len(), kb.first().copied()) {
                            (9, Some(b'P')) if kb == b"Predicate" => pred_val = Some(v),
                            (15, Some(b'S')) if kb == b"SuccessTaskList" => succ_val = Some(v),
                            (14, Some(b'F')) if kb == b"FailedTaskList" => fail_val = Some(v),
                            _ => {}
                        }
                    }
                    let oracle_check_chance = !self.oracle.enemy_action_delay_deltas.is_empty()
                        || self.oracle.v2_modifier_oracle_enabled
                        || !self.oracle.random_chance_mod_oracle.borrow().is_empty();
                    let is_random_chance = pred_val
                        .and_then(|p| p.get("$type"))
                        .and_then(Value::as_str)
                        == Some("RPG.GameCore.ByRandomChance");
                    let passed = if self.free_run_rng_seed.is_some() {
                        self.check_condition(pred_val, ctx, can_suspend, || ConditionConsumer::Branch(std::sync::Arc::new(task.clone())))?
                    } else if oracle_check_chance && is_random_chance {
                        self.eval_predicate_task_list_chance(pred_val, succ_val, fail_val, ctx)?
                    } else {
                        eval_predicate(self, pred_val, ctx)?
                    };
                    return self.run_predicate_branch(task, passed, ctx, can_suspend);
                }
                T::SetDynamicValue => {
                    self.sync_views_fast();
                    let mut dk_val: Option<&Value> = None;
                    let mut k_val: Option<&Value> = None;
                    let mut val_v: Option<&Value> = None;
                    let mut rv_val: Option<&Value> = None;
                    for (k, v) in map {
                        let kb = k.as_bytes();
                        match (kb.len(), kb.first().copied()) {
                            (10, Some(b'D')) if kb == b"DynamicKey" => dk_val = Some(v),
                            (3, Some(b'K')) if kb == b"Key" => k_val = Some(v),
                            (5, Some(b'V')) if kb == b"Value" => val_v = Some(v),
                            (10, Some(b'R')) if kb == b"ResetValue" => rv_val = Some(v),
                            _ => {}
                        }
                    }
                    let kh = dk_val.or(k_val).and_then(parse_hash_from_value).unwrap_or(0);
                    let mut val = self.eval_dynamic_value(val_v.or(rv_val), ctx, 0.0);
                    if val < 0.0 && !self.non_negative_dynamics.is_empty() {
                        if let Some(tid) = self.dyn_scope_entities(map, ctx).into_iter().next() {
                            if self.non_negative_dynamics.contains(&(tid, kh)) {
                                val = 0.0;
                            }
                        }
                    }
                    return self.run_dynamic_scoped(map, ctx, kh, val, can_suspend);
                }
                T::SetDynamicValueByAddValue => {
                    self.sync_views_fast();
                    self.exec_set_dynamic_value_by_add_value(map, ctx, can_suspend)?;
                    return Ok(());
                }
            }
        }
        let stb = short_t.as_bytes();
        // Ultra-hot task fast-path dispatch via (len, first_byte) to avoid linear string compares.
        match (stb.len(), stb.first().copied()) {
            (17, Some(b'P')) if stb == b"PredicateTaskList" => {
                self.sync_views_fast();
                let mut pred_val: Option<&Value> = None;
                let mut succ_val: Option<&Value> = None;
                let mut fail_val: Option<&Value> = None;
                for (k, v) in map {
                    let kb = k.as_bytes();
                    match (kb.len(), kb.first().copied()) {
                        (9, Some(b'P')) if kb == b"Predicate" => pred_val = Some(v),
                        (15, Some(b'S')) if kb == b"SuccessTaskList" => succ_val = Some(v),
                        (14, Some(b'F')) if kb == b"FailedTaskList" => fail_val = Some(v),
                        _ => {}
                    }
                }
                let oracle_check_chance = !self.oracle.enemy_action_delay_deltas.is_empty()
                    || self.oracle.v2_modifier_oracle_enabled
                    || !self.oracle.random_chance_mod_oracle.borrow().is_empty();
                let is_random_chance = oracle_check_chance
                    && pred_val
                        .and_then(|p| p.get("$type"))
                        .and_then(Value::as_str)
                        == Some("RPG.GameCore.ByRandomChance");
                let mut action_delay_override: Option<bool> = None;
                if is_random_chance && !self.oracle.enemy_action_delay_deltas.is_empty() {
                    if let (Some(Value::Array(succ_l)), Some(Value::Array(fail_l))) =
                        (succ_val, fail_val)
                    {
                        if succ_l.len() == 1 && fail_l.len() == 1 {
                            if let (Some(s0), Some(f0)) = (succ_l[0].as_object(), fail_l[0].as_object()) {
                                if s0.get("$type").and_then(Value::as_str) == Some("RPG.GameCore.ModifyActionDelay")
                                    && f0.get("$type").and_then(Value::as_str) == Some("RPG.GameCore.ModifyActionDelay")
                                    && s0.get("AddNormalizedValue").is_some()
                                    && f0.get("AddNormalizedValue").is_some()
                                {
                                    let v_s = self.eval_dynamic_value(s0.get("AddNormalizedValue"), ctx, 0.0);
                                    let v_f = self.eval_dynamic_value(f0.get("AddNormalizedValue"), ctx, 0.0);
                                    if (v_s - v_f).abs() > 1e-6 {
                                        let resolved = s0
                                            .get("TargetType")
                                            .map(|ts| resolve_target_type(self, Some(ts), ctx))
                                            .unwrap_or_default();
                                        let tgt_id = resolved
                                            .into_iter()
                                            .next()
                                            .or_else(|| ctx.param_entity_id.clone())
                                            .or_else(|| ctx.modifier_owner_id.clone())
                                            .unwrap_or_default();
                                        let t_uid = self
                                            .get_entity(&tgt_id)
                                            .map(|e| e.avatar_id as i32)
                                            .unwrap_or(0);
                                        let spd = if t_uid != 0 {
                                            self.calculate_entity_stat(&tgt_id, StatType::Speed, false, None)
                                        } else {
                                            0.0
                                        };
                                        if t_uid != 0 && spd > 0.0 {
                                            let cur_av = self.current_av;
                                            for (d_av, d_uid, d_val, used) in self.oracle.enemy_action_delay_deltas.iter_mut() {
                                                if *used || *d_uid != t_uid || (cur_av - *d_av).abs() > 0.30 {
                                                    continue;
                                                }
                                                let obs_norm = *d_val * spd / 10000.0;
                                                let err_s = (obs_norm - v_s).abs();
                                                let err_f = (obs_norm - v_f).abs();
                                                if err_s.min(err_f) <= 2e-3 {
                                                    *used = true;
                                                    action_delay_override = Some(err_s <= err_f);
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                let passed = if let Some(ov) = action_delay_override {
                    ov
                } else if (self.oracle.v2_modifier_oracle_enabled
                    || !self.oracle.random_chance_mod_oracle.borrow().is_empty())
                    && is_random_chance
                {
                    let mut hint_mods = Vec::new();
                    if let Some(sl) = succ_val {
                        Self::collect_task_modifier_names(sl, &mut hint_mods);
                    }
                    let prev = std::mem::replace(&mut self.pending_chance_hint_mods, hint_mods);
                    let r = eval_predicate(self, pred_val, ctx);
                    self.pending_chance_hint_mods = prev;
                    r?
                } else {
                    eval_predicate(self, pred_val, ctx)?
                };
                let (taken_val, skipped_val) = if passed {
                    (succ_val, fail_val)
                } else {
                    (fail_val, succ_val)
                };
                if !self.oracle.random_config_oracle.borrow().is_empty() {
                    if let (Some(Value::Array(taken)), Some(Value::Array(skipped))) =
                        (taken_val, skipped_val)
                    {
                        if !taken.is_empty() && !skipped.is_empty() {
                            for sk in skipped {
                                let Some(sk_obj) = sk.as_object() else {
                                    continue;
                                };
                                if sk_obj.get("$type").and_then(Value::as_str)
                                    != Some("RPG.GameCore.RandomConfig")
                                {
                                    continue;
                                };
                                let Some(Value::Array(rc_tlist)) = sk_obj.get("TaskList") else {
                                    continue;
                                };
                                let mut matched_idx: Option<usize> = None;
                                for (idx, rc_item) in rc_tlist.iter().enumerate() {
                                    let matches = (taken.len() == 1 && rc_item == &taken[0])
                                        || rc_item
                                            .as_array()
                                            .is_some_and(|arr| arr.as_slice() == taken.as_slice());
                                    if matches {
                                        matched_idx = Some(idx);
                                        break;
                                    }
                                }
                                if let Some(midx) = matched_idx {
                                    self.skip_random_config_oracle(&ctx.caster_id, midx);
                                    break;
                                }
                            }
                        }
                    }
                }
                if let Some(Value::Array(list)) = taken_val {
                    self.execute_tasks(list, ctx)?;
                }
                return Ok(());
            }
            (15, Some(b'S')) if stb == b"SetDynamicValue" => {
                self.sync_views_fast();
                let mut dk_val: Option<&Value> = None;
                let mut k_val: Option<&Value> = None;
                let mut val_v: Option<&Value> = None;
                let mut rv_val: Option<&Value> = None;
                for (k, v) in map {
                    let kb = k.as_bytes();
                    match (kb.len(), kb.first().copied()) {
                        (10, Some(b'D')) if kb == b"DynamicKey" => dk_val = Some(v),
                        (3, Some(b'K')) if kb == b"Key" => k_val = Some(v),
                        (5, Some(b'V')) if kb == b"Value" => val_v = Some(v),
                        (10, Some(b'R')) if kb == b"ResetValue" => rv_val = Some(v),
                        _ => {}
                    }
                }
                let kh = dk_val.or(k_val).and_then(parse_hash_from_value).unwrap_or(0);
                let mut val = self.eval_dynamic_value(val_v.or(rv_val), ctx, 0.0);
                if val < 0.0 && !self.non_negative_dynamics.is_empty() {
                    if let Some(tid) = self.dyn_scope_entities(map, ctx).into_iter().next() {
                        if self.non_negative_dynamics.contains(&(tid, kh)) {
                            val = 0.0;
                        }
                    }
                }
                return self.run_dynamic_scoped(map, ctx, kh, val, can_suspend);
            }
            (25, Some(b'S')) if stb == b"SetDynamicValueByAddValue" => {
                self.sync_views_fast();
                let mut dk_val: Option<&Value> = None;
                let mut k_val: Option<&Value> = None;
                let mut add_val: Option<&Value> = None;
                let mut val_v: Option<&Value> = None;
                let mut min_v: Option<&Value> = None;
                let mut max_v: Option<&Value> = None;
                let mut scope = "";
                for (k, v) in map {
                    let kb = k.as_bytes();
                    match (kb.len(), kb.first().copied()) {
                        (10, Some(b'D')) if kb == b"DynamicKey" => dk_val = Some(v),
                        (3, Some(b'K')) if kb == b"Key" => k_val = Some(v),
                        (8, Some(b'A')) if kb == b"AddValue" => add_val = Some(v),
                        (5, Some(b'V')) if kb == b"Value" => val_v = Some(v),
                        (3, Some(b'M')) if kb == b"Min" => min_v = Some(v),
                        (3, Some(b'M')) if kb == b"Max" => max_v = Some(v),
                        (12, Some(b'C')) if kb == b"ContextScope" => {
                            scope = v.as_str().unwrap_or("")
                        }
                        _ => {}
                    }
                }
                let kh = dk_val.or(k_val).and_then(parse_hash_from_value).unwrap_or(0);
                let delta = self.eval_dynamic_value(add_val.or(val_v), ctx, 0.0);
                let lo = min_v.map(|v| self.eval_dynamic_value(Some(v), ctx, -1e18));
                let hi = max_v.map(|v| self.eval_dynamic_value(Some(v), ctx, 1e18));
                if scope == "ContextTaskTemplate"
                    || (scope.is_empty()
                        && ctx
                            .template_dynamics
                            .as_ref()
                            .is_some_and(|td| td.contains_key(&kh)))
                {
                    let cur = self.resolve_hash_value(kh, ctx);
                    let mut nxt = cur + delta;
                    if let Some(mv) = lo {
                        nxt = nxt.max(mv);
                    }
                    if let Some(mv) = hi {
                        nxt = nxt.min(mv);
                    }
                    let (previous, used_template) = if let Some(td) =
                        ctx.template_dynamics.as_mut().map(std::sync::Arc::make_mut)
                    {
                        let previous = td.get(&kh).copied();
                        td.insert(kh, nxt);
                        (previous, true)
                    } else {
                        let previous = ctx.local_dynamics.get(&kh).copied();
                        ctx.local_dynamics.insert(kh, nxt);
                        (previous, false)
                    };
                    self.trace_context_dynamic_write(
                        if used_template {
                            "world.execute_task.add_value_context.template_dynamic"
                        } else {
                            "world.execute_task.add_value_context.local"
                        },
                        scope,
                        kh,
                        previous,
                        nxt,
                    );
                } else {
                    let targets = self.dyn_scope_entities(map, ctx);
                    self.run_dynamic_targets(map, ctx, kh, crate::vm::ops::dynamic::DynamicWrite::Add { delta, lo, hi }, targets, can_suspend)?;
                }
                return Ok(());
            }
            (14, Some(b'S')) if stb == b"SequenceConfig" => {
                if let Some(Value::Array(list)) = map.get("TaskList") {
                    self.execute_tasks(list, ctx)?;
                }
                return Ok(());
            }
            (14, Some(b'A')) if stb == b"ApplyOperation" => {
                if let Some(Value::Array(list)) = map.get("TaskList") {
                    self.execute_tasks(list, ctx)?;
                }
                return Ok(());
            }
            (23, Some(b'I')) if stb == b"IncludeTaskListTemplate" => {
                return self.exec_include_template(map, ctx, can_suspend);
            }
            (29, Some(b'I')) if stb == b"IncludeGlobalTaskListTemplate" => {
                return self.exec_include_template(map, ctx, can_suspend);
            }
            (22, Some(b'D')) if stb == b"DamageByAttackProperty" => {
                return self.run_damage_task(map, ctx, can_suspend);
            }
            _ => {}
        }

        match short_t {
            // ==================== Control Flow ====================
            "SequenceConfig" | "ApplyOperation" => {
                if let Some(Value::Array(list)) = map.get("TaskList") {
                    self.execute_tasks(list, ctx)?;
                }
            }
            // TaskConfig is the empty base task. A wrapper's child must still execute:
            // MakeSuccess normalizes gameplay failure, not VM errors or pending draws.
            "TaskConfig" if map.keys().all(|key| matches!(key.as_str(), "$type" | "TaskEnabled")) => {}
            "MakeSuccess" => {
                let child = map.get("Task").filter(|v| v["$type"].is_string())
                    .ok_or_else(|| self.record_task_error(ctx, "MakeSuccess requires a child task"))?;
                return self.run_task(child, ctx, can_suspend);
            }
            "PerformDelayExecute" => {
                if let Some(Value::Array(tasks)) = map.get("PerformTaskList").or_else(|| map.get("TaskList")) {
                    if let Some(spec) = map.get("TargetType") {
                        self.sync_views_fast();
                        let targets = self.task_targets(Some(spec), ctx, can_suspend, || {
                            TargetConsumer::Loop(std::sync::Arc::from(tasks.as_slice()))
                        })?;
                        self.execute_loop_target_list(tasks, ctx, targets, can_suspend)?;
                    } else {
                        self.run_tasks(Tasks::Raw(tasks), ctx, can_suspend, 0)?;
                    }
                }
            }
            "RandomConfig" => {
                if self.free_run_rng_seed.is_some() {
                    let Some(index) = self.pick_random_config(task, ctx, can_suspend)? else {
                        return Err(Stop::pause(task, ctx));
                    };
                    return self.execute_random_branch(task, index, ctx, can_suspend);
                }
                if let Some(Value::Array(tlist)) = map.get("TaskList") {
                    if !tlist.is_empty() {
                        let mut best_idx = 0usize;
                        let mut picked_branch: Option<usize> = None;
                        if self.oracle.aha_active
                            && ctx.caster_id == self.oracle.aha_be_name
                            && ctx.ability_name.starts_with("BattleEventAbility_Elation_00_Skill41")
                            && self.oracle.aha_bounce_cursor < self.oracle.aha_bounces.len()
                        {
                            let item = self.oracle.aha_bounces[self.oracle.aha_bounce_cursor].clone();
                            let br = if item.0 == "light" { 0usize } else { 1usize };
                            if br < tlist.len() {
                                self.oracle.aha_bounce_cursor += 1;
                                *self.oracle.aha_current_bounce.borrow_mut() = Some(item);
                                picked_branch = Some(br);
                            }
                        }
                        if picked_branch.is_none() {
                            picked_branch = self.pick_random_config_oracle(&ctx.caster_id, tlist.len());
                        }
                        if picked_branch.is_none() {
                            picked_branch = self.pick_v2_random_config_branch(ctx, tlist);
                        }
                        if let Some(oracle_idx) = picked_branch {
                            best_idx = oracle_idx;
                        } else if let Some(Value::Array(odds)) = map.get("OddsList") {
                            let n = odds.len().min(tlist.len());
                            let mut best_w = 0.0_f64;
                            for i in 0..n {
                                let w = self.eval_dynamic_value(Some(&odds[i]), ctx, 0.0);
                                if w > best_w {
                                    best_w = w;
                                    best_idx = i;
                                }
                            }
                        }
                        match &tlist[best_idx] {
                            Value::Object(_) => self.execute_task(&tlist[best_idx], ctx)?,
                            Value::Array(arr) => self.execute_tasks(arr, ctx)?,
                            _ => {}
                        }
                    }
                }
            }
            "PredicateTaskList" => {
                self.sync_views_fast();
                let pred_val = map.get("Predicate");
                let succ_val = map.get("SuccessTaskList");
                let fail_val = map.get("FailedTaskList");
                let is_random_chance = pred_val
                    .and_then(|p| p.get("$type"))
                    .and_then(Value::as_str)
                    == Some("RPG.GameCore.ByRandomChance");
                let mut action_delay_override: Option<bool> = None;
                if is_random_chance && !self.oracle.enemy_action_delay_deltas.is_empty() {
                    if let (Some(Value::Array(succ_l)), Some(Value::Array(fail_l))) =
                        (succ_val, fail_val)
                    {
                        if succ_l.len() == 1 && fail_l.len() == 1 {
                            if let (Some(s0), Some(f0)) = (succ_l[0].as_object(), fail_l[0].as_object()) {
                                if s0.get("$type").and_then(Value::as_str) == Some("RPG.GameCore.ModifyActionDelay")
                                    && f0.get("$type").and_then(Value::as_str) == Some("RPG.GameCore.ModifyActionDelay")
                                    && s0.get("AddNormalizedValue").is_some()
                                    && f0.get("AddNormalizedValue").is_some()
                                {
                                    let v_s = self.eval_dynamic_value(s0.get("AddNormalizedValue"), ctx, 0.0);
                                    let v_f = self.eval_dynamic_value(f0.get("AddNormalizedValue"), ctx, 0.0);
                                    if (v_s - v_f).abs() > 1e-6 {
                                        let resolved = s0
                                            .get("TargetType")
                                            .map(|ts| resolve_target_type(self, Some(ts), ctx))
                                            .unwrap_or_default();
                                        let tgt_id = resolved
                                            .into_iter()
                                            .next()
                                            .or_else(|| ctx.param_entity_id.clone())
                                            .or_else(|| ctx.modifier_owner_id.clone())
                                            .unwrap_or_default();
                                        let t_uid = self
                                            .get_entity(&tgt_id)
                                            .map(|e| e.avatar_id as i32)
                                            .unwrap_or(0);
                                        let spd = if t_uid != 0 {
                                            self.calculate_entity_stat(&tgt_id, StatType::Speed, false, None)
                                        } else {
                                            0.0
                                        };
                                        if t_uid != 0 && spd > 0.0 {
                                            let cur_av = self.current_av;
                                            for (d_av, d_uid, d_val, used) in self.oracle.enemy_action_delay_deltas.iter_mut() {
                                                if *used || *d_uid != t_uid || (cur_av - *d_av).abs() > 0.30 {
                                                    continue;
                                                }
                                                let obs_norm = *d_val * spd / 10000.0;
                                                let err_s = (obs_norm - v_s).abs();
                                                let err_f = (obs_norm - v_f).abs();
                                                if err_s.min(err_f) <= 2e-3 {
                                                    *used = true;
                                                    action_delay_override = Some(err_s <= err_f);
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                let passed = if let Some(ov) = action_delay_override {
                    ov
                } else if (self.oracle.v2_modifier_oracle_enabled
                    || !self.oracle.random_chance_mod_oracle.borrow().is_empty())
                    && is_random_chance
                {
                    let mut hint_mods = Vec::new();
                    if let Some(sl) = succ_val {
                        Self::collect_task_modifier_names(sl, &mut hint_mods);
                    }
                    let prev = std::mem::replace(&mut self.pending_chance_hint_mods, hint_mods);
                    let r = eval_predicate(self, pred_val, ctx);
                    self.pending_chance_hint_mods = prev;
                    r?
                } else {
                    eval_predicate(self, pred_val, ctx)?
                };
                let (taken_val, skipped_val) = if passed {
                    (succ_val, fail_val)
                } else {
                    (fail_val, succ_val)
                };
                if let (Some(Value::Array(taken)), Some(Value::Array(skipped))) =
                    (taken_val, skipped_val)
                {
                    if !taken.is_empty() && !skipped.is_empty() {
                        for sk in skipped {
                            let Some(sk_obj) = sk.as_object() else {
                                continue;
                            };
                            if sk_obj.get("$type").and_then(Value::as_str)
                                != Some("RPG.GameCore.RandomConfig")
                            {
                                continue;
                            }
                            let Some(Value::Array(rc_tlist)) = sk_obj.get("TaskList") else {
                                continue;
                            };
                            let mut matched_idx: Option<usize> = None;
                            for (idx, rc_item) in rc_tlist.iter().enumerate() {
                                let matches = (taken.len() == 1 && rc_item == &taken[0])
                                    || rc_item
                                        .as_array()
                                        .is_some_and(|arr| arr.as_slice() == taken.as_slice());
                                if matches {
                                    matched_idx = Some(idx);
                                    break;
                                }
                            }
                            if let Some(midx) = matched_idx {
                                self.skip_random_config_oracle(&ctx.caster_id, midx);
                                break;
                            }
                        }
                    }
                }
                if let Some(Value::Array(list)) = taken_val {
                    self.execute_tasks(list, ctx)?;
                }
            }
            "SwitchCase" => {
                self.sync_views_fast();
                if let Some(Value::Array(cases)) = map.get("TaskList") {
                    self.run_switch_cases(cases, ctx, can_suspend, None)?;
                }
            }
            "SwitchCaseByDynamicValue" => {
                let val = if let Some(sw) = map.get("Switch").or_else(|| map.get("DynamicValue")) {
                    self.eval_dynamic_value(Some(sw), ctx, 0.0)
                } else if let Some(dk) = map.get("DynamicKey").and_then(parse_hash_from_value) {
                    self.resolve_hash_value(dk, ctx)
                } else {
                    0.0
                };
                let cmp_type = map
                    .get("CompareType")
                    .and_then(Value::as_str)
                    .unwrap_or("Equal");
                let mut matched = false;
                let cases = map
                    .get("CaseTaskList")
                    .or_else(|| map.get("CaseList"))
                    .or_else(|| map.get("Cases"));
                if let Some(Value::Array(cases)) = cases {
                    for c in cases {
                        if let Some(cm) = c.as_object() {
                            let cv = self.eval_dynamic_value(
                                cm.get("Case").or_else(|| cm.get("Value")),
                                ctx,
                                f64::NAN,
                            );
                            let case_cmp = cm
                                .get("CompareType")
                                .and_then(Value::as_str)
                                .unwrap_or(cmp_type);
                            if !cv.is_nan() && compare_values(val, cv, case_cmp)? {
                                if let Some(Value::Array(tl)) = cm.get("TaskList") {
                                    self.run_tasks(Tasks::Raw(tl), ctx, can_suspend, 0)?;
                                }
                                matched = true;
                                break;
                            }
                        }
                    }
                }
                if !matched {
                    if let Some(Value::Array(def_tl)) = map.get("DefaultTaskList") {
                        self.run_tasks(Tasks::Raw(def_tl), ctx, can_suspend, 0)?;
                    }
                }
            }
            "SwitchCaseByTeammateCount" => {
                self.sync_views_fast();
                let caster_is_enemy = self
                    .get_entity(&ctx.caster_id)
                    .is_some_and(|e| e.is_enemy);
                let count = self
                    .entities
                    .iter()
                    .filter(|e| {
                        e.is_enemy == caster_is_enemy
                            && (e.current_hp > 0.0 || e.is_infinite_hp)
                            && !e.is_stage_controller
                            && !e.is_battle_event
                            && !e.is_countdown
                    })
                    .count() as f64;
                let cmp_type = map
                    .get("CompareType")
                    .and_then(Value::as_str)
                    .unwrap_or("Equal");
                let mut matched = false;
                let cases = map
                    .get("CaseTaskList")
                    .or_else(|| map.get("CaseList"))
                    .or_else(|| map.get("Cases"));
                if let Some(Value::Array(cases)) = cases {
                    for c in cases {
                        if let Some(cm) = c.as_object() {
                            let cv = self.eval_dynamic_value(
                                cm.get("Case")
                                    .or_else(|| cm.get("Count"))
                                    .or_else(|| cm.get("Value")),
                                ctx,
                                f64::NAN,
                            );
                            let case_cmp = cm
                                .get("CompareType")
                                .and_then(Value::as_str)
                                .unwrap_or(cmp_type);
                            if !cv.is_nan() && compare_values(count, cv, case_cmp)? {
                                if let Some(Value::Array(tl)) = cm.get("TaskList") {
                                    self.run_tasks(Tasks::Raw(tl), ctx, can_suspend, 0)?;
                                }
                                matched = true;
                                break;
                            }
                        }
                    }
                }
                if !matched {
                    if let Some(Value::Array(def_tl)) = map.get("DefaultTaskList") {
                        self.run_tasks(Tasks::Raw(def_tl), ctx, can_suspend, 0)?;
                    }
                }
            }
            "SwitchCaseByAttackDamageType" => {
                let raw_elem = ctx
                    .damage_meta
                    .as_ref()
                    .and_then(|m| m.get("Element"))
                    .cloned()
                    .unwrap_or_else(|| {
                        self.get_entity(&ctx.caster_id)
                            .map(|e| e.element.clone())
                            .unwrap_or_default()
                    });
                let norm_cur = normalize_element(&raw_elem);
                let mut matched = false;
                let cases = map
                    .get("CaseTaskList")
                    .or_else(|| map.get("CaseList"))
                    .or_else(|| map.get("Cases"));
                if let Some(Value::Array(cases)) = cases {
                    for c in cases {
                        if let Some(cm) = c.as_object() {
                            let case_dt = cm
                                .get("DamageType")
                                .or_else(|| cm.get("Case"))
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            if !case_dt.is_empty() && normalize_element(case_dt) == norm_cur {
                                if let Some(Value::Array(tl)) = cm.get("TaskList") {
                                    self.run_tasks(Tasks::Raw(tl), ctx, can_suspend, 0)?;
                                }
                                matched = true;
                                break;
                            }
                        }
                    }
                }
                if !matched {
                    if let Some(Value::Array(def_tl)) = map.get("DefaultTaskList") {
                        self.run_tasks(Tasks::Raw(def_tl), ctx, can_suspend, 0)?;
                    }
                }
            }
            "LoopExecuteTaskList"
            | "LoopExecuteTaskListWithInterval" => {
                let count = self
                    .eval_dynamic_value(
                        map.get("MaxLoopCount")
                            .or_else(|| map.get("LoopCount"))
                            .or_else(|| map.get("Count")),
                        ctx,
                        1.0,
                    )
                    .round_ties_even()
                    .max(0.0) as usize;
                if let Some(Value::Array(tl)) = map.get("TaskList") {
                    self.run_loop(tl, None, count.min(256), ctx, can_suspend)?;
                }
            }
            "ConditionLoopExecuteTaskList"
            | "ConditionLoopExecuteTaskListWithInterval" => {
                let max_iter = self
                    .eval_dynamic_value(map.get("MaxLoopCount"), ctx, 64.0)
                    .round_ties_even()
                    .clamp(1.0, 256.0) as usize;
                if let Some(Value::Array(tl)) = map.get("TaskList") {
                    self.run_loop(tl, Some(&task["Predicate"]), max_iter, ctx, can_suspend)?;
                }
            }
            "Retarget" | "RetargetPerSequence" | "GLOABNLLLEL" => self.run_visit(task, ctx, targets::Visit::Each, can_suspend)?,
            "RetargetList" => self.run_visit(task, ctx, targets::Visit::List, can_suspend)?,
            "LoopTargetList" => {
                self.sync_views_fast();
                let body = task["TaskList"].as_array().map(Vec::as_slice).unwrap_or_default();
                let targets = if let Some(tt_spec) = map.get("TargetType") {
                    self.task_targets(Some(tt_spec), ctx, can_suspend, || TargetConsumer::Loop(std::sync::Arc::from(body)))?
                } else if !ctx.template_param_targets.is_empty() {
                    ctx.template_param_targets.clone()
                } else {
                    ctx.ability_target_ids.clone()
                };
                if !body.is_empty() {
                    self.execute_loop_target_list(body, ctx, targets, can_suspend)?;
                }
            }
            "Remodifier" => self.exec_arm_remodifier(map, ctx)?,
            "FireProjectile" if ctx.in_target_sequence && map.contains_key("TargetType") => {
                let body = task["OnProjectileHit"].as_array().ok_or_else(|| "missing sequence projectile hit list".to_owned())?;
                let targets = self.task_targets(map.get("TargetType"), ctx, can_suspend, || {
                    TargetConsumer::Projectile(std::sync::Arc::from(body.as_slice()))
                })?;
                self.execute_retarget_tasks(body, ctx, targets, None, can_suspend)?;
            }
            "FireProjectile"
            | "NewFireProjectile"
            | "FireMultiProjectile"
            | "FireMultiProjectiles"
            | "FireWaveProjectile" => {
                let hits = std::iter::once(map).chain(
                    map.get("ProjectileOnHitList").and_then(Value::as_array)
                        .into_iter().flatten().filter_map(Value::as_object),
                );
                let mut callbacks = hits
                    .flat_map(|hit| [hit.get("OnProjectileHit"), hit.get("OnHit")])
                    .chain([map.get("OnProjectileLifetimeFinish")])
                    .flatten()
                    .filter_map(Value::as_array);
                while let Some(tasks) = callbacks.next() {
                    let mut result = self.run_tasks(Tasks::Raw(tasks), ctx, can_suspend, 0);
                    if let Err(Stop::Paused(p)) = &mut result {
                        for rest in callbacks {
                            p.push_tasks(Tasks::Raw(rest), 0);
                        }
                        return result;
                    }
                    result?;
                }
            }
            "TriggerParallelAbility" | "TriggerAbility" => {
                return self.run_trigger(task, ctx, short_t == "TriggerParallelAbility", can_suspend);
            }

            // ==================== Dynamic Value Ops ====================
            "DefineDynamicValue"
            | "SetDynamicValue"
            | "SetDynamicValueInRange" => {
                self.sync_views_fast();
                let kh = map
                    .get("DynamicKey")
                    .or_else(|| map.get("Key"))
                    .and_then(parse_hash_from_value)
                    .unwrap_or(0);
                let mut val = self.eval_dynamic_value(
                    map.get("Value").or_else(|| map.get("ResetValue")),
                    ctx,
                    0.0,
                );
                if t == "RPG.GameCore.SetDynamicValueInRange" {
                    let lo = self.eval_dynamic_value(map.get("Min"), ctx, -1e18);
                    let hi = self.eval_dynamic_value(map.get("Max"), ctx, 1e18);
                    val = val.clamp(lo, hi);
                } else if t == "RPG.GameCore.SetDynamicValue" && val < 0.0 {
                    if let Some(tid) = self.dyn_scope_entities(map, ctx).into_iter().next() {
                        if self.non_negative_dynamics.contains(&(tid, kh)) {
                            val = 0.0;
                        }
                    }
                }
                self.run_dynamic_scoped(map, ctx, kh, val, can_suspend)?;
            }
            "SetDynamicValueByAddValue" => self.exec_arm_set_dynamic_value_by_add_value(map, ctx, can_suspend)?,
            "SetDynamicValueByCountOfBaseType" => self.exec_arm_set_dynamic_value_by_count_of_base_type(map, ctx)?,
            "SetDynamicValueByProperty" | "SetDynamicValueByHPRatio" => self.exec_arm_set_dynamic_value_by_property(t, map, ctx)?,
            "SetDynamicValueByModifierValue" => self.exec_arm_set_dynamic_value_by_modifier_value(map, ctx)?,
            "SetDynamicValueByDelayCumulate" => {
                let kh = map
                    .get("DynamicKey")
                    .and_then(parse_hash_from_value)
                    .unwrap_or(0);
                self.write_dynamic_scoped(map, ctx, kh, self.current_av)?;
            }
            "SetDynamicValueByBPChange" => {
                let kh = map
                    .get("DynamicKey")
                    .or_else(|| map.get("Key"))
                    .and_then(parse_hash_from_value)
                    .unwrap_or(0);
                let val = match map.get("ValueType").and_then(Value::as_str) {
                    Some("AbsDelta") => ctx.change_value.abs(),
                    Some("UnclampedDelta") | Some("RawDelta") => ctx.change_raw_delta,
                    _ => ctx.change_value,
                };
                self.write_dynamic_scoped(map, ctx, kh, val)?;
            }
            "SetDynamicValueByCurrentBP" => {
                let kh = map
                    .get("DynamicKey")
                    .and_then(parse_hash_from_value)
                    .unwrap_or(0);
                let val = match map.get("ValueType").and_then(Value::as_str) {
                    Some("Dirty") => {
                        (self.sp.dirty_sp.saturating_add(self.modifier_engine.total_boost_point_dirty())) as f64
                    }
                    _ => self.sp.current_sp as f64,
                };
                self.write_dynamic_scoped(map, ctx, kh, val)?;
            }
            "SetDynamicValueByMaxBP" => {
                let kh = map
                    .get("DynamicKey")
                    .and_then(parse_hash_from_value)
                    .unwrap_or(0);
                let val = self.sp.max_sp as f64;
                self.write_dynamic_scoped(map, ctx, kh, val)?;
            }
            "SetDynamicValueByHardLevelProperty" => {
                let kh = map
                    .get("DynamicKey")
                    .and_then(parse_hash_from_value)
                    .unwrap_or(0);
                let prop = map
                    .get("Property")
                    .and_then(Value::as_str)
                    .unwrap_or("HPRatio");
                let val = self.hard_level_ratios.get(prop).copied().unwrap_or(1.0);
                self.write_dynamic_scoped(map, ctx, kh, val)?;
            }
            "SetDynamicValueBySkillProperty" => self.exec_arm_set_dynamic_value_by_skill_property(map, ctx)?,
            "SetDynamicValueBySkillStanceValue" => self.exec_arm_set_dynamic_value_by_skill_stance_value(map, ctx)?,
            "SetDynamicValueByPreCalcStanceDamage" => self.exec_arm_set_dynamic_value_by_pre_calc_stance_damage(map, ctx)?,

            // ==================== Modifier Ops ====================
            "AddModifier" => self.exec_arm_add_modifier(map, ctx, can_suspend)?,
            "DefineHPSharedGroup" => {
                self.sync_views_fast();
                let mains = resolve_target_type(self, map.get("MainTarget"), ctx);
                let subs = resolve_target_type(self, map.get("SubTargets"), ctx);
                if let Some(main_id) = mains.first().cloned() {
                    let can_make_sub_die = map
                        .get("CanMakeSubDie")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    let valid_subs: Vec<String> = subs
                        .into_iter()
                        .filter(|sid| !sid.is_empty() && sid != &main_id)
                        .collect();
                    for sid in &valid_subs {
                        self.hp_shared_groups.insert(sid.clone(), main_id.clone());
                        if !can_make_sub_die {
                            self.hp_shared_no_sub_die.insert(sid.clone());
                        } else {
                            self.hp_shared_no_sub_die.remove(sid);
                        }
                    }
                    for sid in &valid_subs {
                        let mut s_ctx = ExecutionContext::new(sid.clone(), "");
                        s_ctx.param_entity_id = Some(main_id.clone());
                        self.dispatch_event("OnRelationGroupMemberChange", Some(sid), &mut s_ctx)?;
                    }
                    for sid in &valid_subs {
                        let mut m_ctx = ExecutionContext::new(main_id.clone(), "");
                        m_ctx.param_entity_id = Some(sid.clone());
                        self.dispatch_event("OnRelationGroupMemberChange", Some(&main_id), &mut m_ctx)?;
                    }
                    self.sync_hp_shared_subtargets(&main_id);
                }
            }
            "ClearHPSharedGroup" => {
                self.sync_views_fast();
                let mains = resolve_target_type(self, map.get("MainTarget"), ctx);
                if !mains.is_empty() {
                    self.hp_shared_groups.retain(|sid, mid| {
                        let keep = !mains.contains(mid) && !mains.contains(sid);
                        if !keep {
                            self.hp_shared_no_sub_die.remove(sid);
                        }
                        keep
                    });
                }
            }
            "RemoveModifier" => self.exec_arm_remove_modifier(map, ctx)?,
            "RemoveSelfModifier" => {
                if let Some(uid) = ctx.modifier_uid {
                    if let Some(m) = self.modifier_engine.get_modifier(uid) {
                        for (&k, &v) in &m.dynamic_values {
                            ctx.local_dynamics.entry(k).or_insert(v);
                        }
                    }
                    self.destroy_modifier_with_lifecycle(uid)?;
                }
            }
            "SetBpFeature" => self.exec_arm_set_bp_feature(map, ctx)?,
            "RemoveBpFeature" => {
                // Special BP modes are represented by a named feature modifier on
                // the ability owner. Tearing the feature down executes the same
                // modifier lifecycle (OnDestroy, halo cascade) as a normal removal.
                self.sync_views_fast();
                let mod_name = str_val(
                    map.get("ModifierNameOfSpeicalBp")
                        .or_else(|| map.get("ModifierNameOfSpecialBp"))
                        .or_else(|| map.get("ModifierName")),
                );
                if !mod_name.is_empty() {
                    let removed_owner = self
                        .active_bp_features
                        .remove(&mod_name)
                        .map(|(o, _)| o);
                    let targets: Vec<String> = if let Some(tt_spec) = map.get("TargetType") {
                        resolve_target_type(self, Some(tt_spec), ctx)
                    } else {
                        let mut ids = Vec::new();
                        for id in [
                            ctx.modifier_owner_id.as_deref().unwrap_or(""),
                            ctx.caster_id.as_str(),
                        ] {
                            if !id.is_empty() && !ids.iter().any(|x| x == id) {
                                ids.push(id.to_string());
                            }
                        }
                        ids
                    };
                    for tid in targets {
                        let uids: Vec<u64> = self
                            .modifier_engine
                            .get_owner_modifier_uids(&tid, Some(&mod_name));
                        for uid in uids {
                            self.destroy_modifier_with_lifecycle(uid)?;
                        }
                    }
                    if let Some(owner_id) = removed_owner {
                        let extra_uids: Vec<u64> = self
                            .modifier_engine
                            .all_active_uids()
                            .into_iter()
                            .filter(|&uid| {
                                self.modifier_engine.get_modifier(uid).is_some_and(|m| {
                                    m.name == mod_name && m.caster_id == owner_id
                                })
                            })
                            .collect();
                        for uid in extra_uids {
                            self.destroy_modifier_with_lifecycle(uid)?;
                        }
                    }
                }
            }
            "InfectModifier" => {
                self.sync_views_fast();
                let targets = self.task_targets(map.get("TargetType"), ctx, can_suspend, || TargetConsumer::Infect(std::sync::Arc::new(map.clone())))?;
                self.infect_targets(map, ctx, targets)?;
            }
            "StackProperty" | "ModifyProperty" => self.exec_arm_stack_or_modify_property(t, map, ctx)?,
            "SetModifierDynamicValue" => self.exec_arm_set_modifier_dynamic_value(map, ctx)?,
            "HitDamageSplit" => {
                if ctx.damage_data.is_some() && !self.hit_damage_split_stack.is_empty() {
                    let targets = self.task_targets(map.get("SplitTarget"), ctx, can_suspend, || TargetConsumer::Split(std::sync::Arc::new(map.clone())))?;
                    self.apply_damage_split(map, ctx, targets);
                }
            }
            "ModifyDamageData" => self.exec_arm_modify_damage_data(map, ctx)?,
            "ModifyHealData" => {
                if let Some(field) = map.get("Property").and_then(Value::as_str) {
                    let val = self.eval_dynamic_value(map.get("Value"), ctx, 0.0);
                    let target_key = if field == "Healer_HealRatio" {
                        "HealRatioAdded"
                    } else {
                        field
                    };
                    if let Some(hd) = ctx.heal_data.as_mut() {
                        *hd.entry(target_key.to_string()).or_insert(0.0) += val;
                    }
                } else {
                    let mut updates: Vec<(String, f64)> = Vec::new();
                    for (k, v) in map {
                        if k == "$type" || k == "TargetType" {
                            continue;
                        }
                        if v.is_number() || v.is_boolean() || v.is_object() {
                            let val = self.eval_dynamic_value(Some(v), ctx, 0.0);
                            let target_key = if k == "Healer_HealRatio" {
                                "HealRatioAdded".to_string()
                            } else {
                                k.clone()
                            };
                            updates.push((target_key, val));
                        }
                    }
                    if let Some(hd) = ctx.heal_data.as_mut() {
                        for (k, val) in updates {
                            *hd.entry(k).or_insert(0.0) += val;
                        }
                    }
                }
            }

            // ==================== Turn / Resource Ops ====================
            "ModifyActionDelay" => self.exec_arm_modify_action_delay(map, ctx)?,
            "ModifyCurrentSkillDelayCost" => self.exec_arm_modify_current_skill_delay_cost(map, ctx)?,
            "ResetActionDelay" => {
                self.sync_views_fast();
                let targets = resolve_target_type(self, map.get("TargetType"), ctx);
                let ratio = self.eval_dynamic_value(
                    map.get("NormalizedValue").or_else(|| map.get("Value")),
                    ctx,
                    1.0,
                );
                let skip_turn = map
                    .get("SkipTargetTurn")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                for tid in targets {
                    if let Some(e) = self.get_entity_mut(&tid) {
                        e.distance_remaining = (ratio * 10000.0).max(0.0);
                    }
                    // Python `_op_reset_action_delay`：命中当前回合持有者时，
                    // 结束本回合不重置跑道，并在其下一次自然回合跳过主动作。
                    if skip_turn && self.current_turn_entity.as_deref() == Some(tid.as_str()) {
                        self.pending_turn_reset_distance = None;
                        self.pending_turn_set_delay_dist = None;
                        let outside_active_frame = self.scheduler.action_frame_depth == 0;
                        if let Some(e) = self.get_entity_mut(&tid) {
                            if outside_active_frame {
                                e.skip_current_turn = true;
                            }
                            e.skip_reset_dist_on_turn_end = true;
                        }
                    }
                }
            }
            "SetActionDelayNearTarget" => self.exec_arm_set_action_delay_near_target(map, ctx)?,
            "SetupActionDelayLink" | "ForceSyncActionDelayLink" => self.exec_arm_action_delay_link(map, ctx)?,
            "SetControlSkillMapping" => {
                self.sync_views_fast();
                let targets = if let Some(tt_spec) = map.get("TargetType") {
                    resolve_target_type(self, Some(tt_spec), ctx)
                } else {
                    vec![ctx
                        .modifier_owner_id
                        .clone()
                        .unwrap_or_else(|| ctx.caster_id.clone())]
                };
                let ctrl_key = str_val(
                    map.get("ControlSkillType")
                        .or_else(|| map.get("ControlSkillName"))
                        .or_else(|| map.get("ControlSkill"))
                        .or_else(|| map.get("SkillIndex")),
                );
                let target_skill = str_val(
                    map.get("SkillTriggerKey")
                        .or_else(|| map.get("TargetSkillName"))
                        .or_else(|| map.get("SkillName"))
                        .or_else(|| map.get("MappedSkillName")),
                );
                let is_reset = map.get("Reset").and_then(Value::as_bool).unwrap_or(false)
                    || target_skill.is_empty();
                let eff_ctrl = if ctrl_key.is_empty() {
                    "ControlSkill01".to_string()
                } else {
                    ctrl_key
                };
                for tid in targets {
                    if is_reset {
                        self.control_skill_mapping.remove(&(tid, eff_ctrl.clone()));
                    } else {
                        self.control_skill_mapping
                            .insert((tid, eff_ctrl.clone()), target_skill.clone());
                    }
                }
            }
            "ModifySP" => self.exec_arm_modify_sp(map, ctx)?,
            "ModifySPNew" | "ModifySpecialSP" => self.exec_arm_modify_sp_new(t, map, ctx)?,
            "ModifyTeamBoostPoint" | "ModifyBP" => {
                let raw = self
                    .eval_dynamic_value(
                        map.get("ModifyValue")
                            .or_else(|| map.get("AddValue"))
                            .or_else(|| map.get("Value")),
                        ctx,
                        0.0,
                    )
                    .round_ties_even() as i32;
                let mfunc = map
                    .get("ModifyFunction")
                    .and_then(Value::as_str)
                    .unwrap_or("Add");
                let delta = match mfunc {
                    "Sub" | "Minus" => -raw,
                    _ => raw,
                };
                let actual_delta = if delta > 0 {
                    self.sp.generate(delta, &ctx.caster_id, &ctx.ability_name, self.current_av)
                } else if delta < 0 {
                    if self.consume_sp_with_boost(&ctx.caster_id, -delta, &ctx.ability_name) {
                        delta
                    } else {
                        0
                    }
                } else {
                    0
                };
                if delta != 0 {
                    let mut sp_ctx = ExecutionContext::new(ctx.caster_id.clone(), ctx.ability_name.clone());
                    sp_ctx.change_value = actual_delta as f64;
                    sp_ctx.change_raw_delta = delta as f64;
                    let mut result = self.run_event("OnSPChange", Some(&ctx.caster_id), None, &mut sp_ctx, can_suspend);
                    if let Err(Stop::Paused(p)) = &mut result {
                        p.push_bp_change(ctx.caster_id.clone(), actual_delta, delta);
                    } else if result.is_ok() {
                        result = self.run_bp_change(&ctx.caster_id, actual_delta, delta, can_suspend);
                    }
                    if let Err(Stop::Paused(p)) = &mut result {
                        p.push_parent(ctx);
                    }
                    return result;
                }
            }
            "ModifyTeamBoostPointMax" => {
                let mfunc = map
                    .get("ModifyFunction")
                    .and_then(Value::as_str)
                    .unwrap_or("Add");
                let mval = self
                    .eval_dynamic_value(map.get("ModifyValue"), ctx, 0.0)
                    .round_ties_even() as i32;
                let cur_max = self.sp.max_sp;
                let new_max = match mfunc {
                    "Set" => mval,
                    "Sub" | "Minus" => cur_max - mval,
                    _ => cur_max + mval,
                };
                self.sp.set_max_sp(new_max.max(1));
            }
            "ModifyElationPoint" => {
                let delta = self.eval_dynamic_value(
                    map.get("AddValue").or_else(|| map.get("Value")),
                    ctx,
                    0.0,
                );
                self.modify_elation_points(delta, false)?;
            }

            // ==================== Combat Ops ====================
            "DamageByAttackProperty" => {
                return self.run_damage_task(map, ctx, can_suspend);
            }
            "SkillPerformFinish" | "DamagePerformFinish" => {
                // SkipAttackSettlement holds the dying batch; ProcessAttackEnd can
                // still request the attack callbacks while the victims are in limbo.
                let skip = map.get("SkipAttackSettlement").or_else(|| map.get("SkipDeathSettlement"))
                    .and_then(Value::as_bool).unwrap_or(false);
                self.merged_attack_scope_active = skip;
                if skip && map.get("ProcessAttackEnd").and_then(Value::as_bool) != Some(true) {
                    return Ok(());
                }
                let mut result = self.run_attack_hooks(can_suspend, skip);
                if let Err(Stop::Paused(p)) = &mut result {
                    p.push_parent(ctx);
                }
                return result;
            }
            "SummonMonster" => {
                let mut result = self.exec_summon_monster(map, ctx, can_suspend);
                if let Err(Stop::Paused(p)) = &mut result {
                    p.push_parent(ctx);
                }
                return result;
            }
            "ConstructBodyPart" => {
                self.exec_construct_body_part(map, ctx)?;
            }
            "StackBoostPointDirty" => {
                let dirty = self
                    .eval_dynamic_value(map.get("DirtyCount"), ctx, 0.0)
                    .round() as i32;
                if let Some(uid) = ctx.modifier_uid {
                    self.modifier_engine.set_boost_point_dirty(uid, dirty);
                }
            }
            "InfiniteWaveAddCurWaveMaxCount" => {
                let delta = self.eval_dynamic_value(map.get("AddDelta"), ctx, 0.0).round() as i64;
                self.infinite_wave_max_count = (self.infinite_wave_max_count as i64 + delta).max(0) as usize;
            }
            "SetLevelChallengeTurnLimit" => self.set_level_challenge_turn_limit(map, ctx)?,
            "LevelChallengeTurnAcc" => {
                if self.native_challenge && self.challenge_turn_limit.is_none() {
                    return Err(format!("{}: LevelChallengeTurnAcc before SetLevelChallengeTurnLimit", ctx.ability_name).into());
                }
                self.challenge_turns_elapsed += 1;
                if self.native_challenge {
                    self.challenge_turn_waves.push(self.current_wave);
                }
            }
            // Legacy runs never loaded these tasks. Native runs must not lose scoring evidence.
            "CreateBattleTarget" | "SetBattleTargetProgress" | "SetBattleScoringItem"
                if !self.native_challenge => {}
            "RecordEntityFormationIndex" => {
                self.sync_views_fast();
                let targets = resolve_target_type(self, map.get("TargetType"), ctx);
                for tid in targets {
                    let mut fidx: i32 = 0;
                    for e in &self.entities {
                        if !e.is_enemy
                            || e.is_stage_controller
                            || e.is_battle_event
                            || e.is_countdown
                            || e.not_in_formation
                            || self.removed_from_formation.contains(&e.name)
                        {
                            continue;
                        }
                        if e.name == tid {
                            let slot = e
                                .infinite_formation_slot
                                .map(|s| s as i32)
                                .unwrap_or(fidx);
                            if !self.recorded_formation_slots.contains(&slot) {
                                self.recorded_formation_slots.push(slot);
                            }
                            break;
                        }
                        fidx += 1;
                    }
                }
            }
            "ClearRecordEntityFormation" => {
                self.recorded_formation_slots.clear();
                for e in &self.entities {
                    if e.is_enemy && !e.is_stage_controller && !e.is_battle_event && !e.is_countdown && e.current_hp <= 0.0 && !e.in_deathrattle_limbo && !e.vm_limbo_pending {
                        self.removed_from_formation.insert(e.name.clone());
                    }
                }
            }
            "InfiniteWaveNextMonsterId" => {
                let cur = self.infinite_wave_cursor;
                let limit = self.infinite_wave_pool.len().min(self.infinite_wave_max_count);
                let (next_mid, next_eg) = if cur < limit {
                    let (ref bp, eg) = self.infinite_wave_pool[cur];
                    (bp.monster_id as f64, eg as f64)
                } else {
                    (0.0, 0.0)
                };
                let slot = self.recorded_formation_slots.pop().map(|s| s as f64).unwrap_or(-1.0);
                for (key_field, val) in [
                    ("MonsterIDKey", next_mid),
                    ("EliteGroupKey", next_eg),
                    ("MonsterSlotKey", slot),
                ] {
                    let kname = str_val(map.get(key_field));
                    if !kname.is_empty() {
                        let kh = dotnet_hash(&kname);
                        let previous_local = ctx.local_dynamics.insert(kh, val);
                        let previous_entity = self
                            .entity_dynamics
                            .insert((ctx.caster_id.clone(), kh), val);
                        self.trace_context_dynamic_write(
                            "world.execute_task.monster_keys.local",
                            "local_dynamic",
                            kh,
                            previous_local,
                            val,
                        );
                        if self.internal_trace.is_enabled() {
                            self.internal_trace.record(
                                self.current_av,
                                crate::internal_trace::dynamic_write_event(
                                    "world.execute_task.monster_keys.entity",
                                    "entity_dynamic",
                                    Some(ctx.caster_id.clone()),
                                    None,
                                    kh,
                                    previous_entity,
                                    val,
                                    val,
                                ),
                            );
                        }
                    }
                }
            }
            "CreateBattleEvent" => {
                self.exec_create_battle_event(map, ctx)?;
                self.mark_views_dirty();
            }
            "ChangeBattleEventOwner" => {
                self.exec_change_battle_event_owner(map, ctx)?;
                self.mark_views_dirty();
            }
            "CreateServant" => {
                self.exec_create_servant(map, ctx)?;
                self.mark_views_dirty();
            }
            "SetCurrentTurnActionEntity" => {
                self.sync_views_fast();
                let targets = resolve_target_type(self, map.get("TargetType"), ctx);
                if let Some(first) = targets.into_iter().next() {
                    self.override_turn_action_entity_id = Some(first);
                }
            }
            "AttachAvatarChange" => {
                self.exec_attach_avatar_change(map, ctx)?;
                self.mark_views_dirty();
            }
            "DetachAvatarChange" => {
                self.exec_detach_avatar_change(map, ctx)?;
                self.mark_views_dirty();
            }
            "HealHP" => {
                self.exec_heal_hp(map, ctx)?;
            }
            "SetHP" => self.exec_arm_set_hp(map, ctx)?,
            "LoseHP" | "LoseHPByRatio" => self.exec_arm_lose_hp(t, map, ctx)?,

            // ==================== TaskListTemplate Ops ====================
            "IncludeTaskListTemplate"
            | "IncludeGlobalTaskListTemplate" => {
                return self.exec_include_template(map, ctx, can_suspend);
            }
            "TriggerParallelTaskListTemplate" => {
                if let Some(Value::Array(tpls)) = map.get("Templates") {
                    let first_tpl = tpls
                        .first()
                        .and_then(|v| v.as_object().and_then(|m| m.get("Name")).or(Some(v)))
                        .map(|v| str_val(Some(v)))
                        .unwrap_or_default();
                    let mut sub_ctx = self.build_template_sub_ctx(map, ctx, &first_tpl);
                    for tpl_item in tpls {
                        if let Some(tm) = tpl_item.as_object() {
                            let pcount = if tm.get("ParallelCount").is_some() {
                                self.eval_dynamic_value(tm.get("ParallelCount"), &sub_ctx, 1.0)
                                    .round_ties_even()
                                    .clamp(0.0, 64.0) as usize
                            } else {
                                1
                            };
                            for _ in 0..pcount {
                                self.exec_include_template(tm, &mut sub_ctx, false)?;
                            }
                        }
                    }
                }
            }
            "TaskTemplateFetchParamSequence" => {
                let pname = map.get("ParamName").and_then(Value::as_str).unwrap_or("");
                if !pname.is_empty() {
                    if let Some(seq) = ctx
                        .template_param_sequences
                        .as_ref()
                        .and_then(|m| m.get(pname))
                        .cloned()
                    {
                        self.run_tasks(Tasks::Raw(&seq), ctx, can_suspend, 0)?;
                    }
                }
            }
            "ShowBattleCardBuffSelection" => {
                self.exec_show_battle_card_buff_selection(map, ctx)?;
            }
            "EOCFKGFAPHJ" => {
                self.exec_add_common_skill_pool(map, ctx);
            }
            "MOPOKJECALI" => {
                self.exec_remap_control_skill_mapping(map, ctx);
            }
            "DGAOCHGKJKJ" => {
                self.exec_reset_control_skill_mapping(map, ctx);
            }
            "AutoUseUltraSkill" => {
                self.exec_auto_use_ultra_skill(map, ctx);
            }

            // ==================== Extended Dynamic Value Ops ====================
            "SetDynamicValueByVariateType" => self.exec_arm_set_dynamic_value_by_variate_type(map, ctx)?,
            "SetDynamicValueByDamageDataProperty" => {
                let kh = map
                    .get("DynamicKey")
                    .or_else(|| map.get("Key"))
                    .and_then(parse_hash_from_value)
                    .unwrap_or(0);
                let prop = map
                    .get("Property")
                    .and_then(Value::as_str)
                    .unwrap_or("FinalDamage");
                if prop == "IsCrit"
                    && ctx.damage_data.as_ref().is_some_and(|d| d.contains_key("ExpectedCritRate"))
                {
                    return Err(self.expected_crit_gap(ctx).into());
                }
                let val = ctx
                    .damage_data
                    .as_ref()
                    .and_then(|d| d.get(prop))
                    .copied()
                    .unwrap_or(0.0);
                self.write_dynamic_scoped(map, ctx, kh, val)?;
            }
            "SetDynamicValueByHealDataProperty" => {
                let kh = map
                    .get("DynamicKey")
                    .or_else(|| map.get("Key"))
                    .and_then(parse_hash_from_value)
                    .unwrap_or(0);
                let prop = map
                    .get("Property")
                    .and_then(Value::as_str)
                    .unwrap_or("HealValue");
                let val = ctx
                    .heal_data
                    .as_ref()
                    .and_then(|d| d.get(prop))
                    .copied()
                    .unwrap_or(0.0);
                self.write_dynamic_scoped(map, ctx, kh, val)?;
            }
            "SetDynamicValueByCharacterCount" => self.exec_arm_set_dynamic_value_by_character_count(map, ctx)?,
            "SetDynamicValueByCopying" => {
                self.exec_arm_set_dynamic_value_by_copying(map, ctx, can_suspend)?
            }
            "SetDynamicValueByAttackTargetCount" => {
                let kh = map
                    .get("DynamicKey")
                    .or_else(|| map.get("Key"))
                    .and_then(parse_hash_from_value)
                    .unwrap_or(0);
                let cnt = if !ctx.attack_target_ids.is_empty() {
                    ctx.attack_target_ids.len()
                } else {
                    ctx.ability_target_ids.len()
                };
                self.write_dynamic_scoped(map, ctx, kh, cnt as f64)?;
            }
            "SetDynamicValueByChangeValue" => {
                let kh = map
                    .get("DynamicKey")
                    .or_else(|| map.get("Key"))
                    .and_then(parse_hash_from_value)
                    .unwrap_or(0);
                let vtype = map.get("ValueType").and_then(Value::as_str).unwrap_or("");
                let val = match vtype {
                    "ClampedAdd" => ctx.change_clamped_add,
                    "RawDelta" => ctx.change_raw_delta,
                    _ => ctx.change_value,
                };
                self.write_dynamic_scoped(map, ctx, kh, val)?;
            }

            // ==================== Status / HP Lock / Lifecycle Ops ====================
            "DispelStatus" => self.exec_arm_dispel_status(map, ctx)?,
            "LockTargetHP" => {
                self.sync_views_fast();
                let targets = resolve_target_type(self, map.get("TargetType"), ctx);
                let lkey = map
                    .get("LockKey")
                    .and_then(Value::as_str)
                    .unwrap_or("default")
                    .to_string();
                let thresh = self
                    .eval_dynamic_value(map.get("Threshold"), ctx, 1.0)
                    .max(1.0);
                for tid in targets {
                    if let Some(e) = self.get_entity_mut(&tid) {
                        e.locked_hp_thresholds.insert(lkey.clone(), thresh);
                    }
                }
            }
            "LockHP" => {
                self.sync_views_fast();
                let targets = if let Some(tt_spec) = map.get("TargetType") {
                    resolve_target_type(self, Some(tt_spec), ctx)
                } else {
                    vec![ctx
                        .modifier_owner_id
                        .clone()
                        .unwrap_or_else(|| ctx.caster_id.clone())]
                };
                let ratio = self
                    .eval_dynamic_value(map.get("Threshold"), ctx, 0.0)
                    .clamp(0.0, 1.0);
                let lkey = if let Some(uid) = ctx.modifier_uid {
                    format!("__lock_hp_mod_{}", uid)
                } else {
                    "__lock_hp_stage__".to_string()
                };
                for tid in targets {
                    if ratio > 0.0 {
                        let max_hp = self.calculate_entity_stat(&tid, StatType::MaxHpPercent, false, None);
                        let floor = if max_hp > 0.0 {
                            (max_hp * ratio).max(1.0)
                        } else {
                            1.0
                        };
                        if let Some(e) = self.get_entity_mut(&tid) {
                            e.locked_hp_thresholds.insert(lkey.clone(), floor);
                        }
                    } else if let Some(e) = self.get_entity_mut(&tid) {
                        e.locked_hp_thresholds.remove(&lkey);
                    }
                }
            }
            "UnlockTargetHP" => {
                self.sync_views_fast();
                let targets = resolve_target_type(self, map.get("TargetType"), ctx);
                let lkey = map
                    .get("LockKey")
                    .and_then(Value::as_str)
                    .unwrap_or("default");
                for tid in targets {
                    if let Some(e) = self.get_entity_mut(&tid) {
                        e.locked_hp_thresholds.remove(lkey);
                    }
                }
            }
            "EnableNegativeHP" => {
                self.sync_views_fast();
                let targets = if let Some(tt_spec) = map.get("TargetType") {
                    resolve_target_type(self, Some(tt_spec), ctx)
                } else {
                    vec![ctx
                        .modifier_owner_id
                        .clone()
                        .unwrap_or_else(|| ctx.caster_id.clone())]
                };
                for tid in targets {
                    if let Some(e) = self.get_entity_mut(&tid) {
                        e.negative_hp_enabled = true;
                    }
                    if let Some(uid) = ctx.modifier_uid {
                        if let Some(m) = self.modifier_engine.get_modifier_mut_preserving_flags(uid) {
                            m.enabled_negative_hp = true;
                            m.enabled_negative_hp_targets.insert(tid);
                        }
                    }
                }
            }
            "FBCGHKLKHJN" => {
                if map.get("MEPFOEEGBEA").and_then(Value::as_str) == Some("Disable") {
                    self.sync_views_fast();
                    let target_spec = map.get("HILNFHCPEAD").or_else(|| map.get("TargetType"));
                    let mut targets = resolve_target_type(self, target_spec, ctx);
                    if targets.is_empty() {
                        targets.push(
                            ctx.modifier_owner_id
                                .clone()
                                .unwrap_or_else(|| ctx.caster_id.clone()),
                        );
                    }
                    for tid in targets {
                        if let Some(e) = self.get_entity_mut(&tid) {
                            e.locked_hp_thresholds.clear();
                        }
                    }
                }
            }
            "ReinitProperty" => self.exec_arm_reinit_property(map, ctx)?,
            "SetDieImmediately" => {
                self.sync_views_fast();
                let targets = if let Some(tt_spec) = map.get("TargetType") {
                    resolve_target_type(self, Some(tt_spec), ctx)
                } else {
                    vec![ctx
                        .modifier_owner_id
                        .as_deref()
                        .unwrap_or(&ctx.caster_id)
                        .to_string()]
                };
                let enable = map.get("Enable").and_then(Value::as_bool).unwrap_or(true);
                let force_dead = map
                    .get("MakeDyingEntityDeadImmediately")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if enable {
                    for tid in targets {
                        let (in_limbo, pending_dr) = self
                            .get_entity(&tid)
                            .map(|e| (e.in_deathrattle_limbo, e.pending_deathrattle_actions))
                            .unwrap_or((false, 0));
                        if in_limbo {
                            let is_active_dr = self.active_deathrattle_entities.contains(&tid);
                            // While `OnDeathrattle` is still executing, defer finalization so
                            // subsequent tasks (e.g. `TurnInsertAbility` reading `KeepOnDeathrattle`
                            // modifier DynamicValues) still see the intact limbo entity; the end of
                            // `drain_dying_entities` or `complete_deathrattle_action` finalizes it.
                            if is_active_dr || (!force_dead && pending_dr > 0) {
                                if let Some(e) = self.get_entity_mut(&tid) {
                                    e.die_immediately_after_deathrattle = true;
                                }
                            } else {
                                let mut obd_ctx = ExecutionContext::new(&tid, "");
                                obd_ctx.param_entity_id = Some(ctx.caster_id.clone());
                                self.dispatch_event("OnBeforeDying", Some(&tid), &mut obd_ctx)?;
                                self.finalize_limbo_entity(&tid)?;
                            }
                        }
                    }
                }
            }
            "ForceKill" => self.exec_arm_force_kill(map, ctx)?,
            "UseSkillOneMore" => {
                self.sync_views_fast();
                let targets = if let Some(tt_spec) = map.get("TargetType") {
                    resolve_target_type(self, Some(tt_spec), ctx)
                } else if !ctx.caster_id.is_empty() {
                    vec![ctx.caster_id.clone()]
                } else {
                    Vec::new()
                };
                let default_ctrl = match ctx.current_skill_type.as_str() {
                    "Ultra" => "ControlSkill03",
                    "BPSkill" | "Skill" => "ControlSkill02",
                    _ => "ControlSkill01",
                };
                let ctrl_type = map
                    .get("SkillType")
                    .and_then(Value::as_str)
                    .unwrap_or(default_ctrl)
                    .to_string();
                let child_idx = map
                    .get("ChildSkillIndex")
                    .and_then(Value::as_u64)
                    .map(|v| v as usize);
                let refresh = map.get("RefreshActionType").and_then(Value::as_bool).unwrap_or(false);
                for tid in targets {
                    if tid.is_empty() || tid == "__LEVEL__" {
                        continue;
                    }
                    self.pending_use_skill_one_more
                        .entry(tid)
                        .or_default()
                        .push((ctrl_type.clone(), child_idx, refresh));
                    if !self.scheduler.continuous_action_hold() {
                        self.scheduler.acquire_continuous_action_hold();
                    }
                }
            }
            // Client notification and death-animation wait flag, not settlement barriers.
            "KJNHIELIFEK" | "TriggerSkipDeadHandler" => {}
            "LockActionDelayChange" => self.exec_arm_lock_action_delay_change(map, ctx)?,
            "SetDynamicValueByWeaknessCount" => self.exec_arm_set_dynamic_value_by_weakness_count(map, ctx)?,
            "SetDynamicValueByBattleTargetID" => self.exec_arm_set_dynamic_value_by_battle_target_id(map, ctx)?,
            "SetDynamicValueByBattleTargetParam" => self.exec_arm_set_dynamic_value_by_battle_target_param(map, ctx)?,
            "SetVersusBar" => self.exec_arm_set_versus_bar(map, ctx)?,
            "LockVersusBar" => self.exec_arm_lock_versus_bar(map, ctx)?,
            "ModifyVersusBarProperty" => self.exec_arm_modify_versus_bar_property(map, ctx)?,
            "SetDynamicValueByVersusBar" => self.exec_arm_set_dynamic_value_by_versus_bar(map, ctx)?,
            "ChangeMechanismBarValue" => self.exec_arm_change_mechanism_bar_value(map, ctx)?,
            "CharacterLeaveStage" => self.exec_arm_character_leave_stage(map, ctx)?,
            "SetDynamicValueByTotalHPFromMonsterID" => self.exec_arm_set_dynamic_value_by_total_hp_from_monster_id(map, ctx)?,
            "IDNEFFCGFFL" => self.exec_arm_idneffcgffl(map, ctx)?,
            "BDDPLIAEAIN" => self.exec_arm_bddpliaeain(map, ctx)?,
            "ModifyAddModifierBindValue" => self.exec_arm_modify_add_modifier_bind_value(map, ctx)?,
            "BIKKDNAMGMG" => self.exec_arm_bikkdnamgmg(map, ctx)?,
            "GoNextTargetInList" => {}
            "LockTargetActionDelay" => self.exec_arm_lock_target_action_delay(map, ctx)?,
            "TriggerBreak" => self.exec_arm_trigger_break(map, ctx)?,
            "SetDynamicValueByStatusCount" => {
                self.sync_views_fast();
                let kh = map
                    .get("DynamicKey")
                    .and_then(parse_hash_from_value)
                    .unwrap_or(0);
                let read_targets = resolve_target_type(
                    self,
                    map.get("ReadTargetType").or_else(|| map.get("TargetType")),
                    ctx,
                );
                let want_st = map
                    .get("StatusType")
                    .and_then(Value::as_str)
                    .unwrap_or("Debuff");
                let caster_filter: Option<FxHashSet<String>> = map
                    .get("CasterFilter")
                    .map(|cf| resolve_target_type(self, Some(cf), ctx).into_iter().collect());
                let mut cnt = 0.0;
                if let Some(tid) = read_targets.first() {
                    for uid in self.modifier_engine.get_owner_modifier_uids(tid, None) {
                        if let Some(m) = self.modifier_engine.get_modifier(uid) {
                            if !m.destroyed
                                && m.status_type == want_st
                                && caster_filter
                                    .as_ref()
                                    .is_none_or(|cf| cf.contains(&m.caster_id))
                            {
                                cnt += 1.0;
                            }
                        }
                    }
                }
                self.write_dynamic_scoped(map, ctx, kh, cnt)?;
            }
            "SetDynamicValueByStatusResistance" => {
                self.sync_views_fast();
                let kh = map
                    .get("DynamicKey")
                    .and_then(parse_hash_from_value)
                    .unwrap_or(0);
                let read_targets = resolve_target_type(
                    self,
                    map.get("ReadTargetType").or_else(|| map.get("TargetType")),
                    ctx,
                );
                let flag = map
                    .get("Flag")
                    .or_else(|| map.get("BehaviorFlag"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let resistance = if flag.is_empty() {
                    0.0
                } else {
                    read_targets
                        .first()
                        .and_then(|tid| self.get_entity(tid))
                        .and_then(|e| e.debuff_resist.get(flag).copied())
                        .unwrap_or(0.0)
                };
                self.write_dynamic_scoped(map, ctx, kh, resistance)?;
            }
            "SetLevel" => {
                self.sync_views_fast();
                let targets = resolve_target_type(self, map.get("TargetType"), ctx);
                let by_stage = map
                    .get("ByStageLevel")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let explicit = map
                    .get("Level")
                    .map(|v| self.eval_dynamic_value(Some(v), ctx, 0.0))
                    .unwrap_or(0.0);
                if by_stage || explicit > 0.0 {
                    let level = if by_stage {
                        self.stage_level.max(1)
                    } else {
                        explicit.floor() as i32
                    };
                    for tid in targets {
                        if let Some(e) = self.get_entity_mut(&tid) {
                            e.level = level;
                        }
                    }
                    self.mark_entities_dirty();
                }
            }
            "SetDynamicValueByAdsorption" => {
                // Snap floating-point residue near an integer before applying
                // the optional rounding mode. Official uses: SP accumulator
                // (_tmpTeamAddSP) without RoundingType, and Cyrene's extra-SP
                // percentage with RoundingType "Floor".
                let kh = map
                    .get("DynamicKey")
                    .and_then(parse_hash_from_value)
                    .unwrap_or(0);
                let threshold = map
                    .get("AdsorptionConfig")
                    .and_then(|c| c.get("AdsorptionThresh"))
                    .map(|v| self.eval_dynamic_value(Some(v), ctx, 0.0))
                    .unwrap_or(0.0);
                // Official PropertyAdsorptionConfig: FractionalDigit selects the decimal
                // grid 10^-digits; omitted -> default 0 (integer grid). Verified helper
                // RVA 0x1F1D0AE0 scales both the fractional part and threshold by S.
                let fractional_digit = map
                    .get("AdsorptionConfig")
                    .and_then(|c| c.get("FractionalDigit"))
                    .map(|v| self.eval_dynamic_value(Some(v), ctx, 0.0).round() as i32)
                    .unwrap_or(0);
                let input = self.resolve_hash_value(kh, ctx);
                let snapped = crate::vm::verified_dynamic::property_adsorption(
                    input,
                    threshold,
                    fractional_digit,
                )
                    .map_err(|e| format!("SetDynamicValueByAdsorption: {e:?}"))?;
                let rounding = map.get("RoundingType").and_then(Value::as_str);
                let mut val = snapped;
                match rounding.unwrap_or("") {
                    "Floor" => val = val.floor(),
                    "Ceil" => val = val.ceil(),
                    "Round" => val = val.round(),
                    _ => {}
                }
                if self.internal_trace.is_enabled() {
                    let key = ["DynamicKey", "Key"]
                        .iter()
                        .find_map(|name| map.get(*name))
                        .and_then(|v| {
                            v.as_str().map(str::to_string).or_else(|| {
                                v.get("Value").and_then(Value::as_str).map(str::to_string)
                            })
                        });
                    let entity = ctx
                        .modifier_owner_id
                        .clone()
                        .or_else(|| Some(ctx.caster_id.clone()));
                    let rounding_label = rounding
                        .filter(|r| matches!(*r, "Floor" | "Ceil" | "Round"))
                        .map(str::to_string);
                    self.internal_trace.record(
                        self.current_av,
                        crate::internal_trace::InternalEventKind::Adsorption {
                            site: "task.SetDynamicValueByAdsorption".to_string(),
                            entity,
                            key,
                            key_hash: Some(kh),
                            input,
                            threshold,
                            fractional_digits: fractional_digit,
                            snapped,
                            rounding: rounding_label,
                            output: val,
                        },
                    );
                }
                self.write_dynamic_scoped(map, ctx, kh, val)?;
            }
            "SetDynamicValueByTargetToTeamCenterDistance" => {
                // Presentation placement ratio consumed by the battle camera /
                // animation graph. Official ability configs only write this
                // value (DV_PositionOffsetRatio); no VM predicate, formula or
                // task reads it back. The simulator has no world-space team
                // geometry, so model a centered target as ratio 0.
                let kh = map
                    .get("DynamicKey")
                    .and_then(parse_hash_from_value)
                    .unwrap_or(0);
                self.write_dynamic_scoped(map, ctx, kh, 0.0)?;
            }
            "SetDynamicValueByBehaviorFlagCount" => {
                self.sync_views_fast();
                let kh = map
                    .get("DynamicKey")
                    .and_then(parse_hash_from_value)
                    .unwrap_or(0);
                let read_targets = resolve_target_type(
                    self,
                    map.get("ReadTargetType").or_else(|| map.get("TargetType")),
                    ctx,
                );
                let flag = map
                    .get("BehaviorFlag")
                    .or_else(|| map.get("Flag"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let mut cnt = 0.0;
                if !flag.is_empty() {
                    if let Some(tid) = read_targets.first() {
                        for uid in self.modifier_engine.get_owner_modifier_uids(tid, None) {
                            if let Some(m) = self.modifier_engine.get_modifier(uid) {
                                if !m.destroyed && m.behavior_flags.contains(flag) {
                                    cnt += 1.0;
                                }
                            }
                        }
                    }
                }
                self.write_dynamic_scoped(map, ctx, kh, cnt)?;
            }
            "AddRegardAsAttackType" => {
                self.sync_views_fast();
                let mut targets = resolve_target_type(self, map.get("TargetType"), ctx);
                if targets.is_empty() {
                    let fallback = ctx
                        .modifier_owner_id
                        .clone()
                        .unwrap_or_else(|| ctx.caster_id.clone());
                    if !fallback.is_empty() {
                        targets.push(fallback);
                    }
                }
                let orig_t = map
                    .get("OriginalAttackType")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let regard_t = map
                    .get("RegardAttackType")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let uname = map.get("UniqueName").and_then(Value::as_str).unwrap_or("");
                if !orig_t.is_empty() && !regard_t.is_empty() {
                    for tid in targets {
                        if !tid.is_empty() {
                            self.regard_as_attack_types.insert(
                                (tid, orig_t.to_string(), uname.to_string()),
                                regard_t.to_string(),
                            );
                        }
                    }
                }
            }
            "ClearRegardAsAttackType" => {
                self.sync_views_fast();
                let mut targets = resolve_target_type(self, map.get("TargetType"), ctx);
                if targets.is_empty() {
                    let fallback = ctx
                        .modifier_owner_id
                        .clone()
                        .unwrap_or_else(|| ctx.caster_id.clone());
                    if !fallback.is_empty() {
                        targets.push(fallback);
                    }
                }
                let orig_t = map
                    .get("OriginalAttackType")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let uname = map.get("UniqueName").and_then(Value::as_str).unwrap_or("");
                for tid in targets {
                    self.regard_as_attack_types.retain(|k, _| {
                        !(k.0 == tid
                            && (orig_t.is_empty() || k.1 == orig_t)
                            && (uname.is_empty() || k.2 == uname))
                    });
                }
            }
            "AddRegardAsSkillType" => {
                self.sync_views_fast();
                let mut targets = resolve_target_type(self, map.get("TargetType"), ctx);
                if targets.is_empty() {
                    let fallback = ctx
                        .modifier_owner_id
                        .clone()
                        .unwrap_or_else(|| ctx.caster_id.clone());
                    if !fallback.is_empty() {
                        targets.push(fallback);
                    }
                }
                let orig_t = map
                    .get("OriginalSkillType")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let regard_t = map
                    .get("RegardSkillType")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let uname = map.get("UniqueName").and_then(Value::as_str).unwrap_or("");
                if !orig_t.is_empty() && !regard_t.is_empty() {
                    for tid in targets {
                        if !tid.is_empty() {
                            self.regard_as_skill_types.insert(
                                (tid, orig_t.to_string(), uname.to_string()),
                                regard_t.to_string(),
                            );
                        }
                    }
                }
            }
            "ClearRegardAsSkillType" => {
                self.sync_views_fast();
                let mut targets = resolve_target_type(self, map.get("TargetType"), ctx);
                if targets.is_empty() {
                    let fallback = ctx
                        .modifier_owner_id
                        .clone()
                        .unwrap_or_else(|| ctx.caster_id.clone());
                    if !fallback.is_empty() {
                        targets.push(fallback);
                    }
                }
                let orig_t = map
                    .get("OriginalSkillType")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let uname = map.get("UniqueName").and_then(Value::as_str).unwrap_or("");
                for tid in targets {
                    self.regard_as_skill_types.retain(|k, _| {
                        !(k.0 == tid
                            && (orig_t.is_empty() || k.1 == orig_t)
                            && (uname.is_empty() || k.2 == uname))
                    });
                }
            }
            "AddBehaviorFlagForModifier"
            | "RemoveBehaviorFlagForModifier" => self.exec_arm_add_behavior_flag_for_modifier(t, map, ctx)?,

            "SetResilience"
            | "BCOAEFIKBAO"
            | "PEMEHFIAHKI"
            | "WaitParallelTimeStamp"
            | "SetTargetUniqueName"
            | "ReleaseTargetUniqueName"
            | "OwnerEntityAddAbility"
            | "AddStageAbilityByName"
            | "StackWeakness"
            | "ClearWeakness"
            | "StackWeakResistance"
            | "AddWeakByTeamAttackType"
            | "StackStatusResistance"
            | "RemoveShield"
            | "StackShield"
            | "InitShield"
            | "ModifyShield"
            | "ModifyShieldMax"
            | "DamageStance"
            | "ReduceStanceRatio" => {
                self.execute_batch3_task(t, map, ctx)?;
            }

            "SetDynamicValueByRandom" => self.run_random_range(map, ctx, can_suspend)?,
            "RandomSelectInTargetList" => self.run_random_target_index(ctx, can_suspend)?,
            "RandomSelectMonsterIDFromPool" => self.run_monster_pool(map, ctx, can_suspend)?,

            "SetEntityRelationGroup"
            | "RemoveEntityFromRelationGroup"
            | "TriggerModifierCustomEvent"
            | "StackRedStance"
            | "LMJFLOFPDLL"
            | "TriggerCustomString"
            | "GlobalModifyInsertAbilityPriority"
            | "ModifyEntityBoostPoint"
            | "RemoveModifierByBehaviorFlag"
            | "AttachSkillTypeDisable"
            | "HCKGHEOLECJ"
            | "StackCrazyAIBehavior"
            | "DFDELJOIGBJ"
            | "NKLOMENKLHK"
            | "ModifySkillPropertyByName"
            | "ModifySkillPropertyByType"
            | "AddBattleExtraPropertyAddition" => {
                self.execute_batch4_task(t, map, ctx)?;
            }

            "TurnInsertAbility" | "TurnInsertAction" => self.exec_arm_turn_insert(map, ctx, can_suspend)?,
            "AbortInsertAbility" => {
                self.sync_views_fast();
                let ab_name = str_val(map.get("AbilityName"));
                let tgt_spec = map.get("TargetFilter").or_else(|| map.get("TargetType"));
                let targets = tgt_spec.map(|spec| resolve_target_type(self, Some(spec), ctx));
                if !ab_name.is_empty() {
                    self.abort_pending_actions(targets.as_deref(), &ab_name)?;
                }
            }
            "ExitBreakState" | "ResetStance" => {
                self.sync_views_fast();
                let is_exit_break = short_t == "ExitBreakState";
                let forbid_when_empty = map
                    .get("ForbidWhenEmpty")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let targets = resolve_target_type(self, map.get("TargetType"), ctx);
                let in_attack_window = self.in_after_attack || self.attack_scope_depth > 0;
                for tid in targets {
                    let tid_in_cur_attack = self
                        .pending_after_attack
                        .as_ref()
                        .is_some_and(|p| p.target_ids.iter().any(|t| t == &tid))
                        || self.settling_attack_targets.iter().any(|t| t == &tid)
                        || ctx.attack_target_ids.iter().any(|t| t == &tid);
                    let (was_broken, deferred_tdr) = self
                        .get_entity_mut(&tid)
                        .map(|e| {
                            if forbid_when_empty && e.current_toughness <= 0.0 {
                                return (false, None);
                            }
                            let wb = e.is_broken || e.current_toughness <= 0.0;
                            if is_exit_break && !wb {
                                return (false, None);
                            }
                            e.is_broken = false;
                            e.current_toughness = e.max_toughness;
                            e.current_stance_count = e.max_stance_count.max(1);
                            let mut deferred = None;
                            if wb {
                                let eff_tdr = e
                                    .phase_saved_toughness_dmg_reduction
                                    .take()
                                    .unwrap_or(e.toughness_dmg_reduction);
                                if is_exit_break
                                    && in_attack_window
                                    && tid_in_cur_attack
                                    && eff_tdr > 0.0
                                {
                                    e.toughness_dmg_reduction = 0.0;
                                    deferred = Some(eff_tdr);
                                } else {
                                    e.toughness_dmg_reduction = eff_tdr;
                                }
                            }
                            (wb, deferred)
                        })
                        .unwrap_or((false, None));
                    if let Some(eff_tdr) = deferred_tdr {
                        if !self
                            .pending_exit_break_tdr_restore
                            .iter()
                            .any(|(name, _)| name == &tid)
                        {
                            self.pending_exit_break_tdr_restore
                                .push((tid.clone(), eff_tdr));
                        }
                    }
                    if was_broken {
                        let mut br_ctx = ExecutionContext::new(tid.clone(), "");
                        br_ctx.param_entity_id = Some(tid.clone());
                        self.dispatch_event("OnEndBreak", Some(&tid), &mut br_ctx)?;
                        self.dispatch_event("OnListenEndBreak", None, &mut br_ctx)?;
                    }
                }
            }
            "PGFAJJBCMDK" => {}
            "SetStanceCount" => self.exec_arm_set_stance_count(map, ctx)?,
            "SortTargets" => {
                self.sync_views_fast();
                let include_limbo = map
                    .get("IncludeLimbo")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let prev_limbo = self.include_limbo;
                if include_limbo {
                    self.include_limbo = true;
                }
                let mut targets = resolve_target_type(self, map.get("TargetType"), ctx);
                self.include_limbo = prev_limbo;
                if let Some(Value::Object(sc)) = map.get("SortConfig") {
                    let stype = sc.get("$type").and_then(Value::as_str).unwrap_or("");
                    if stype == "RPG.GameCore.SortByModifierDynamicFloat" {
                        let mod_name = sc
                            .get("ModifierName")
                            .and_then(|v| {
                                v.as_str().or_else(|| v.get("Value").and_then(Value::as_str))
                            })
                            .unwrap_or("");
                        let df_hash = sc
                            .get("DynamicFloatKey")
                            .and_then(parse_hash_from_value)
                            .unwrap_or(0);
                        let min_first = sc
                            .get("SortRule")
                            .and_then(Value::as_str)
                            .is_some_and(|s| s == "MinFirst");
                        let get_min = sc
                            .get("ResolveType")
                            .and_then(Value::as_str)
                            .is_some_and(|s| s == "GetMin");
                        targets.retain(|tid| {
                            !self
                                .modifier_engine
                                .owner_modifier_uids_slice(tid, Some(mod_name))
                                .is_empty()
                        });
                        let val_of = |w: &BattleWorld, tid: &str| -> f64 {
                            let uids = w
                                .modifier_engine
                                .owner_modifier_uids_slice(tid, Some(mod_name));
                            let mut acc: Option<f64> = None;
                            for &uid in uids {
                                if let Some(m) = w.modifier_engine.get_modifier(uid) {
                                    let v = m.dynamic_values.get(&df_hash).copied().unwrap_or(0.0);
                                    acc = Some(match acc {
                                        None => v,
                                        Some(prev) => if get_min { prev.min(v) } else { prev.max(v) },
                                    });
                                }
                            }
                            acc.unwrap_or(0.0)
                        };
                        targets.sort_by(|a, b| {
                            let va = val_of(self, a);
                            let vb = val_of(self, b);
                            if min_first {
                                va.total_cmp(&vb)
                            } else {
                                vb.total_cmp(&va)
                            }
                        });
                    }
                }
                if let Some(max_v) = map.get("MaxNumber") {
                    let max_n = self.eval_dynamic_value(Some(max_v), ctx, targets.len() as f64);
                    let cap = max_n.round_ties_even().max(0.0) as usize;
                    targets.truncate(cap);
                }
                if let Some(Value::Array(tasks)) = map.get("TaskList") {
                    for tid in targets {
                        let mut sub_ctx = ctx.clone();
                        sub_ctx.param_entity_id = Some(tid);
                        self.execute_tasks(tasks, &mut sub_ctx)?;
                    }
                }
            }
            "TriggerStanceCountDown" => self.exec_arm_trigger_stance_count_down(map, ctx)?,
            "OOCOGGMJLBN" => {
                // InitSingleBlock (1-to-1 with Python stage_ops.py::_op_init_single_block)
                let val = self
                    .eval_dynamic_value(map.get("MCNPMDPMCKM"), ctx, 0.0)
                    .max(0.0);
                if val > 0.0 {
                    if let Some(muid) = ctx.modifier_uid {
                        let owner_id_opt = self
                            .modifier_engine
                            .get_modifier_mut_preserving_flags(muid)
                            .map(|m| {
                            m.single_block_max = val;
                            m.single_block_cur = val;
                            m.dynamic_values.insert(2124040366, val);
                            m.dynamic_values.insert(-276442507, val);
                            m.owner_id.clone()
                        });
                        if let Some(owner_id) = owner_id_opt {
                            let saved_tdr = if let Some(e) = self.get_entity_mut(&owner_id) {
                                e.barrier_guarded = true;
                                e.toughness_locked = true;
                                if e.monster_phase >= 2 {
                                    let s = e
                                        .phase_saved_toughness_dmg_reduction
                                        .unwrap_or(e.toughness_dmg_reduction);
                                    e.toughness_dmg_reduction = 0.0;
                                    Some(s)
                                } else {
                                    None
                                }
                            } else {
                                None
                            };
                            if let Some(s) = saved_tdr {
                                if let Some(m) = self.modifier_engine.get_modifier_mut_preserving_flags(muid) {
                                    m.saved_toughness_dmg_reduction = Some(s);
                                }
                            }
                            if self.diag.trace_enabled {
                                self.diag.delay_diag.push((
                                    self.current_av,
                                    owner_id,
                                    0.0,
                                    val,
                                    format!("sb_init({val:.1})"),
                                    self.current_turn_entity.clone().unwrap_or_default(),
                                    Vec::new(),
                                ));
                            }
                        }
                    }
                }
            }
            "SetMonsterPhase" => self.exec_arm_set_monster_phase(map, ctx)?,
            "SetEntityActionState" => self.exec_arm_set_entity_action_state(map, ctx)?,
            "AttachEntityDeparted" => {
                self.sync_views_fast();
                let mute_action = map.get("ConfigGroupName").and_then(Value::as_str)
                    == Some("MuteEntityAction");
                let targets = if let Some(tt_spec) = map.get("TargetType") {
                    resolve_target_type(self, Some(tt_spec), ctx)
                } else {
                    vec![ctx
                        .modifier_owner_id
                        .clone()
                        .unwrap_or_else(|| ctx.caster_id.clone())]
                };
                let mut newly_departed = Vec::new();
                for tid in targets {
                    if let Some(e) = self.get_entity_mut(&tid) {
                        if !e.is_departed {
                            if e.distance_remaining < 1e11 {
                                e.saved_distance_before_departed = Some(e.distance_remaining);
                            }
                            newly_departed.push(tid.clone());
                        }
                        e.is_departed = true;
                    }
                    self.ready_queue.retain(|n| n != &tid);
                    self.natural_due_names.remove(&tid);
                    if let Some(uid) = ctx.modifier_uid {
                        if let Some(m) = self.modifier_engine.get_modifier_mut_preserving_flags(uid) {
                            m.attached_departed = true;
                            m.attached_departed_targets.insert(tid);
                        }
                        if mute_action {
                            if let Some(m) = self.modifier_engine.get_modifier_mut(uid) {
                                m.behavior_flags.insert("DisableAction".to_string());
                            }
                        }
                    } else if let Some(e) = self.get_entity_mut(&tid) {
                        e.static_departed = true;
                    }
                }
                if !newly_departed.is_empty() {
                    self.mark_entities_dirty();
                    self.sync_views_fast();
                    for tid in newly_departed {
                        let mut dctx = ExecutionContext::new(&tid, "");
                        dctx.param_entity_id = Some(tid.clone());
                        self.dispatch_event("OnDepartedStart", Some(&tid), &mut dctx)?;
                        self.dispatch_event("OnListenDepartedStart", None, &mut dctx)?;
                    }
                }
            }
            "AttachEntityUnselectable" => {
                self.sync_views_fast();
                let targets = if let Some(tt_spec) = map.get("TargetType") {
                    resolve_target_type(self, Some(tt_spec), ctx)
                } else {
                    vec![ctx
                        .modifier_owner_id
                        .clone()
                        .unwrap_or_else(|| ctx.caster_id.clone())]
                };
                for tid in targets {
                    if let Some(e) = self.get_entity_mut(&tid) {
                        e.is_unselectable = true;
                    }
                    if let Some(uid) = ctx.modifier_uid {
                        if let Some(m) = self.modifier_engine.get_modifier_mut_preserving_flags(uid) {
                            m.attached_unselectable = true;
                            m.attached_unselectable_targets.insert(tid);
                        }
                    } else if let Some(e) = self.get_entity_mut(&tid) {
                        e.static_unselectable = true;
                    }
                }
            }
            "RemoveEntityFromTeamFormation"
            | "AddEntityToTeamFormation" => {
                self.sync_views_fast();
                let remove = map.get("$type").and_then(Value::as_str) == Some("RPG.GameCore.RemoveEntityFromTeamFormation");
                let fallback_spec = serde_json::json!({
                    "Alias": if ctx.modifier_owner_id.is_some() { "ModifierOwnerEntity" } else { "Caster" }
                });
                let targets = resolve_target_type(
                    self,
                    Some(map.get("TargetType").unwrap_or(&fallback_spec)),
                    ctx,
                );
                for tid in targets {
                    if remove {
                        if let Some(e) = self.get_entity_mut(&tid) {
                            e.not_in_formation = true;
                            e.is_unselectable = true;
                            e.formation_index = None;
                        }
                    } else {
                        let has_other_unsel = self
                            .modifier_engine
                            .get_owner_modifier_uids(&tid, None)
                            .into_iter()
                            .any(|uid| {
                                self.modifier_engine
                                    .get_modifier(uid)
                                    .is_some_and(|m| !m.destroyed && m.attached_unselectable)
                            });
                        if let Some(e) = self.get_entity_mut(&tid) {
                            e.not_in_formation = false;
                            if !has_other_unsel && !e.static_unselectable && !e.is_stage_controller {
                                e.is_unselectable = false;
                            }
                        }
                    }
                }
            }
            "SetCharacterFormation" => {
                let ftype = map.get("Type").and_then(Value::as_str).unwrap_or("");
                let is_active = map.get("IsActive").and_then(Value::as_bool);
                if !matches!(ftype, "Anchor" | "Follow" | "Fixed")
                    && is_active != Some(false)
                    && map.get("TeamFormationIndex").is_some_and(|v| !v.is_null())
                {
                    self.sync_views_fast();
                    let fidx = self
                        .eval_dynamic_value(map.get("TeamFormationIndex"), ctx, 0.0)
                        .round_ties_even() as i32;
                    let targets = resolve_target_type(self, map.get("TargetType"), ctx);
                    for tid in targets {
                        let has_other_unsel = self
                            .modifier_engine
                            .get_owner_modifier_uids(&tid, None)
                            .into_iter()
                            .any(|uid| {
                                self.modifier_engine
                                    .get_modifier(uid)
                                    .is_some_and(|m| !m.destroyed && m.attached_unselectable)
                            });
                        if let Some(e) = self.get_entity_mut(&tid) {
                            e.not_in_formation = false;
                            e.formation_index = Some(fidx);
                            if !has_other_unsel && !e.static_unselectable && !e.is_stage_controller {
                                e.is_unselectable = false;
                            }
                        }
                    }
                }
            }
            "SetTargetTeamLocation" => {
                let loc = map.get("Location").and_then(Value::as_str).unwrap_or("");
                if matches!(
                    loc,
                    "KeepOnFirst" | "First" | "KeepOnLast" | "Last" | "BeforeCaster" | "AfterCaster"
                ) {
                    self.sync_views_fast();
                    let targets = resolve_target_type(self, map.get("TargetType"), ctx);
                    let custom_caster = map
                        .get("CustomCaster")
                        .and_then(|spec| resolve_target_type(self, Some(spec), ctx).into_iter().next())
                        .unwrap_or_else(|| ctx.caster_id.clone());
                    let mut changed = false;
                    for tid in targets {
                        let Some(cur_idx) = self.entities.iter().position(|e| e.name == tid) else {
                            continue;
                        };
                        let is_enemy = self.entities[cur_idx].is_enemy;
                        if self.entities[cur_idx].is_battle_event
                            || self.entities[cur_idx].is_countdown
                        {
                            continue;
                        }
                        let ent = self.entities.remove(cur_idx);
                        let insert_idx = match loc {
                            "KeepOnFirst" | "First" => self
                                .entities
                                .iter()
                                .position(|e| {
                                    e.is_enemy == is_enemy && !e.is_battle_event && !e.is_countdown
                                })
                                .unwrap_or(self.entities.len()),
                            "KeepOnLast" | "Last" => self
                                .entities
                                .iter()
                                .rposition(|e| {
                                    e.is_enemy == is_enemy && !e.is_battle_event && !e.is_countdown
                                })
                                .map(|i| i + 1)
                                .unwrap_or(self.entities.len()),
                            "BeforeCaster" => self
                                .entities
                                .iter()
                                .position(|e| e.name == custom_caster && e.is_enemy == is_enemy)
                                .unwrap_or(cur_idx.min(self.entities.len())),
                            "AfterCaster" => self
                                .entities
                                .iter()
                                .position(|e| e.name == custom_caster && e.is_enemy == is_enemy)
                                .map(|i| i + 1)
                                .unwrap_or(cur_idx.min(self.entities.len())),
                            _ => cur_idx.min(self.entities.len()),
                        };
                        self.entities.insert(insert_idx, ent);
                        changed = true;
                    }
                    if changed {
                        self.views_dirty_mask = u64::MAX;
                        self.views_entity_epoch = self.views_entity_epoch.wrapping_add(1);
                        self.sync_views_fast();
                    }
                }
            }
            "StackCustomUnselectable" => self.exec_arm_stack_custom_unselectable(map, ctx)?,
            "SetActionDelay" => self.exec_arm_set_action_delay(map, ctx)?,

            // ==================== Obfuscated V2 Ops (Elation / Invasion) ====================
            "DIHCJLDIMNA" => {
                self.sync_views_fast();
                let kh = map
                    .get("FHLJGDGMMHK")
                    .and_then(parse_hash_from_value)
                    .unwrap_or(0);
                let owner = ctx
                    .modifier_owner_id
                    .as_deref()
                    .unwrap_or(&ctx.caster_id);
                let qtype = map.get("PICEOEEKCIN").and_then(Value::as_str);
                let val = self.elation_points_for_query(owner, qtype);
                let mut write_spec = serde_json::Map::new();
                if let Some(sc) = map.get("AMEKHLANFKP") {
                    write_spec.insert("ContextScope".to_string(), sc.clone());
                }
                if let Some(tt) = map.get("HILNFHCPEAD") {
                    write_spec.insert("TargetType".to_string(), tt.clone());
                }
                self.write_dynamic_scoped(&write_spec, ctx, kh, val)?;
            }
            "JDOLDFECMPL" => {
                let val = self.eval_dynamic_value(map.get("AJHHCOHFIFA"), ctx, 0.0);
                let mode = map.get("FKCKKFALPBK").and_then(Value::as_str).unwrap_or("");
                match mode {
                    "DADCFBHGLOH" => self.modify_elation_points(val, true)?,
                    "NOKLNMBGACJ" => self.modify_elation_points(-val, false)?,
                    _ => self.modify_elation_points(val, false)?,
                }
            }
            "IJJGPIPMNAE" => {
                let idx = self
                    .eval_dynamic_value(map.get("DKJFDABPLCO"), ctx, 0.0)
                    .round_ties_even()
                    .max(0.0) as usize;
                let val = self.invasion_monster_params.get(idx).copied().unwrap_or(0.0);
                let kh = map
                    .get("FHLJGDGMMHK")
                    .and_then(parse_hash_from_value)
                    .unwrap_or(0);
                if let Some(uid) = ctx.modifier_uid {
                    let previous = self
                        .modifier_engine
                        .get_modifier(uid)
                        .and_then(|m| m.dynamic_values.get(&kh).copied());
                    if let Some(m) = self.modifier_engine.get_modifier_mut_preserving_flags(uid) {
                        m.dynamic_values.insert(kh, val);
                    }
                    if self.internal_trace.is_enabled() {
                        self.internal_trace.record(
                            self.current_av,
                            crate::internal_trace::dynamic_write_event(
                                "world.execute_task.modifier_dynamic_direct",
                                "modifier_dynamic",
                                None,
                                Some(uid),
                                kh,
                                previous,
                                val,
                                val,
                            ),
                        );
                    }
                }
                if let Some(olp) = map.get("OLPAJJAEEHH") {
                    self.sync_views_fast();
                    for tid in resolve_target_type(self, Some(olp), ctx) {
                        let previous = self.entity_dynamics.insert((tid.clone(), kh), val);
                        self.trace_direct_entity_dynamic_write(
                            "world.execute_task.dynamic_direct_entity",
                            &tid,
                            kh,
                            previous,
                            val,
                        );
                    }
                }
            }
            "HGHNFLIFOGP" | "LMKKFPJBAFD" => {}
            "ELLFLJKDCAE" => {
                self.sync_views_fast();
                let mut pre_ev_ctx = ExecutionContext::new(ctx.caster_id.clone(), ctx.ability_name.clone());
                pre_ev_ctx.param_entity_id = Some(ctx.caster_id.clone());
                self.dispatch_event("OnListenBeforeElationTimeStart", None, &mut pre_ev_ctx)?;
                self.sync_views_fast();
                let raw_targets = resolve_target_type(self, map.get("HILNFHCPEAD"), ctx);
                let excl_flags: Vec<String> = map
                    .get("HMOBDKGBECE")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .filter(|s| !s.is_empty())
                            .collect()
                    })
                    .unwrap_or_default();

                let mut candidates: Vec<PendingElationUnit> = Vec::new();
                for (idx, tid) in raw_targets.into_iter().enumerate() {
                    if tid.is_empty() || tid == "__LEVEL__" {
                        continue;
                    }
                    let Some(ent) = self.get_entity(&tid) else {
                        continue;
                    };
                    if ent.current_hp <= 0.0 && !ent.is_infinite_hp {
                        continue;
                    }
                    if ent.avatar_change_target_id.is_some() && !ent.is_enemy {
                        continue;
                    }
                    if !excl_flags.is_empty()
                        && excl_flags
                            .iter()
                            .any(|f| self.modifier_engine.has_behavior_flag(&tid, f, None))
                    {
                        continue;
                    }
                    let Some(sk_list) = self.entity_elation_skills.get(&tid) else {
                        continue;
                    };
                    let mut chosen_sk: Option<&ElationSkillSpec> = None;
                    let mut first_elation_sk: Option<&ElationSkillSpec> = None;
                    for sk in sk_list {
                        let is_removed = ent
                            .removed_skill_tags
                            .get(&sk.sk_name)
                            .is_some_and(|tags| tags.contains(&(8, 1)));
                        if is_removed {
                            continue;
                        }
                        if first_elation_sk.is_none() {
                            first_elation_sk = Some(sk);
                        }
                        let has_dyn = ent
                            .skill_tags
                            .get(&sk.sk_name)
                            .is_some_and(|tags| tags.contains(&(8, 1)));
                        if has_dyn || sk.has_static_8_1 {
                            chosen_sk = Some(sk);
                            break;
                        }
                    }
                    let Some(sk) = chosen_sk.or(first_elation_sk) else {
                        continue;
                    };
                    if sk.entry_ability.is_empty() {
                        continue;
                    }
                    candidates.push(PendingElationUnit {
                        tid,
                        sk_name: sk.sk_name.clone(),
                        entry_ab: sk.entry_ability.clone(),
                        skill_id: sk.skill_id,
                        sp_base: sk.sp_base,
                        attack_type: sk.attack_type.clone(),
                        prio: sk.priority,
                        orig_idx: idx,
                        target_type: sk.target_type.clone(),
                    });
                }
                candidates.sort_by_key(|u| (u.prio, u.orig_idx));
                let ov_pt = self.eval_dynamic_value(map.get("CKLLHFKPACB"), ctx, -1.0);
                let custom_tag = if let Some(Value::Object(tm)) = map.get("GEIGNKLEOBD") {
                    if tm.get("Custom").and_then(Value::as_bool).unwrap_or(false) {
                        let k = tm.get("Key").and_then(Value::as_str).unwrap_or("");
                        ctx.custom_strings.get(k).cloned().unwrap_or_default()
                    } else {
                        str_val(map.get("GEIGNKLEOBD"))
                    }
                } else {
                    str_val(map.get("GEIGNKLEOBD"))
                };

                self.in_elation_time = true;
                self.elation_time_override_points = if ov_pt > 0.0 { ov_pt } else { 0.0 };
                self.elation_time_custom_tag = custom_tag.clone();
                self.elation_time_units = candidates.iter().map(|u| u.tid.clone()).collect();
                let p_strs = if !custom_tag.is_empty() && custom_tag != "-1" {
                    vec![custom_tag]
                } else {
                    Vec::new()
                };
                let mut ev_ctx = ExecutionContext::new(ctx.caster_id.clone(), ctx.ability_name.clone());
                ev_ctx.param_entity_id = Some(ctx.caster_id.clone());
                ev_ctx.param_strings = p_strs.clone();
                self.dispatch_event("OnListenElationTimeStart", None, &mut ev_ctx)?;
                self.enqueue_elation_start(ctx.caster_id.clone(), p_strs, candidates)?;
            }
            "NMBCOGABNMC" => {
                self.sync_views_fast();
                let targets = resolve_target_type(self, map.get("HILNFHCPEAD"), ctx);
                let tid = targets
                    .into_iter()
                    .next()
                    .or_else(|| ctx.param_entity_id.clone())
                    .or_else(|| ctx.modifier_owner_id.clone())
                    .unwrap_or_else(|| ctx.caster_id.clone());
                let base_val = self.eval_dynamic_value(map.get("IHOPFAFJPHF"), ctx, 0.0).max(0.0);
                let prev_pending = self.pending_elation_echo_add;
                self.pending_elation_echo_add = Some(PendingElationEchoAdd {
                    base: base_val,
                    mult: 1.0,
                    bonus: 0.0,
                    flag: false,
                });
                if !tid.is_empty() {
                    let mut ev_ctx = ExecutionContext::new(tid.clone(), ctx.ability_name.clone());
                    ev_ctx.param_entity_id = Some(tid.clone());
                    ev_ctx.change_value = base_val;
                    let res = self
                        .dispatch_event("OnBeforeElationEchoPointBuffAdd", Some(&tid), &mut ev_ctx)
                        .and_then(|_| {
                            self.dispatch_event(
                                "OnListenBeforeElationEchoPointBuffAdd",
                                None,
                                &mut ev_ctx,
                            )
                        });
                    if let Err(e) = res {
                        self.pending_elation_echo_add = prev_pending;
                        return Err(e.into());
                    }
                }
                let pending = self.pending_elation_echo_add.unwrap_or(PendingElationEchoAdd {
                    base: base_val,
                    mult: 1.0,
                    bonus: 0.0,
                    flag: false,
                });
                self.pending_elation_echo_add = prev_pending;
                let mut final_val = (pending.base * pending.mult + pending.bonus).max(0.0);
                if !tid.is_empty() {
                    if let Some(max_cap) = self.get_entity(&tid).and_then(|e| e.elation_echo_point_max) {
                        let cur_echo = self.entity_property(&tid, "ElationEchoPoint");
                        final_val = final_val.min(max_cap - cur_echo).max(0.0);
                    }
                }
                let kh = map
                    .get("FHLJGDGMMHK")
                    .and_then(parse_hash_from_value)
                    .unwrap_or_else(|| dotnet_hash("_FinalAddValue"));
                let (previous, used_template) = if let Some(td) = ctx
                    .template_dynamics
                    .as_mut()
                    .map(std::sync::Arc::make_mut)
                {
                    let previous = td.get(&kh).copied();
                    td.insert(kh, final_val);
                    (previous, true)
                } else {
                    let previous = ctx.local_dynamics.get(&kh).copied();
                    ctx.local_dynamics.insert(kh, final_val);
                    (previous, false)
                };
                self.trace_context_dynamic_write(
                    if used_template {
                        "world.execute_task.elation_echo_final.template_dynamic"
                    } else {
                        "world.execute_task.elation_echo_final.local"
                    },
                    if used_template {
                        "ContextTaskTemplate"
                    } else {
                        "local_dynamic"
                    },
                    kh,
                    previous,
                    final_val,
                );
            }
            "DKHNKLPFEJN" => {
                if let Some(mut pending) = self.pending_elation_echo_add {
                    if let Some(fl) = map.get("MFIBFJPLCOG").and_then(Value::as_bool) {
                        pending.flag = fl;
                    }
                    if let Some(m_v) = map.get("EIMIIHEDKFM") {
                        pending.bonus += self.eval_dynamic_value(Some(m_v), ctx, 0.0);
                    }
                    if let Some(b_v) = map.get("PPBNKKKIIIN") {
                        pending.bonus += self.eval_dynamic_value(Some(b_v), ctx, 0.0);
                    }
                    self.pending_elation_echo_add = Some(pending);
                }
            }
            "GDBOEBBNHLP" => {
                let raw_amt = self.eval_dynamic_value(map.get("AHCBJENOJHJ"), ctx, 0.0);
                let amt = raw_amt.max(0.0);
                if amt > 0.0 {
                    self.sync_views_fast();
                    let mut targets = resolve_target_type(self, map.get("HILNFHCPEAD"), ctx);
                    if targets.is_empty() {
                        targets.push(
                            ctx.modifier_owner_id
                                .clone()
                                .unwrap_or_else(|| ctx.caster_id.clone()),
                        );
                    }
                    let target_mname = map.get("EMFAHIBNJMP").and_then(Value::as_str).unwrap_or("");
                    let echo_hash = dotnet_hash("ElationEchoPoint");
                    for tid in targets {
                        let mut remaining = amt;
                        let mut taken_total = 0.0;
                        let uids = self.modifier_engine.get_owner_modifier_uids(&tid, None);
                        for uid in uids {
                            let (matches_mod, cur_m, has_prop) = {
                                let Some(m) = self.modifier_engine.get_modifier(uid) else {
                                    continue;
                                };
                                if m.destroyed {
                                    continue;
                                }
                                let ok = if !target_mname.is_empty() {
                                    m.name == target_mname
                                } else {
                                    m.behavior_flags.iter().any(|f| f == "ElationEchoPoint")
                                };
                                let cur = m
                                    .dynamic_values
                                    .get(&echo_hash)
                                    .copied()
                                    .or_else(|| m.properties.get("ElationEchoPoint").copied())
                                    .unwrap_or(0.0);
                                let hp = m.properties.contains_key("ElationEchoPoint");
                                (ok, cur, hp)
                            };
                            if !matches_mod || cur_m <= 0.0 {
                                continue;
                            }
                            let take = cur_m.min(remaining);
                            let new_m = (cur_m - take).max(0.0);
                            remaining -= take;
                            taken_total += take;
                            if let Some(m) = self.modifier_engine.get_modifier_mut_preserving_flags(uid) {
                                m.dynamic_values.insert(echo_hash, new_m);
                            }
                            self.check_dynamic_value_changes(None, Some(uid), echo_hash, cur_m, new_m)?;
                            let need_prop_sync = has_prop
                                && self
                                    .modifier_engine
                                    .get_modifier(uid)
                                    .map(|m| {
                                        !m.destroyed
                                            && (m
                                                .properties
                                                .get("ElationEchoPoint")
                                                .copied()
                                                .unwrap_or(0.0)
                                                - new_m)
                                                .abs()
                                                > 1e-9
                                    })
                                    .unwrap_or(false);
                            if need_prop_sync {
                                self.modifier_engine
                                    .stack_property(uid, "ElationEchoPoint", new_m, false, true);
                                self.modifier_engine.invalidate_stat_cache(&tid);
                                self.check_property_changes(Some(&tid))?;
                            }
                            if new_m <= 1e-9
                                && self
                                    .modifier_engine
                                    .get_modifier(uid)
                                    .map(|m| !m.destroyed)
                                    .unwrap_or(false)
                            {
                                self.destroy_modifier_with_lifecycle(uid)?;
                            }
                            if remaining <= 1e-9 {
                                break;
                            }
                        }
                        if taken_total > 0.0 {
                            let mut ev_ctx =
                                ExecutionContext::new(tid.clone(), ctx.ability_name.clone());
                            ev_ctx.param_entity_id = Some(tid.clone());
                            ev_ctx.change_value = taken_total;
                            self.dispatch_event(
                                "OnListenElationEchoPointBuffRemove",
                                None,
                                &mut ev_ctx,
                            )?;
                        }
                    }
                }
            }
            "GBNPHKMEIHA" => {
                self.sync_views_fast();
                let kh = map
                    .get("FHLJGDGMMHK")
                    .and_then(parse_hash_from_value)
                    .unwrap_or(0);
                let scope = map.get("AMEKHLANFKP").and_then(Value::as_str).unwrap_or("");
                let src_type = map.get("FODBMMCKAEN").and_then(Value::as_str).unwrap_or("");
                let val = if src_type == "OriginalCurrentValue" {
                    self.pending_elation_echo_add
                        .map(|p| p.base)
                        .unwrap_or(self.elation_points)
                } else {
                    self.elation_points
                };
                if scope == "ContextAbility" || scope == "ContextTaskTemplate" {
                    let (previous, used_template) = if let Some(td) = ctx
                        .template_dynamics
                        .as_mut()
                        .map(std::sync::Arc::make_mut)
                    {
                        let previous = td.get(&kh).copied();
                        td.insert(kh, val);
                        (previous, true)
                    } else {
                        let previous = ctx.local_dynamics.get(&kh).copied();
                        ctx.local_dynamics.insert(kh, val);
                        (previous, false)
                    };
                    self.trace_context_dynamic_write(
                        if used_template {
                            "world.execute_task.elation_echo_value.template_dynamic"
                        } else {
                            "world.execute_task.elation_echo_value.local"
                        },
                        scope,
                        kh,
                        previous,
                        val,
                    );
                } else {
                    let targets = if map.contains_key("HILNFHCPEAD") {
                        resolve_target_type(self, map.get("HILNFHCPEAD"), ctx)
                    } else {
                        vec![ctx.caster_id.clone()]
                    };
                    for tid in targets {
                        self.set_entity_dynamic_and_notify(&tid, kh, val)?;
                    }
                }
            }
            "SetDynamicValueByElationTimeSkillCount" => {
                let kh = map
                    .get("DynamicKey")
                    .or_else(|| map.get("Key"))
                    .and_then(parse_hash_from_value)
                    .unwrap_or(0);
                let cnt = self.elation_time_units.len() as f64;
                self.write_dynamic_scoped(map, ctx, kh, cnt)?;
            }
            "EGAIKBNEPOG" => {
                self.sync_views_fast();
                let targets = if map.contains_key("TargetType") || map.contains_key("HILNFHCPEAD") {
                    resolve_target_type(
                        self,
                        map.get("TargetType").or_else(|| map.get("HILNFHCPEAD")),
                        ctx,
                    )
                } else {
                    vec![ctx
                        .modifier_owner_id
                        .clone()
                        .unwrap_or_else(|| ctx.caster_id.clone())]
                };
                let sk_key = map.get("CIDCEJCGOGB").and_then(Value::as_str).unwrap_or("").to_string();
                let pairs: Vec<(i32, i32)> = map
                    .get("DCLGGMAEMAO")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|tg| tg.as_object())
                            .map(|tm| {
                                (
                                    tm.get("EnumIndex").and_then(Value::as_i64).unwrap_or(0) as i32,
                                    tm.get("Value").and_then(Value::as_i64).unwrap_or(0) as i32,
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                for tid in targets {
                    if tid.is_empty() || tid == "__LEVEL__" {
                        continue;
                    }
                    if let Some(ent) = self.get_entity_mut(&tid) {
                        let tag_vec = ent.skill_tags.entry(sk_key.clone()).or_default();
                        for &pair in &pairs {
                            if !tag_vec.contains(&pair) {
                                tag_vec.push(pair);
                            }
                        }
                        if let Some(rem_vec) = ent.removed_skill_tags.get_mut(&sk_key) {
                            rem_vec.retain(|p| !pairs.contains(p));
                        }
                        self.mark_views_dirty();
                    }
                }
            }
            "DANFCLODJNK" => {
                self.sync_views_fast();
                let targets = if map.contains_key("TargetType") || map.contains_key("HILNFHCPEAD") {
                    resolve_target_type(
                        self,
                        map.get("TargetType").or_else(|| map.get("HILNFHCPEAD")),
                        ctx,
                    )
                } else {
                    vec![ctx
                        .modifier_owner_id
                        .clone()
                        .unwrap_or_else(|| ctx.caster_id.clone())]
                };
                let sk_key = map.get("CIDCEJCGOGB").and_then(Value::as_str).unwrap_or("").to_string();
                let pairs: Vec<(i32, i32)> = map
                    .get("DCLGGMAEMAO")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|tg| tg.as_object())
                            .map(|tm| {
                                (
                                    tm.get("EnumIndex").and_then(Value::as_i64).unwrap_or(0) as i32,
                                    tm.get("Value").and_then(Value::as_i64).unwrap_or(0) as i32,
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                for tid in targets {
                    if tid.is_empty() || tid == "__LEVEL__" {
                        continue;
                    }
                    if let Some(ent) = self.get_entity_mut(&tid) {
                        if let Some(tag_vec) = ent.skill_tags.get_mut(&sk_key) {
                            tag_vec.retain(|p| !pairs.contains(p));
                        }
                        let rem_vec = ent.removed_skill_tags.entry(sk_key.clone()).or_default();
                        for &pair in &pairs {
                            if !rem_vec.contains(&pair) {
                                rem_vec.push(pair);
                            }
                        }
                        self.mark_views_dirty();
                    }
                }
            }

            "SetModifierValue" | "SetModifierValueByBehaviorFlag" => {
                self.exec_arm_set_modifier_value(map, ctx, short_t == "SetModifierValueByBehaviorFlag")?;
            }
            "LAJIKDENEOO" => {
                self.sync_views_fast();
                let targets = if map.contains_key("HILNFHCPEAD") {
                    resolve_target_type(self, map.get("HILNFHCPEAD"), ctx)
                } else {
                    vec![ctx.caster_id.clone()]
                };
                let kname = str_val(map.get("FHLJGDGMMHK"));
                if !kname.is_empty() {
                    let kh = dotnet_hash(&kname);
                    let delta = self.eval_dynamic_value(map.get("AJHHCOHFIFA"), ctx, 0.0);
                    let op = map
                        .get("FKCKKFALPBK")
                        .and_then(Value::as_str)
                        .unwrap_or("Add");
                    for tid in targets {
                        if tid.is_empty() {
                            continue;
                        }
                        let cur = self
                            .entity_dynamics
                            .get(&(tid.clone(), kh))
                            .copied()
                            .unwrap_or(0.0);
                        let mut new_val = match op {
                            "Set" => delta.max(0.0),
                            "Sub" | "Minus" => (cur - delta).max(0.0),
                            _ => (cur + delta).max(0.0),
                        };
                        if (new_val - cur).abs() > 1e-12 {
                            let prev_ov = self.pending_energy_point_change_override.take();
                            let mut pre_ctx = ExecutionContext::new(&tid, &ctx.ability_name);
                            pre_ctx.param_strings.push(kname.clone());
                            pre_ctx.current_skill_type = ctx.current_skill_type.clone();
                            pre_ctx.current_attack_type = ctx.current_attack_type.clone();
                            pre_ctx.change_value = new_val;
                            pre_ctx.change_value2 = new_val - cur;
                            let pre_res = self.dispatch_event(
                                "OnBeforeEnergyPointChange",
                                Some(&tid),
                                &mut pre_ctx,
                            );
                            let ov = self.pending_energy_point_change_override.take();
                            self.pending_energy_point_change_override = prev_ov;
                            pre_res?;
                            if let Some(ov_delta) = ov {
                                new_val = (cur + ov_delta).max(0.0);
                            }
                        }
                        if (new_val - cur).abs() > 1e-12 {
                            let previous = self
                                .entity_dynamics
                                .insert((tid.clone(), kh), new_val);
                            self.trace_direct_entity_dynamic_write(
                                "world.execute_task.energy_point_change_direct_entity",
                                &tid,
                                kh,
                                previous,
                                new_val,
                            );
                            let mut ev_ctx = ExecutionContext::new(&tid, &ctx.ability_name);
                            ev_ctx.param_strings.push(kname.clone());
                            ev_ctx.change_value = new_val;
                            ev_ctx.change_value2 = new_val - cur;
                            self.dispatch_event("OnEnergyPointChange", Some(&tid), &mut ev_ctx)?;
                            self.check_dynamic_value_changes(Some(&tid), None, kh, cur, new_val)?;
                        }
                    }
                }
            }
            "JBELCFCEKAN" => {
                let v = self.eval_dynamic_value(map.get("GHHGMAGFHLG"), ctx, 0.0);
                self.pending_energy_point_change_override = Some(v);
            }
            "DefineDynamicString" | "SetDynamicString" => {
                let key = str_val(map.get("DynamicKey").or_else(|| map.get("Key")));
                if !key.is_empty() {
                    let val_spec = map.get("Value").or_else(|| map.get("ResetValue"));
                    let val = if let Some(Value::Object(vo)) = val_spec {
                        if vo.get("Custom").and_then(Value::as_bool).unwrap_or(false) {
                            let ck = str_val(vo.get("Key"));
                            ctx.custom_strings.get(&ck).cloned().unwrap_or_default()
                        } else {
                            str_val(val_spec)
                        }
                    } else {
                        str_val(val_spec)
                    };
                    ctx.custom_strings.insert(key.clone(), val.clone());
                    if let Some(uid) = ctx.modifier_uid {
                        if let Some(m) = self.modifier_engine.by_uid.get_mut(&uid) {
                            m.custom_strings.insert(key, val);
                        }
                    }
                }
            }
            "CMFFNNENPNL" => {
                self.sync_views_fast();
                let targets = resolve_target_type(self, map.get("HILNFHCPEAD"), ctx);
                let bind_key = str_val(map.get("HDHCKOKMAGF"));
                let is_remove = map
                    .get("ICADPILMFPK")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if is_remove {
                    let fake_skill_key = str_val(map.get("OFLNJBCADMN"));
                    for tid in targets {
                        let mut removed_keys = Vec::new();
                        if let Some(list) = self.bound_assist_skills.get_mut(&tid) {
                            for s in list.iter() {
                                if bind_key.is_empty() || s.bind_key == bind_key {
                                    removed_keys.push(s.fake_skill_key.clone());
                                }
                            }
                            if bind_key.is_empty() {
                                list.clear();
                            } else {
                                list.retain(|s| s.bind_key != bind_key);
                            }
                            if list.is_empty() {
                                self.bound_assist_skills.remove(&tid);
                            }
                        }
                        if !fake_skill_key.is_empty() && !removed_keys.contains(&fake_skill_key) {
                            removed_keys.push(fake_skill_key.clone());
                        }
                        for fk in removed_keys {
                            if !fk.is_empty() {
                                self.common_skills.remove(&(tid.clone(), fk));
                            }
                        }
                    }
                } else {
                    let provider_id = resolve_target_type(self, map.get("KBFPDJJLDFA"), ctx)
                        .into_iter()
                        .next()
                        .unwrap_or_else(|| ctx.caster_id.clone());
                    let fake_skill_key = str_val(map.get("OFLNJBCADMN"));
                    let real_skill_key = fake_skill_key
                        .strip_suffix("Fake")
                        .unwrap_or(&fake_skill_key)
                        .to_string();
                    let pool_defs = if !bind_key.is_empty() {
                        self.common_skill_pools.get(&bind_key).cloned()
                    } else {
                        None
                    };
                    for tid in targets {
                        let list = self.bound_assist_skills.entry(tid.clone()).or_default();
                        if !bind_key.is_empty() {
                            list.retain(|s| s.bind_key != bind_key);
                        }
                        list.push(crate::vm::world::BoundAssistSkill {
                            provider_id: provider_id.clone(),
                            fake_skill_key: fake_skill_key.clone(),
                            real_skill_key: real_skill_key.clone(),
                            bind_key: bind_key.clone(),
                        });
                        if let Some(ref defs) = pool_defs {
                            for sk in defs {
                                if !sk.skill_name.is_empty()
                                    && (fake_skill_key.is_empty()
                                        || sk.skill_name == fake_skill_key)
                                {
                                    self.common_skills
                                        .insert((tid.clone(), sk.skill_name.clone()), sk.clone());
                                }
                            }
                        }
                    }
                }
            }
            "ANNAJHLHKLD" => {
                self.sync_views_fast();
                let targets = if map.contains_key("HILNFHCPEAD") {
                    resolve_target_type(self, map.get("HILNFHCPEAD"), ctx)
                } else {
                    vec![ctx.caster_id.clone()]
                };
                let add_cur = self.eval_dynamic_value(map.get("AJHHCOHFIFA"), ctx, 0.0);
                let add_max = self.eval_dynamic_value(map.get("IKGOAIEHFJD"), ctx, 0.0);
                for tid in targets {
                    let entry = self.entity_assist_energy.entry(tid).or_insert((0.0, 0.0));
                    entry.1 = (entry.1 + add_max).max(0.0);
                    if entry.1 > 0.0 {
                        entry.0 = (entry.0 + add_cur).clamp(0.0, entry.1);
                    } else {
                        entry.0 = (entry.0 + add_cur).max(0.0);
                    }
                }
            }
            "IEICGPPGDAO" => {
                // Marks assist-ignore tag on target; no direct stat mutation.
            }
            "DNMCNKCMJBD" => {
                self.sync_views_fast();
                let tid = resolve_target_type(self, map.get("HILNFHCPEAD"), ctx)
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| ctx.caster_id.clone());
                let energy = self.entity_assist_energy.get(&tid).copied();
                let cur_max = self.entity_assist_counter_keys.get(&tid).copied();
                if let Some(max_k) = map.get("DPJIJDKJFJL").and_then(parse_hash_from_value) {
                    let max_val = energy
                        .map(|(_, mx)| mx)
                        .or_else(|| {
                            cur_max.and_then(|(_, mh)| self.entity_dynamics.get_str(&tid, mh))
                        })
                        .unwrap_or(0.0);
                    self.write_dynamic_scoped(map, ctx, max_k, max_val)?;
                }
                if let Some(cur_k) = map.get("NHMCBAJHOLP").and_then(parse_hash_from_value) {
                    let cur_val = energy
                        .map(|(cur, _)| cur)
                        .or_else(|| {
                            cur_max.and_then(|(ch, _)| self.entity_dynamics.get_str(&tid, ch))
                        })
                        .unwrap_or(0.0);
                    self.write_dynamic_scoped(map, ctx, cur_k, cur_val)?;
                }
            }
            "CharmUseSkill" => {
                self.sync_views_fast();
                let mut targets = resolve_target_type(self, map.get("SkillTargetType"), ctx);
                if let Some(ref ov) = self.charm_target_override {
                    if !ov.is_empty() {
                        targets = vec![ov.clone()];
                    }
                }
                let owner_id = ctx
                    .modifier_owner_id
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| ctx.caster_id.clone());
                self.pending_charm_skill = Some((owner_id, targets));
            }
            "SetDynamicValueBySkillMaxHitSplitCount" => {
                let kh = map
                    .get("DynamicKey")
                    .or_else(|| map.get("Key"))
                    .and_then(parse_hash_from_value)
                    .unwrap_or(0);
                let val = self.charm_skill_max_hit_count.max(1.0);
                self.write_dynamic_scoped(map, ctx, kh, val)?;
            }
            "NIEELAKBEKI" => {
                self.sync_views_fast();
                let aid_i = map
                    .get("ACCJKGEKHKP")
                    .map(|v| self.eval_dynamic_num(v, ctx, 0.0))
                    .unwrap_or(0.0)
                    .round_ties_even() as i64;
                let prop = str_val(map.get("FODBMMCKAEN"));
                let kh = map
                    .get("FHLJGDGMMHK")
                    .and_then(parse_hash_from_value)
                    .unwrap_or(0);
                let mut val = 0.0;
                if aid_i > 0 {
                    let aid = aid_i as u32;
                    let found_name = self
                        .entities
                        .iter()
                        .find(|e| {
                            !e.is_enemy
                                && !e.is_memosprite
                                && !e.is_countdown
                                && e.avatar_id == aid
                        })
                        .map(|e| e.name.clone());
                    if let Some(ent_name) = found_name {
                        val = self.read_property_mut(&ent_name, &prop);
                    } else if self.appended_global_avatar_ids.contains(&aid) {
                        val = self
                            .appended_global_avatar_props
                            .get(&aid)
                            .and_then(|m| m.get(&prop))
                            .copied()
                            .unwrap_or(0.0);
                    }
                }
                self.write_dynamic_scoped(map, ctx, kh, val)?;
            }
            "SetDynamicEntityParam" | "AddDynamicEntityParam" => {
                self.sync_views_fast();
                let owners = self.task_targets(map.get("ReadTargetType"), ctx, can_suspend, || TargetConsumer::Owners(std::sync::Arc::new(map.clone())))?;
                self.resolve_entity_params(map, ctx, owners, can_suspend)?;
            }
            "DestroyBattleCharacter" => self.exec_arm_destroy_battle_character(map, ctx)?,
            "SetDynamicValueByMazeBuffConfig" => {
                if let Some(Value::Object(qlist)) = map.get("QueryList") {
                    for (dk, qspec) in qlist {
                        let Some(Value::Object(qm)) = Some(qspec) else {
                            continue;
                        };
                        let mb_id = qm
                            .get("MazeBuffID")
                            .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
                            .unwrap_or(0);
                        let idx = qm
                            .get("Index")
                            .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
                            .unwrap_or(1);
                        let val = self
                            .maze_buff_params
                            .get(&mb_id)
                            .and_then(|pl| {
                                if idx >= 1 && (idx as usize) <= pl.len() {
                                    Some(pl[(idx - 1) as usize])
                                } else {
                                    None
                                }
                            })
                            .unwrap_or(0.0);
                        let kh = dotnet_hash(dk);
                        if let Some(muid) = ctx.modifier_uid {
                            if let Some(m) = self.modifier_engine.get_modifier_mut_preserving_flags(muid) {
                                m.dynamic_values.insert(kh, val);
                            }
                        }
                        self.write_dynamic_scoped(map, ctx, kh, val)?;
                    }
                }
            }
            "SwitchByCommandType" => {
                self.sync_views_fast();
                let targets = if map.get("TargetType").is_some_and(|v| !v.is_null()) {
                    resolve_target_type(self, map.get("TargetType"), ctx)
                } else {
                    let fallback = ctx
                        .modifier_owner_id
                        .clone()
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| ctx.caster_id.clone());
                    vec![fallback]
                };
                let cmd_type = map
                    .get("CommandType")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("ModifySP")
                    .to_string();
                let is_block = !map.get("Enable").and_then(Value::as_bool).unwrap_or(false);
                for tid in targets {
                    if tid.is_empty() || tid == "__LEVEL__" || self.get_entity(&tid).is_none() {
                        continue;
                    }
                    if let Some(muid) = ctx.modifier_uid {
                        if let Some(m) = self.modifier_engine.get_modifier_mut_preserving_flags(muid) {
                            let cmd_set = m
                                .attached_blocked_commands
                                .entry(tid.clone())
                                .or_default();
                            if is_block {
                                cmd_set.insert(cmd_type.clone());
                            } else {
                                cmd_set.remove(&cmd_type);
                            }
                        }
                    } else if let Some(e) = self.get_entity_mut(&tid) {
                        if is_block {
                            e.static_blocked_command_types.insert(cmd_type.clone());
                        } else {
                            e.static_blocked_command_types.remove(&cmd_type);
                        }
                    }
                    self.recompute_entity_blocked_commands(&tid);
                }
            }
            "SetDynamicValueByWorldLevel" => {
                let key = crate::vm::predicates::str_val(
                    map.get("DynamicKey").or_else(|| map.get("Key")),
                );
                let kh = dotnet_hash(&key);
                self.write_dynamic_scoped(map, ctx, kh, 6.0)?;
            }
            "SetDynamicValueByWaveStageCount" => {
                let kh = map
                    .get("WriteToKey")
                    .or_else(|| map.get("DynamicKey"))
                    .or_else(|| map.get("Key"))
                    .and_then(parse_hash_from_value)
                    .unwrap_or(0);
                if kh != 0 {
                    self.write_dynamic_scoped(map, ctx, kh, self.current_wave as f64)?;
                }
            }
            "SetDynamicValueByBreakBaseDamage" => {
                self.sync_views_fast();
                let kh = map
                    .get("DynamicKey")
                    .or_else(|| map.get("Key"))
                    .or_else(|| map.get("WriteToKey"))
                    .and_then(parse_hash_from_value)
                    .unwrap_or(0);
                if kh != 0 {
                    let read_targets = map
                        .get("ReadTargetType")
                        .or_else(|| map.get("TargetType"))
                        .map(|tt| resolve_target_type(self, Some(tt), ctx))
                        .unwrap_or_else(|| {
                            if ctx.caster_id.is_empty() {
                                Vec::new()
                            } else {
                                vec![ctx.caster_id.clone()]
                            }
                        });
                    let lvl = read_targets
                        .first()
                        .and_then(|tid| self.get_entity(tid))
                        .map(|e| e.level)
                        .unwrap_or(80);
                    let val = crate::damage::avatar_break_base_damage(lvl);
                    self.write_dynamic_scoped(map, ctx, kh, val)?;
                }
            }
            "SetDynamicValueByFormationIndex" => {
                self.sync_views_fast();
                let kh = map
                    .get("DynamicKey")
                    .or_else(|| map.get("Key"))
                    .and_then(parse_hash_from_value)
                    .unwrap_or(0);
                if kh != 0 {
                    let read_targets = resolve_target_type(
                        self,
                        map.get("ReadTargetType").or_else(|| map.get("TargetType")),
                        ctx,
                    );
                    let idx_val = read_targets
                        .first()
                        .and_then(|tid| self.get_entity(tid))
                        .map(|e| {
                            if let Some(fi) = e.formation_index {
                                fi as f64
                            } else {
                                self.entities
                                    .iter()
                                    .filter(|x| x.is_enemy == e.is_enemy && !x.is_countdown && !x.is_battle_event)
                                    .position(|x| x.name == e.name)
                                    .unwrap_or(0) as f64
                            }
                        })
                        .unwrap_or(0.0);
                    self.write_dynamic_scoped(map, ctx, kh, idx_val)?;
                }
            }
            "RedirectActionDelayChange" => {
                self.sync_views_fast();
                let from_targets = resolve_target_type(self, map.get("FromTargetType"), ctx);
                let is_cancel = map.get("IsCancel").and_then(Value::as_bool).unwrap_or(false);
                if is_cancel {
                    for ft in from_targets {
                        self.action_delay_redirects.remove(&ft);
                    }
                } else if let Some(to_tid) =
                    resolve_target_type(self, map.get("ToTargetType"), ctx)
                        .into_iter()
                        .next()
                {
                    for ft in from_targets {
                        if !ft.is_empty() && ft != "__LEVEL__" && !to_tid.is_empty() && ft != to_tid {
                            self.action_delay_redirects.insert(ft, to_tid.clone());
                        }
                    }
                }
            }
            "ChangeCharacterRowData" => self.exec_arm_change_character_row_data(map, ctx)?,
            "GBCBJOBGHNO" | "GIFBHKAGPEG" | "MHJOIIOMENF" => {}

            // Known presentation / audited obfuscated no-op tasks vs. truly unhandled tasks.
            _ => {
                if !t.is_empty() && !crate::vm::prunable::is_known_noop_task(t) {
                    *self
                        .unhandled_task_counts
                        .entry(t.to_string())
                        .or_insert(0) += 1;
                    if self.strict_unknown_tasks {
                        let error = self.record_task_error(ctx, &format!("Unimplemented Task type: {t}"));
                        return Err(Stop::Error(error));
                    }
                }
            }
        }

        Ok(())
    }


    fn limit_retarget_matches(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
        mut matched: Vec<String>,
        can_suspend: bool,
    ) -> Result<RetargetMatches, String> {
        let pred = map.get("Predicate");
        let may_deal_damage = map.get("TaskList").is_some_and(|tl| self.json_task_may_deal_damage(tl, ctx, 0));
        if self.free_run_rng_seed.is_some() && map.get("ByRandom").and_then(Value::as_bool) == Some(true) {
            return self.select_retarget(map, ctx, matched, can_suspend);
        }
        if let Some(max_num) = map.get("MaxNumber") {
            let cap = self
                .eval_dynamic_value(Some(max_num), ctx, matched.len() as f64)
                .round_ties_even()
                .max(0.0) as usize;
            if map.get("ByRandom").and_then(Value::as_bool).unwrap_or(false)
                && cap > 0
                && !matched.is_empty()
                && map.get("TaskList").is_some_and(Self::json_uses_param_entity)
            {
                if cap == 1 {
                    if let Some(ref ov) = self.charm_target_override {
                        if let Some(pos) = matched.iter().position(|x| x == ov) {
                            let v = matched.remove(pos);
                            matched.insert(0, v);
                        }
                    }
                }
                let caster_is_enemy = self
                    .get_entity(&ctx.caster_id)
                    .is_some_and(|e| e.is_enemy);
                let enemy_cands: Vec<String> = matched
                    .iter()
                    .filter(|cid| self.get_entity(cid).is_some_and(|e| e.is_enemy))
                    .cloned()
                    .collect();
                let light_cands: Vec<String> = matched
                    .iter()
                    .filter(|cid| self.get_entity(cid).is_some_and(|e| !e.is_enemy))
                    .cloned()
                    .collect();
                let pick_caster = ctx
                    .modifier_owner_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&ctx.caster_id);
                if caster_is_enemy
                    && !light_cands.is_empty()
                    && self.current_turn_entity.as_deref() == Some(ctx.caster_id.as_str())
                    && !self.oracle.enemy_target_plan.is_empty()
                {
                    if !self.oracle.current_enemy_skill_has_damage {
                        matched.clear();
                    } else {
                        let bounce_picked = if cap == 1
                            && light_cands.len() > 1
                            && self.has_enemy_retarget_oracle()
                        {
                            self.pick_enemy_retarget_oracle(pick_caster, &light_cands)
                        } else {
                            None
                        };
                        if let Some(picked) = bounce_picked {
                            if let Some(pos) = matched.iter().position(|x| x == &picked) {
                                if pos > 0 {
                                    let v = matched.remove(pos);
                                    matched.insert(0, v);
                                }
                            }
                        } else {
                        let now_av = self.current_av;
                        let mut picked_order: Vec<String> = Vec::new();
                        for (p_av, p_enemy, subs) in &self.oracle.enemy_target_plan {
                            if (p_av - now_av).abs() < 1.0
                                && (p_enemy.is_empty() || p_enemy == &ctx.caster_id)
                            {
                                if let Some(tlist) = subs
                                    .get(self.oracle.current_enemy_sub_idx)
                                    .or_else(|| subs.first())
                                {
                                    for t in tlist {
                                        if matched.iter().any(|m| m == t)
                                            && !picked_order.iter().any(|p| p == t)
                                        {
                                            picked_order.push(t.clone());
                                        }
                                    }
                                }
                                if !picked_order.is_empty() {
                                    break;
                                }
                            }
                        }
                        if !picked_order.is_empty() {
                            let rest: Vec<String> = matched
                                .into_iter()
                                .filter(|x| !picked_order.contains(x))
                                .collect();
                            matched = picked_order;
                            matched.extend(rest);
                        } else if light_cands.len() > cap {
                            if let Some(picked) = self.pick_ally_retarget_oracle(pick_caster, &light_cands) {
                                if let Some(pos) = matched.iter().position(|x| x == &picked) {
                                    if pos > 0 {
                                        let v = matched.remove(pos);
                                        matched.insert(0, v);
                                    }
                                }
                            }
                        }
                        }
                    }
                } else if matched.len() > cap
                    && enemy_cands.len() > cap
                    && self.has_enemy_retarget_oracle()
                {
                    // An ally passive installed on a teammate acts with the passive
                    // caster's identity (e.g. a marked follow-up attacker), while the
                    // modifier owner is only the teammate whose attack triggered it.
                    // Observed retarget outcomes are keyed by the acting caster.
                    let acting_caster = ctx.caster_id.as_str();
                    let mut want_mods = Vec::new();
                    if let Some(tl) = map.get("TaskList") {
                        self.collect_task_modifier_names_with_templates(tl, ctx, 0, &mut want_mods);
                    }
                    let picked = if !may_deal_damage {
                        let mut p =
                            self.pick_bound_followup_retarget_oracle(acting_caster, &enemy_cands);
                        if p.is_none() && pick_caster != acting_caster {
                            p = self.pick_bound_followup_retarget_oracle(pick_caster, &enemy_cands);
                        }
                        if p.is_none() && !want_mods.is_empty() {
                            p = self.pick_mod_add_retarget_oracle(pick_caster, &enemy_cands, &want_mods);
                        }
                        p
                    } else {
                        let owner_is_attacker = map
                            .get("TaskList")
                            .is_some_and(Self::json_task_overrides_attacker_to_owner);
                        let (first_caster, second_caster) = if owner_is_attacker {
                            (pick_caster, acting_caster)
                        } else {
                            (acting_caster, pick_caster)
                        };
                        let mut p =
                            self.pick_bound_followup_retarget_oracle(acting_caster, &enemy_cands);
                        if p.is_none() && pick_caster != acting_caster {
                            p = self.pick_bound_followup_retarget_oracle(pick_caster, &enemy_cands);
                        }
                        if p.is_none() {
                            p = self.pick_enemy_retarget_oracle(first_caster, &enemy_cands);
                        }
                        if p.is_none() && first_caster != second_caster {
                            p = self.pick_enemy_retarget_oracle(second_caster, &enemy_cands);
                        }
                        if p.is_none() && !want_mods.is_empty() {
                            p = self.pick_mod_add_retarget_oracle(
                                pick_caster,
                                &enemy_cands,
                                &want_mods,
                            );
                        }
                        p
                    };
                    if let Some(picked) = picked {
                        if let Some(pos) = matched.iter().position(|x| x == &picked) {
                            if pos > 0 {
                                let v = matched.remove(pos);
                                matched.insert(0, v);
                            }
                        }
                    }
                } else if cap == 1
                    && enemy_cands.len() == 1
                    && (pred.and_then(|p| p.get("$type")).and_then(Value::as_str)
                        != Some("RPG.GameCore.ByIsContainModifier")
                        || map
                            .get("TaskList")
                            .is_some_and(Self::json_task_has_turn_insert_ability))
                    && self.has_enemy_retarget_oracle()
                {
                    let acting_caster = ctx.caster_id.as_str();
                    let _ = self.pick_bound_followup_retarget_oracle(acting_caster, &enemy_cands);
                } else if enemy_cands.is_empty() && light_cands.len() > cap {
                    let mut picked = self.pick_ally_retarget_oracle(pick_caster, &light_cands);
                    if picked.is_none() && self.has_enemy_retarget_oracle() {
                        let mut want_mods = Vec::new();
                        if let Some(tl) = map.get("TaskList") {
                            self.collect_task_modifier_names_with_templates(
                                tl,
                                ctx,
                                0,
                                &mut want_mods,
                            );
                        }
                        if !want_mods.is_empty() {
                            picked = self.pick_mod_add_retarget_oracle(
                                pick_caster,
                                &light_cands,
                                &want_mods,
                            );
                        }
                    }
                    if let Some(picked) = picked {
                        if let Some(pos) = matched.iter().position(|x| x == &picked) {
                            if pos > 0 {
                                let v = matched.remove(pos);
                                matched.insert(0, v);
                            }
                        }
                    }
                }
            }
            matched.truncate(cap);
        } else if map.get("ByRandom").and_then(Value::as_bool).unwrap_or(false)
            && matched.len() >= 2
            && !self.oracle.enemy_death_order_oracle.is_empty()
            && map.get("TaskList").is_some_and(Self::json_uses_param_entity)
        {
            let cur_av = self.current_av;
            let mut rank: FxHashMap<&str, usize> = FxHashMap::default();
            for (idx, (d_av, ename)) in self.oracle.enemy_death_order_oracle.iter().enumerate() {
                if (d_av - cur_av).abs() <= 0.10
                    && matched.iter().any(|c| c == ename)
                    && !rank.contains_key(ename.as_str())
                {
                    rank.insert(ename.as_str(), idx);
                }
            }
            if rank.len() >= 2 {
                let fallback = self.oracle.enemy_death_order_oracle.len() + 1;
                let mut indexed: Vec<(usize, usize, String)> = matched
                    .into_iter()
                    .enumerate()
                    .map(|(orig_i, nm)| {
                        let r = rank.get(nm.as_str()).copied().unwrap_or(fallback);
                        (r, orig_i, nm)
                    })
                    .collect();
                indexed.sort_by_key(|(r, orig_i, _)| (*r, *orig_i));
                matched = indexed.into_iter().map(|(_, _, nm)| nm).collect();
            }
        }
        Ok(RetargetMatches::Ready(matched))
    }

    fn json_task_overrides_attacker_to_owner(val: &Value) -> bool {
        match val {
            Value::Object(map) => {
                if map.get("$type").and_then(Value::as_str)
                    == Some("RPG.GameCore.DamageByAttackProperty")
                    && map
                        .get("OverrideAttacker")
                        .and_then(|oa| oa.get("Alias"))
                        .and_then(Value::as_str)
                        == Some("ModifierOwnerEntity")
                {
                    return true;
                }
                map.values().any(Self::json_task_overrides_attacker_to_owner)
            }
            Value::Array(arr) => arr.iter().any(Self::json_task_overrides_attacker_to_owner),
            _ => false,
        }
    }

    fn resolve_precalc_stance_element(
        &self,
        map: &serde_json::Map<String, Value>,
        ctx: &ExecutionContext,
        attacker_id: &str,
    ) -> Result<&'static str, String> {
        let attacker_elem = || {
            self.get_entity(attacker_id)
                .map(|e| normalize_element(&e.element))
                .unwrap_or("")
        };
        let elem = match map.get("DamageType") {
            None => attacker_elem(),
            Some(Value::String(s)) => {
                if s == "ByCaster" || s == "Caster" {
                    attacker_elem()
                } else {
                    normalize_element(s)
                }
            }
            Some(Value::Object(dm)) => match dm.get("SourceType").and_then(Value::as_str) {
                None | Some("Fixed") | Some("Custom") => {
                    match dm.get("DamageType").and_then(Value::as_str) {
                        Some("ByCaster" | "Caster") => attacker_elem(),
                        Some(s) => normalize_element(s),
                        None => "",
                    }
                }
                Some("ByCaster" | "Caster") => attacker_elem(),
                Some("ReadTargetType" | "ReadTargetTypeNew") => {
                    resolve_target_type(self, dm.get("ReadTargetType"), ctx)
                        .first()
                        .and_then(|tid| self.get_entity(tid))
                        .map(|e| normalize_element(&e.element))
                        .unwrap_or("")
                }
                Some(other) => {
                    return Err(format!(
                        "unsupported SetDynamicValueByPreCalcStanceDamage DamageType SourceType: {other:?}"
                    ));
                }
            },
            Some(other) => {
                return Err(format!(
                    "unsupported SetDynamicValueByPreCalcStanceDamage DamageType: {other}"
                ));
            }
        };
        if elem.is_empty() {
            return Err("unsupported SetDynamicValueByPreCalcStanceDamage: unresolved DamageType".to_string());
        }
        Ok(elem)
    }

    fn exec_arm_set_dynamic_value_by_pre_calc_stance_damage(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.sync_views_fast();
        let Some(kh) = map
            .get("DynamicKey")
            .and_then(parse_hash_from_value)
            .filter(|&h| h != 0)
        else {
            return Err(self.record_task_error(
                ctx,
                "unsupported SetDynamicValueByPreCalcStanceDamage: missing DynamicKey",
            ));
        };
        let Some(atk_spec) = map.get("AttackerTargetType") else {
            return Err(self.record_task_error(
                ctx,
                "unsupported SetDynamicValueByPreCalcStanceDamage: missing AttackerTargetType",
            ));
        };
        let Some(def_spec) = map.get("DefenderTargetType") else {
            return Err(self.record_task_error(
                ctx,
                "unsupported SetDynamicValueByPreCalcStanceDamage: missing DefenderTargetType",
            ));
        };
        let Some(stance_spec) = map.get("StanceValue") else {
            return Err(self.record_task_error(
                ctx,
                "unsupported SetDynamicValueByPreCalcStanceDamage: missing StanceValue",
            ));
        };
        let Some(attacker_id) = resolve_target_type(self, Some(atk_spec), ctx).into_iter().next() else {
            return Err(self.record_task_error(
                ctx,
                "unsupported SetDynamicValueByPreCalcStanceDamage: unresolved AttackerTargetType",
            ));
        };
        let Some(defender_id) = resolve_target_type(self, Some(def_spec), ctx).into_iter().next() else {
            return Err(self.record_task_error(
                ctx,
                "unsupported SetDynamicValueByPreCalcStanceDamage: unresolved DefenderTargetType",
            ));
        };
        let atk_type = map.get("AttackType").and_then(Value::as_str).unwrap_or("");
        let zero_stance_atk = match atk_type {
            "" | "Normal" | "BPSkill" | "Ultra" | "Insert" | "Maze" | "MazeNormal" | "Servant"
            | "Elation" | "Pursued" | "ElementDamage" => false,
            "DOT" | "TrueDamage" | "Break" => true,
            other => {
                return Err(self.record_task_error(
                    ctx,
                    &format!("unsupported SetDynamicValueByPreCalcStanceDamage AttackType: {other:?}"),
                ));
            }
        };
        let stance_elem = self
            .resolve_precalc_stance_element(map, ctx, &attacker_id)
            .map_err(|msg| self.record_task_error(ctx, &msg))?;
        let raw_stance = self.eval_dynamic_value(Some(stance_spec), ctx, 0.0);
        let add_force_flag = map
            .get("AddForceStanceDamageFlag")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let task_force_ratio = if add_force_flag {
            map.get("ForceStanceBreakRatio")
                .map(|v| self.eval_dynamic_value(Some(v), ctx, 0.0))
                .filter(|&v| v > 0.0)
        } else {
            None
        };

        let blocked = self.modifier_engine.has_behavior_flag(&defender_id, "BlockDamage", None)
            || self
                .modifier_engine
                .has_behavior_flag(&defender_id, "BlockDamageExcludeDot", None);
        let def_info = self.get_entity(&defender_id).map(|e| {
            let can_stance = e.is_enemy && e.max_toughness > 0.0 && !e.toughness_locked && !e.barrier_guarded;
            let has_weak = e.weaknesses.iter().any(|w| normalize_element(w) == stance_elem);
            let red_avail = if e.red_stance_active && e.current_red_stance > 0.0 {
                e.current_red_stance
                    + (e.red_stance_count - 1).max(0) as f64 * e.max_red_stance.max(0.0)
            } else {
                0.0
            };
            let avail_bar = if e.is_broken {
                red_avail
            } else {
                e.current_toughness.max(0.0)
                    + (e.current_stance_count - 1).max(0) as f64 * e.max_toughness.max(0.0)
                    + red_avail
            };
            (can_stance, e.is_broken, has_weak, avail_bar)
        });

        let precalc = if let Some((true, is_broken, has_weak, avail_bar)) = def_info {
            if !zero_stance_atk && !blocked && raw_stance > 0.0 && avail_bar > 0.0 {
                let extra_stance_ratio = ctx
                    .damage_data
                    .as_ref()
                    .and_then(|d| d.get("Attacker_StanceBreakAddedRatio").copied())
                    .unwrap_or(0.0);
                let break_eff = self.calculate_entity_stat(
                    &attacker_id,
                    StatType::BreakEfficiency,
                    false,
                    None,
                ) + extra_stance_ratio;
                let mut eff_amt = (raw_stance * (1.0 + break_eff)).max(0.0);
                let elem_match = is_broken || has_weak;
                if !elem_match && eff_amt > 0.0 {
                    let has_force = add_force_flag
                        || self
                            .modifier_engine
                            .has_behavior_flag(&attacker_id, "ForceStanceDamage", None);
                    if has_force {
                        let mod_ratio = self
                            .modifier_engine
                            .get_modifier_property_max(&attacker_id, "ForceStanceBreakRatio")
                            .filter(|&v| v > 0.0);
                        let force_ratio = match (mod_ratio, task_force_ratio) {
                            (Some(a), Some(b)) => a.max(b),
                            (Some(a), None) => a,
                            (None, Some(b)) => b,
                            (None, None) => 1.0,
                        };
                        eff_amt *= force_ratio;
                    } else {
                        eff_amt = 0.0;
                    }
                }
                eff_amt.min(avail_bar)
            } else {
                0.0
            }
        } else {
            0.0
        };

        self.write_dynamic_scoped(map, ctx, kh, precalc)
    }

    fn run_monster_pool(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
        can_suspend: bool,
    ) -> RunResult {
        use crate::vm::random::RandomKind::SetDynamicValueByRandom;
        let id = self.random_number(ctx, SetDynamicValueByRandom, map.get("RandomPoolID"))?.floor() as i64;
        let Some(row) = self.bundle.monster_random_pools.get(&id) else {
            return Err(self.record_task_error(ctx, &format!(
                "RandomSelectMonsterIDFromPool: missing MonsterRandomPool.json row {id}"
            )).into());
        };
        let key = str_val(map.get("MonsterIDKey"));
        if key.is_empty() {
            return Err("RandomSelectMonsterIDFromPool: missing MonsterIDKey".to_owned().into());
        }
        // 4.8 0x1978128cc..0x1978129aa: append each pool in filter order, then Next(0, count).
        // MinionPool includes MinionLv2; this is not a rank predicate on the monster template.
        let mut ids = Vec::new();
        let mut append = |rank: &str| -> Result<(), String> {
            let field = match rank {
                "Elite" => "ElitePool",
                "Minion" => "MinionPool",
                _ => return Ok(()),
            };
            if let Some(list) = row[field].as_array() {
                for item in list {
                    ids.push(item.as_u64().ok_or_else(|| format!("invalid {field} ID in pool {id}"))?);
                }
            }
            Ok(())
        };
        match map.get("PoolFilter") {
            None | Some(Value::Null) => {
                append("Elite")?;
                append("Minion")?;
            }
            Some(Value::Array(filters)) => {
                for filter in filters {
                    let rank = filter.as_str().ok_or_else(|| "invalid monster pool rank".to_owned())?;
                    append(rank)?;
                }
            }
            _ => return Err("invalid MonsterRandomPool filter".to_owned().into()),
        }
        if ids.is_empty() {
            return Ok(());
        }
        let value = if self.free_run_rng_seed.is_some() {
            let slots = ids.iter().enumerate().map(|(i, id)| format!("{i}:{id}"));
            let Some(index) = self.pick_uniform_index(ctx, SetDynamicValueByRandom, slots, can_suspend)? else {
                return Err(Stop::pause_monster_pool(map, dotnet_hash(&key), ids, ctx));
            };
            ids[index] as f64
        } else {
            self.pick_random_value_oracle(&ctx.caster_id, &key)
                .filter(|v| ids.iter().any(|&id| id as f64 == *v))
                .ok_or_else(|| self.record_task_error(ctx, "RandomSelectMonsterIDFromPool needs a seed or recorded ID"))?
        };
        self.run_dynamic_scoped(map, ctx, dotnet_hash(&key), value, can_suspend)
    }

    fn json_task_has_turn_insert_ability(val: &Value) -> bool {
        match val {
            Value::Object(map) => {
                if map.get("$type").and_then(Value::as_str)
                    == Some("RPG.GameCore.TurnInsertAbility")
                {
                    return true;
                }
                map.values().any(Self::json_task_has_turn_insert_ability)
            }
            Value::Array(arr) => arr.iter().any(Self::json_task_has_turn_insert_ability),
            _ => false,
        }
    }
}

#[cfg(test)]
#[path = "executor_tests.rs"]
mod tests;
