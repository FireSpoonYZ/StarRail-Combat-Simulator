#![allow(unused_imports)]
use crate::damage::{calculate_damage, CritMode, DamageBreakdown, DamageInput};
use crate::entity::{Entity, EntityId};
use crate::expr::{dotnet_hash, eval_compiled_expr};
use crate::priority_table::{ActionKind, ActionScheduleCategory, DamageType};
use crate::scheduler::ActionScheduler;
use crate::sp::SkillPointManager;
use crate::status::{StatType, StatusCategory, StatusManager, StatusTagMask};
use crate::vm::executor::{
    resolve_custom_str, AvatarChangeBlueprint, BattleEventBlueprint, BattleEventSkillMeta,
    AbilityContinuation, BattleWorld, CommonSkillDef, DamageEventRecord, ElationSkillSpec, PendingAfterAttack,
    RunResult, Stop,
    PendingElationEchoAdd, PendingElationStart, PendingElationUnit, PendingInsertAbility,
    PendingInsertAction, ServantBlueprint, SkillPropertyOverride, SummonMonsterBlueprint,
};
use crate::vm::ir::{
    parse_hash_from_value, parse_postfix_expr, CompiledAbilityBundle, DynamicFloatSpec,
};
use crate::vm::modifier_engine::{
    convert_property_pair, element_penetrate_prop, is_max_hp_affecting_prop, AddModifierParams,
    ModifierEngine,
};
use crate::vm::predicates::{
    compare_values, eval_predicate, normalize_element, str_val, PredicateWorld,
};
use crate::vm::target_alias::{
    resolve_target_type, ExecutionContext, TargetEntityView, TargetWorld,
};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value;

// BattleTarget_DeathCount: TeamLight, excluding battle events, servants and change targets.
pub(crate) fn is_challenge_avatar(entity: &Entity) -> bool {
    !entity.is_enemy
        && !entity.is_battle_event
        && !entity.is_countdown
        && !entity.is_stage_controller
        && !entity.is_memosprite
        && !entity.is_avatar_change_target
        && entity.avatar_id != 0
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(in crate::vm) struct DeathModifiers {
    owner: String,
    remaining: std::collections::VecDeque<u64>,
    caster_bound: bool,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub(in crate::vm) struct DyingBatch {
    remaining: std::collections::VecDeque<(String, String)>,
    pending_commit: Option<(String, String)>,
    notifications: std::collections::VecDeque<(String, String)>,
    pub(in crate::vm) finalized: Vec<String>,
}

impl BattleWorld {
    // Monster deathrattles can also use AvatarReviveSelf as a priority, not a rescue.
    pub(crate) fn is_avatar_revive(&self, actor: &str, priority: Option<&str>) -> bool {
        matches!(priority, Some("AvatarReviveSelf" | "AvatarReviveOthers"))
            && self.get_entity(actor).is_some_and(is_challenge_avatar)
    }

    // A limbo caster can still save another target before the caster's own death is settled.
    fn has_pending_avatar_revive(&self, tid: &str) -> bool {
        self.scheduler.all_pending_intents().any(|intent| {
            self.is_avatar_revive(&intent.actor_id, intent.priority_key.as_deref())
                && ((intent.allow_limbo && intent.actor_id == tid)
                    || matches!(self.scheduled_payloads.get(&intent.payload_id),
                        Some(crate::vm::world::ScheduledPayload::Ability { target_ids, .. })
                            if target_ids.iter().any(|id| id == tid)))
        })
    }

    pub(crate) fn finish_avatar_revives(&mut self) -> Result<(), String> {
        let failed: Vec<_> = self.entities.iter()
            .filter(|e| e.in_revivable_limbo && e.deferred_listen_die
                && !self.has_pending_avatar_revive(&e.name))
            .map(|e| e.name.clone())
            .collect();
        for tid in failed {
            let Some(e) = self.get_entity_mut(&tid).filter(|e| e.in_revivable_limbo) else {
                continue;
            };
            e.in_revivable_limbo = false;
            let mut ctx = ExecutionContext::new(&tid, "");
            ctx.param_entity_id = Some(e.deferred_listen_die_killer.clone());
            self.dispatch_event("OnBeforeDying", Some(&tid), &mut ctx)?;
            self.ready_queue.retain(|name| name != &tid);
            self.natural_due_names.remove(&tid);
            self.finalize_limbo_entity(&tid)?;
        }
        Ok(())
    }

    pub(crate) fn trigger_or_defer_limbo(&mut self, owner_id: &str, killer_id: &str) -> Result<(), String> {
        if self.attack_scope_depth > 0 || self.in_after_attack || self.merged_attack_scope_active {
            if !self
                .pending_limbo_after_dying
                .iter()
                .any(|(tid, _)| tid == owner_id)
            {
                self.pending_limbo_after_dying
                    .push((owner_id.to_string(), killer_id.to_string()));
            }
            return Ok(());
        }
        self.dispatch_limbo_wait_heal(owner_id, killer_id)
    }

    pub(crate) fn dispatch_limbo_wait_heal(&mut self, owner_id: &str, killer_id: &str) -> Result<(), String> {
        // Keep e.vm_limbo_pending = true while OnLimboWaitHeal executes so SetMonsterPhase
        // sees was_limbo_before == true and AliveOnly=true modifiers added during
        // OnEndBreak/OnListenEndBreak/OnMonsterPhaseChanged respect pre-heal limbo
        // (matching official Monster_ChangePhase and Python stage_director.py).
        let prev_include = self.include_phase_limbo;
        self.include_phase_limbo = true;
        let mut limbo_ctx = ExecutionContext::new(owner_id, "");
        if !killer_id.is_empty() {
            limbo_ctx.param_entity_id = Some(killer_id.to_string());
        }
        let res = self.dispatch_event("OnLimboWaitHeal", Some(owner_id), &mut limbo_ctx);
        self.include_phase_limbo = prev_include;
        res
    }

    pub(crate) fn flush_pending_limbo(&mut self) -> Result<(), String> {
        if self.merged_attack_scope_active {
            return Ok(());
        }
        while !self.pending_limbo_after_dying.is_empty() {
            let batch = std::mem::take(&mut self.pending_limbo_after_dying);
            for (limbo_tid, limbo_killer) in batch {
                self.dispatch_limbo_wait_heal(&limbo_tid, &limbo_killer)?;
            }
        }
        Ok(())
    }

    fn drain_dying_entities(&mut self) -> Result<Vec<String>, String> {
        let mut batch = DyingBatch::default();
        self.run_dying_batch(&mut batch, false).map_err(Stop::error)?;
        Ok(batch.finalized)
    }

    pub(in crate::vm) fn run_dying_batch(&mut self, batch: &mut DyingBatch, can_suspend: bool) -> RunResult {
        loop {
            // OnBeforeDying may heal the victim. Recheck HP only after the callback returns.
            if let Some((dead_tid, killer_id)) = batch.pending_commit.take() {
                let dead_info = self
                    .get_entity(&dead_tid)
                    .filter(|e| e.current_hp <= 0.0 && !e.is_infinite_hp)
                    .map(|e| (e.is_enemy, e.is_memosprite, e.in_deathrattle_limbo));
                if let Some((is_enemy, is_memosprite, still_limbo)) = dead_info {
                    self.ready_queue.retain(|n| n != &dead_tid);
                    self.natural_due_names.remove(&dead_tid);
                    if is_enemy || is_memosprite || (self.native_challenge && self.get_entity(&dead_tid)
                        .is_some_and(|e| is_challenge_avatar(e) && !e.vm_limbo_pending && !e.vm_phase_change_pending))
                    {
                        if still_limbo {
                            if let Some(e) = self.get_entity_mut(&dead_tid) {
                                e.deferred_listen_die = true;
                                e.deferred_listen_die_killer = killer_id;
                            }
                        } else {
                            batch.notifications.push_back((dead_tid.clone(), killer_id));
                        }
                    }
                    if !batch.finalized.contains(&dead_tid) {
                        batch.finalized.push(dead_tid);
                    }
                }
            }
            if let Some((dead_tid, killer_id)) = batch.remaining.pop_front() {
                let is_dead = self
                    .get_entity(&dead_tid)
                    .is_some_and(|e| e.current_hp <= 0.0 && !e.is_infinite_hp && !e.listen_die_dispatched
                        && !(e.in_revivable_limbo && e.deferred_listen_die));
                if !is_dead {
                    continue;
                }
                if self.defer_insert_death_if_needed(&dead_tid, &killer_id) {
                    continue;
                }
                let waiting = self.get_entity(&dead_tid).is_some_and(|e| e.in_revivable_limbo);
                let mut obd_ctx = ExecutionContext::new(&dead_tid, "");
                obd_ctx.param_entity_id = Some(killer_id.clone());
                if waiting {
                    self.dispatch_event("OnLimboWaitHeal", Some(&dead_tid), &mut obd_ctx)?;
                    let pending = self.has_pending_avatar_revive(&dead_tid);
                    let Some(e) = self.get_entity_mut(&dead_tid).filter(|e| e.in_revivable_limbo) else {
                        continue;
                    };
                    if pending {
                        e.deferred_listen_die = true;
                        e.deferred_listen_die_killer = killer_id;
                        self.dispatch_event("OnBeingEnterLimboRevivable", Some(&dead_tid), &mut obd_ctx)?;
                        let mut limbo_listen_ctx = ExecutionContext::new(&dead_tid, "");
                        limbo_listen_ctx.param_entity_id = Some(dead_tid.clone());
                        self.dispatch_event("OnListenEnterLimboRevivable", None, &mut limbo_listen_ctx)?;
                        continue;
                    }
                    e.in_revivable_limbo = false;
                }
                let is_limbo = self
                    .get_entity(&dead_tid)
                    .is_some_and(|e| e.in_deathrattle_limbo);
                if is_limbo {
                    self.strip_for_deathrattle_with_lifecycle(&dead_tid)?;
                    self.active_deathrattle_entities.insert(dead_tid.clone());
                    let dr_res = self.dispatch_event("OnDeathrattle", Some(&dead_tid), &mut obd_ctx);
                    self.active_deathrattle_entities.remove(&dead_tid);
                    dr_res?;
                    if !killer_id.is_empty() {
                        let mut tdr_ctx = ExecutionContext::new(&killer_id, "");
                        tdr_ctx.param_entity_id = Some(dead_tid.clone());
                        self.dispatch_event("OnTriggerDeathrattle", Some(&killer_id), &mut tdr_ctx)?;
                    }
                    let held_by_elation = self.in_elation_time
                        && self
                            .get_entity(&dead_tid)
                            .is_some_and(|e| e.elation_insert_limbo);
                    let has_pending_insert = self.pending_deathrattle_together > 0
                        || held_by_elation
                        || self
                            .get_entity(&dead_tid)
                            .is_some_and(|e| e.pending_deathrattle_actions > 0)
                        || self
                            .scheduler
                            .staging_intents
                            .iter()
                            .any(|it| it.actor_id == dead_tid);
                    if !has_pending_insert {
                        if let Some(e) = self.get_entity_mut(&dead_tid) {
                            e.in_deathrattle_limbo = false;
                            e.elation_insert_limbo = false;
                            e.die_immediately_after_deathrattle = false;
                        }
                    }
                }
                let result = if self.get_entity(&dead_tid).is_some_and(|e| {
                    e.current_hp <= 0.0 && !e.in_deathrattle_limbo && !e.listen_die_dispatched
                }) {
                    self.run_event("OnBeforeDying", Some(&dead_tid), None, &mut obd_ctx, can_suspend)
                } else {
                    Ok(())
                };
                batch.pending_commit = Some((dead_tid, killer_id));
                result?;
                continue;
            }
            if let Some((tid, killer)) = batch.notifications.pop_front() {
                self.run_listen_die_once(&tid, &killer, can_suspend)?;
                continue;
            }
            if self.pending_dying_entities.is_empty() {
                return Ok(());
            }
            let hit = std::mem::take(&mut self.pending_dying_entities);
            // Resolve the entire hit before checking an insert's owner mask (simultaneous KOs).
            for (tid, _) in &hit {
                let deathrattle = self.modifier_engine.has_behavior_flag(tid, "Deathrattle", None);
                if let Some(e) = self.get_entity_mut(tid) {
                    e.in_attack_limbo = false;
                    if e.current_hp > 0.0 || e.is_infinite_hp || e.listen_die_dispatched {
                        continue;
                    }
                    e.in_deathrattle_limbo |= deathrattle;
                }
                if self.modifier_engine.has_event_listeners("OnLimboWaitHeal", Some(tid)) {
                    if let Some(e) = self.get_entity_mut(tid).filter(|e| {
                        is_challenge_avatar(e) && !e.listen_die_dispatched
                            && e.death_state() == crate::entity::DeathState::Dead
                    }) {
                        e.in_revivable_limbo = true;
                    }
                }
            }
            batch.remaining = hit.into();
        }
    }

    pub(crate) fn destroy_all_modifiers_with_lifecycle(&mut self, owner_id: &str) -> Result<(), String> {
        self.run_death_modifiers(owner_id, false).map_err(Stop::error)
    }

    pub(in crate::vm) fn run_death_modifiers(&mut self, owner: &str, can_suspend: bool) -> RunResult {
        self.resume_death_modifiers(DeathModifiers {
            owner: owner.to_owned(),
            remaining: self.modifier_engine.get_owner_modifier_uids(owner, None).into(),
            caster_bound: false,
        }, can_suspend)
    }

    pub(in crate::vm) fn resume_death_modifiers(&mut self, mut tail: DeathModifiers, can_suspend: bool) -> RunResult {
        loop {
            while let Some(uid) = tail.remaining.pop_front() {
                let mut result = self.run_destroy_modifier(uid, crate::vm::modifier_engine::ModifierDeathSource::Remove, can_suspend);
                if let Err(Stop::Paused(p)) = &mut result {
                    // The inner continuation owns the current UID, including any remaining callbacks.
                    p.push_death_modifiers(tail);
                    return result;
                }
                result?;
            }
            if tail.caster_bound { break; }
            tail.caster_bound = true;
            tail.remaining = self.modifier_engine.all_active_uids().into_iter().filter(|&uid| {
                self.modifier_engine.get_modifier(uid).is_some_and(|m| {
                    m.caster_id == tail.owner && m.behavior_flags.contains("RemoveWhenCasterDead")
                })
            }).collect();
        }
        self.added_abilities.retain(|(owner, _)| owner != &tail.owner);
        self.active_bp_features.retain(|_, (o, _)| o != &tail.owner);
        Ok(())
    }

    pub fn strip_for_deathrattle_with_lifecycle(&mut self, owner_id: &str) -> Result<(), String> {
        if self
            .modifier_engine
            .has_behavior_flag(owner_id, "KeepAllModifierOnDeathRattle", None)
        {
            return Ok(());
        }
        let to_strip: Vec<u64> = self
            .modifier_engine
            .get_owner_modifier_uids(owner_id, None)
            .into_iter()
            .filter(|&u| {
                self.modifier_engine.get_modifier(u).is_some_and(|m| {
                    !m.behavior_flags.contains("KeepOnDeathrattle")
                        && !m.behavior_flags.contains("Deathrattle")
                })
            })
            .collect();
        for uid in to_strip {
            self.destroy_modifier_with_lifecycle(uid)?;
        }
        if let Some(e) = self.get_entity_mut(owner_id) {
            e.deathrattle_stripped = true;
        }
        Ok(())
    }


    pub fn defer_insert_death_if_needed(&mut self, tid: &str, killer_id: &str) -> bool {
        let (is_enemy, in_limbo, already_deferred) = match self.get_entity(tid) {
            Some(e) => (
                e.is_enemy,
                e.in_deathrattle_limbo,
                !e.deferred_insert_death_killer.is_empty(),
            ),
            None => return false,
        };
        if !is_enemy || in_limbo {
            return false;
        }
        let has_elation = self.has_pending_elation_insert();
        let has_non_limbo = self.has_pending_non_limbo_insert(tid);
        let do_defer = already_deferred || (!has_elation && has_non_limbo);
        if self.diag.trace_enabled && (has_non_limbo || already_deferred) {
            let mut qparts: Vec<String> = Vec::new();
            for it in &self.scheduler.staging_intents {
                qparts.push(format!("stg:{}:{:?}", it.name, it.priority_key));
            }
            for it in &self.scheduler.immediate_queue {
                qparts.push(format!("imm:{}:{:?}", it.name, it.priority_key));
            }
            for it in &self.scheduler.reserved_queue {
                qparts.push(format!("res:{}:{:?}", it.name, it.priority_key));
            }
            let qsum = format!("in_el={} [{}]", self.in_elation_time, qparts.join(", "));
            self.diag.defer_kill_diag.push((
                self.current_av,
                tid.to_string(),
                killer_id.to_string(),
                has_elation,
                do_defer,
                qsum,
            ));
        }
        if do_defer {
            if !already_deferred {
                if let Some(e) = self.get_entity_mut(tid) {
                    e.deferred_insert_death_killer = if killer_id.is_empty() {
                        "__LEVEL__".to_string()
                    } else {
                        killer_id.to_string()
                    };
                }
            }
            return true;
        }
        false
    }

    pub(crate) fn has_enemy_cast_trigger_death_modifier(&self, owner_id: &str) -> bool {
        self.modifier_engine
            .get_owner_modifier_uids(owner_id, None)
            .into_iter()
            .any(|uid| {
                let Some(m) = self.modifier_engine.get_modifier(uid) else {
                    return false;
                };
                if m.destroyed {
                    return false;
                }
                let caster_is_enemy = self
                    .get_entity(&m.caster_id)
                    .is_some_and(|e| e.is_enemy);
                if !caster_is_enemy {
                    return false;
                }
                self.bundle
                    .lookup_modifier(&m.name, &m.ability_name)
                    .is_some_and(|def| def.callbacks_by_event.contains_key("OnTriggerDeath"))
            })
    }

    pub fn dispatch_listen_die_once(&mut self, dead_tid: &str, killer_id: &str) -> Result<(), String> {
        self.run_listen_die_once(dead_tid, killer_id, false).map_err(Stop::error)
    }

    fn run_listen_die_once(&mut self, dead_tid: &str, killer_id: &str, can_suspend: bool) -> RunResult {
        if let Some(e) = self.get_entity(dead_tid) {
            if e.listen_die_dispatched {
                return Ok(());
            }
        }
        if let Some(e) = self.get_entity_mut(dead_tid) {
            e.listen_die_dispatched = true;
        }
        let owned_parts: Vec<String> = self
            .entities
            .iter()
            .filter(|e| {
                e.is_body_part
                    && e.body_part_owner.as_deref() == Some(dead_tid)
                    && (e.current_hp > 0.0 || !e.is_unselectable)
            })
            .map(|e| e.name.clone())
            .collect();
        let owned_parts_any = !owned_parts.is_empty();
        for part_name in owned_parts {
            if let Some(pe) = self.get_entity_mut(&part_name) {
                pe.current_hp = 0.0;
                pe.is_unselectable = true;
            }
            self.ready_queue.retain(|n| n != &part_name);
            self.natural_due_names.remove(&part_name);
            self.destroy_all_modifiers_with_lifecycle(&part_name)?;
        }
        if owned_parts_any {
            self.sync_views();
        }
        let (dead_is_enemy, dead_is_memosprite, dead_master) = self
            .get_entity(dead_tid)
            .map(|e| (e.is_enemy, e.is_memosprite, e.master_name.clone().unwrap_or_default()))
            .unwrap_or((false, false, String::new()));
        if dead_is_memosprite {
            if self.has_enemy_cast_trigger_death_modifier(dead_tid) {
                let mut td_ctx = ExecutionContext::new(dead_tid, "");
                td_ctx.param_entity_id = Some(dead_tid.to_string());
                self.dispatch_event("OnTriggerDeath", Some(dead_tid), &mut td_ctx)?;
            } else if !dead_master.is_empty()
                && self.has_enemy_cast_trigger_death_modifier(&dead_master)
            {
                let mut td_ctx = ExecutionContext::new(&dead_master, "");
                td_ctx.param_entity_id = Some(dead_tid.to_string());
                self.dispatch_event("OnTriggerDeath", Some(&dead_master), &mut td_ctx)?;
            }
        } else if dead_is_enemy {
            let killer_info = if !killer_id.is_empty() {
                self.get_entity(killer_id)
                    .map(|e| (e.is_enemy, e.current_hp > 0.0 || e.is_infinite_hp))
            } else {
                None
            };
            let killer_has_enemy_td = !killer_id.is_empty()
                && self.has_enemy_cast_trigger_death_modifier(killer_id);
            if killer_info.is_some() && killer_has_enemy_td {
                let mut td_ctx = ExecutionContext::new(killer_id, "");
                td_ctx.param_entity_id = Some(dead_tid.to_string());
                self.dispatch_event("OnTriggerDeath", Some(killer_id), &mut td_ctx)?;
            } else if matches!(killer_info, Some((true, _))) {
                let mut td_ctx = ExecutionContext::new(killer_id, "");
                td_ctx.param_entity_id = Some(dead_tid.to_string());
                self.dispatch_event("OnTriggerDeath", Some(killer_id), &mut td_ctx)?;
            } else {
                if matches!(killer_info, Some((_, true))) {
                    let mut td_ctx = ExecutionContext::new(killer_id, "");
                    td_ctx.param_entity_id = Some(dead_tid.to_string());
                    self.dispatch_event("OnTriggerDeath", Some(killer_id), &mut td_ctx)?;
                }
                let fallback_ally = self
                    .entities
                    .iter()
                    .find(|e| {
                        !e.is_enemy
                            && e.current_hp > 0.0
                            && self.has_enemy_cast_trigger_death_modifier(&e.name)
                    })
                    .map(|e| e.name.clone());
                if let Some(ally_name) = fallback_ally {
                    let mut td_ctx = ExecutionContext::new(&ally_name, "");
                    td_ctx.param_entity_id = Some(dead_tid.to_string());
                    self.dispatch_event("OnTriggerDeath", Some(&ally_name), &mut td_ctx)?;
                }
            }
        }
        let mut die_ctx = ExecutionContext::new(dead_tid, "");
        die_ctx.param_entity_id = Some(dead_tid.to_string());
        die_ctx.param_entity2_id = Some(killer_id.to_string());
        self.run_event("OnListenCharacterDie", None, None, &mut die_ctx, can_suspend)
    }

    pub fn finalize_deferred_insert_death(&mut self, tid: &str) -> Result<(), String> {
        let killer_id = match self.get_entity(tid) {
            Some(e) if !e.deferred_insert_death_killer.is_empty() => {
                e.deferred_insert_death_killer.clone()
            }
            _ => return Ok(()),
        };
        if self.has_pending_non_limbo_insert(tid) {
            return Ok(());
        }
        if let Some(e) = self.get_entity_mut(tid) {
            e.deferred_insert_death_killer.clear();
            if e.current_hp > 0.0 || e.is_infinite_hp {
                return Ok(());
            }
        }
        if !self.pending_dying_entities.iter().any(|(d, _)| d == tid) {
            self.pending_dying_entities.push((tid.to_string(), killer_id));
        }
        for dead_tid in self.drain_dying_entities()? {
            let still_dead = self
                .get_entity(&dead_tid)
                .is_some_and(|e| e.current_hp <= 0.0 && !e.is_infinite_hp && !e.in_deathrattle_limbo);
            if still_dead {
                self.destroy_all_modifiers_with_lifecycle(&dead_tid)?;
            }
        }
        Ok(())
    }

    /// Official `_MakeLimboEntitiesDie` (RVA 0xFCC2F10) re-entrancy wrapper:
    /// guards with `in_make_limbo_die` (+0x38E) and loops while
    /// `limbo_die_rerun_requested` (+0x2A8) is set.
    pub(crate) fn make_limbo_entities_die(&mut self) -> Result<(), String> {
        if self.in_make_limbo_die {
            self.limbo_die_rerun_requested = true;
            return Ok(());
        }
        loop {
            self.in_make_limbo_die = true;
            self.limbo_die_rerun_requested = false;
            let res = (|| -> Result<(), String> {
                self.flush_pending_limbo()?;
                if !self.pending_dying_entities.is_empty() {
                    self.drain_dying_entities()?;
                }
                Ok(())
            })();
            self.in_make_limbo_die = false;
            res?;
            if !self.limbo_die_rerun_requested {
                break;
            }
        }
        Ok(())
    }

    pub fn finalize_limbo_entity(&mut self, tid: &str) -> Result<(), String> {
        self.finalize_limbo_at_draw(tid, false).map(|_| ())
    }

    pub(crate) fn finalize_limbo_at_draw(
        &mut self, tid: &str, can_suspend: bool,
    ) -> Result<Option<AbilityContinuation>, String> {
        let deathrattle = self.get_entity(tid).is_some_and(|e| e.in_deathrattle_limbo);
        let (was_deferred_die, killer_id, is_memosprite) = if let Some(e) = self.get_entity_mut(tid) {
            let wd = e.deferred_listen_die;
            let kl = std::mem::take(&mut e.deferred_listen_die_killer);
            let is_ms = e.is_memosprite;
            e.deferred_listen_die = false;
            e.current_hp = 0.0;
            e.in_deathrattle_limbo = false;
            e.elation_insert_limbo = false;
            e.die_immediately_after_deathrattle = false;
            e.pending_deathrattle_actions = 0;
            e.locked_hp_thresholds.clear();
            (wd, kl, is_ms)
        } else {
            (false, String::new(), false)
        };
        if was_deferred_die && deathrattle {
            let mut ctx = ExecutionContext::new(tid, "");
            ctx.param_entity_id = Some(killer_id.clone());
            let mut result = self.run_event("OnBeforeDying", Some(tid), None, &mut ctx, can_suspend);
            if let Err(Stop::Paused(p)) = &mut result {
                p.push_limbo_cleanup(tid, is_memosprite, Some(killer_id.clone()));
            }
            if result.is_err() {
                return AbilityContinuation::from_result(result);
            }
        }
        AbilityContinuation::from_result(self.finish_limbo_cleanup(
            tid, is_memosprite, was_deferred_die.then_some(killer_id), can_suspend,
        ))
    }

    pub(in crate::vm) fn finish_limbo_cleanup(
        &mut self, tid: &str, is_memosprite: bool, killer: Option<String>, can_suspend: bool,
    ) -> RunResult {
        if let Some(killer) = killer {
            let mut result = self.run_listen_die_once(tid, &killer, can_suspend);
            if let Err(Stop::Paused(p)) = &mut result {
                // Listeners read the dead entity's modifiers until the last callback returns.
                p.push_limbo_cleanup(tid, is_memosprite, None);
            }
            result?;
        }
        let mut result = self.run_death_modifiers(tid, can_suspend);
        if is_memosprite {
            if let Err(Stop::Paused(p)) = &mut result {
                p.push_attack_deaths(Some(tid.to_owned()), Vec::new(), false);
            } else if result.is_ok() && self.current_turn_entity.as_deref() == Some(tid) {
                self.current_turn_entity = None;
            }
        }
        result
    }
}
