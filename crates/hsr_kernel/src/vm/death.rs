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
    #[serde(default)]
    pending_part_teardown: Option<(String, String)>,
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
            if let Some((dead_tid, killer_id)) = batch.pending_part_teardown.take() {
                self.teardown_owned_body_parts(&dead_tid, &killer_id)?;
            }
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
                batch.pending_part_teardown = Some((tid.clone(), killer.clone()));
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
        if self.get_entity(&tail.owner).is_some_and(|e| {
            e.current_hp <= 0.0 && !e.is_infinite_hp && e.listen_die_dispatched
        }) {
            self.teardown_owned_body_parts(&tail.owner, "")?;
        }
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
        self.run_listen_die_once(dead_tid, killer_id, false)
            .map_err(Stop::error)?;
        self.teardown_owned_body_parts(dead_tid, killer_id)
    }

    fn teardown_owned_body_parts(&mut self, dead_tid: &str, killer_id: &str) -> Result<(), String> {
        let owned_parts: Vec<String> = self
            .entities
            .iter()
            .filter(|e| {
                e.is_body_part
                    && e.body_part_owner.as_deref() == Some(dead_tid)
                    && (e.current_hp > 0.0
                        || e.is_infinite_hp
                        || !e.is_unselectable
                        || !e.listen_die_dispatched
                        || e.deferred_listen_die
                        || e.death_state() != crate::entity::DeathState::Dead)
            })
            .map(|e| e.name.clone())
            .collect();
        if owned_parts.is_empty() {
            return Ok(());
        }
        // Collapse all owned parts simultaneously and clear any pending limbo or
        // deferred-death state before dispatching their death notifications.
        let mut part_killers: Vec<(String, String)> = Vec::with_capacity(owned_parts.len());
        for part_name in owned_parts {
            let mut part_killer = killer_id.to_string();
            if let Some(pe) = self.get_entity_mut(&part_name) {
                let deferred_die_killer = std::mem::take(&mut pe.deferred_listen_die_killer);
                let deferred_insert_killer = std::mem::take(&mut pe.deferred_insert_death_killer);
                if !deferred_die_killer.is_empty() {
                    part_killer = deferred_die_killer;
                } else if !deferred_insert_killer.is_empty() {
                    part_killer = deferred_insert_killer;
                }
                pe.current_hp = 0.0;
                pe.is_infinite_hp = false;
                pe.is_unselectable = true;
                pe.vm_limbo_pending = false;
                pe.vm_phase_change_pending = false;
                pe.clear_limbo_flags();
                pe.deferred_listen_die = false;
                pe.locked_hp_thresholds.clear();
            }
            self.ready_queue.retain(|n| n != &part_name);
            self.natural_due_names.remove(&part_name);
            self.pending_dying_entities.retain(|(n, _)| n != &part_name);
            self.pending_limbo_after_dying
                .retain(|(n, _)| n != &part_name);
            self.pending_skip_dead_enemies
                .retain(|(n, _)| n != &part_name);
            self.active_deathrattle_entities.remove(&part_name);
            part_killers.push((part_name, part_killer));
        }
        self.sync_views();
        // Dispatch each part's OnTriggerDeath/OnListenCharacterDie while its own
        // modifiers remain inspectable, temporarily detaching the already-dead
        // owner's modifiers so dead-owner part listeners do not misfire before
        // finalize_attack_deaths destroys them.
        let detached_owner_mods: Vec<(u64, bool)> = self
            .modifier_engine
            .get_owner_modifier_uids(dead_tid, None)
            .into_iter()
            .filter_map(|uid| {
                let m = self.modifier_engine.get_modifier_mut(uid)?;
                if m.destroyed {
                    return None;
                }
                let prev = m.stats_detached;
                m.stats_detached = true;
                Some((uid, prev))
            })
            .collect();
        let mut notify_res = Ok(());
        for (part_name, part_killer) in &part_killers {
            if let Err(err) = self.dispatch_listen_die_once(part_name, part_killer) {
                notify_res = Err(err);
                break;
            }
        }
        for (uid, prev) in detached_owner_mods {
            if let Some(m) = self.modifier_engine.get_modifier_mut(uid) {
                if !m.destroyed {
                    m.stats_detached = prev;
                }
            }
        }
        notify_res?;
        for (part_name, _) in &part_killers {
            self.destroy_all_modifiers_with_lifecycle(part_name)?;
        }
        self.sync_views();
        Ok(())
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
                // Keep `Some(killer)` so resume tears down owned body parts with the exact
                // killer before `run_death_modifiers`; `run_listen_die_once` is idempotent once
                // `listen_die_dispatched` is set.
                p.push_limbo_cleanup(tid, is_memosprite, Some(killer.clone()));
            }
            result?;
            self.teardown_owned_body_parts(tid, &killer)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::DeathState;
    use serde_json::json;

    #[test]
    fn owner_death_tears_down_alive_part_with_listen_die_before_cleanup_and_silences_dead_owner() {
        let mut world = BattleWorld::new();
        world.add_entity(Entity::new(EntityId(1), "Ally", 100.0, 1000.0, false));
        let mut boss = Entity::new(EntityId(10), "Boss", 100.0, 1000.0, true);
        boss.current_hp = 0.0;
        world.add_entity(boss);

        let mut part = Entity::new(EntityId(11), "Boss_Part", 100.0, 500.0, true);
        part.is_body_part = true;
        part.body_part_owner = Some("Boss".to_string());
        part.locked_hp_thresholds.insert("lock".to_string(), 1.0);
        world.add_entity(part);

        // Tag modifier on Boss_Part (must still be present during Boss_Part's OnListenCharacterDie,
        // and removed afterwards).
        world
            .bundle_mut()
            .load_global_modifier_value("PartTagMod", &json!({}));
        // Caster-bound modifier cast by Boss_Part onto Ally (must be removed during part teardown).
        world.bundle_mut().load_global_modifier_value(
            "PartAuraOnAlly",
            &json!({ "BehaviorFlagList": ["RemoveWhenCasterDead"] }),
        );
        // Ally observer: counts OnListenCharacterDie events, checks PartTagMod visibility on the
        // dying part, and counts OnTriggerDeath on Ally.
        world.bundle_mut().load_global_modifier_value(
            "AllyDeathObserver",
            &json!({
                "_CallbackList": [
                    {
                        "Event": "OnListenCharacterDie",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                                "TargetType": { "Alias": "ModifierOwnerEntity" },
                                "DynamicKey": { "Value": "TotalDieCount" },
                                "ContextScope": "TargetEntity",
                                "Value": { "FixedValue": { "Value": 1 } }
                            },
                            {
                                "$type": "RPG.GameCore.PredicateTaskList",
                                "Predicate": {
                                    "$type": "RPG.GameCore.ByIsContainModifier",
                                    "TargetType": { "Alias": "ParamEntity" },
                                    "ModifierName": { "Value": "PartTagMod" }
                                },
                                "SuccessTaskList": [{
                                    "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                                    "TargetType": { "Alias": "ModifierOwnerEntity" },
                                    "DynamicKey": { "Value": "SawPartTagOnDie" },
                                    "ContextScope": "TargetEntity",
                                    "Value": { "FixedValue": { "Value": 1 } }
                                }]
                            }
                        ]
                    },
                    {
                        "Event": "OnTriggerDeath",
                        "CallbackConfig": [{
                            "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                            "TargetType": { "Alias": "ModifierOwnerEntity" },
                            "DynamicKey": { "Value": "AllyTriggerDeath" },
                            "ContextScope": "TargetEntity",
                            "Value": { "FixedValue": { "Value": 1 } }
                        }]
                    }
                ]
            }),
        );
        // Boss-owned part-death listener (models AML_Boss ListenAllPartDie / DawnsEye BreakController):
        // must NOT fire during Boss's own OnListenCharacterDie (parts still alive -> AllTeammate > 0)
        // and must NOT fire during Boss_Part's teardown OnListenCharacterDie (Boss mods detached).
        world.bundle_mut().load_global_modifier_value(
            "BossListenAllPartDie",
            &json!({
                "_CallbackList": [{
                    "Event": "OnListenCharacterDie",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.PredicateTaskList",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByCompareCharacterNumber",
                            "TargetType": { "Alias": "AllTeammate" },
                            "CompareType": "Equal",
                            "CompareNumber": { "FixedValue": { "Value": 0 } }
                        },
                        "SuccessTaskList": [{
                            "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                            "TargetType": { "Alias": "ModifierOwnerEntity" },
                            "DynamicKey": { "Value": "DeadBossMisfired" },
                            "ContextScope": "TargetEntity",
                            "Value": { "FixedValue": { "Value": 1 } }
                        }]
                    }]
                }]
            }),
        );
        // Boss self-die modifier (models MMonster_AML_Boss_00_IF_Die_Camera): MUST still fire on
        // Boss's own OnListenCharacterDie.
        world.bundle_mut().load_global_modifier_value(
            "BossDieCamera",
            &json!({
                "_CallbackList": [{
                    "Event": "OnListenCharacterDie",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.PredicateTaskList",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByIsContainModifier",
                            "TargetType": { "Alias": "ParamEntity" },
                            "ModifierName": { "Value": "BossDieCamera" }
                        },
                        "SuccessTaskList": [{
                            "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                            "TargetType": { "Alias": "ModifierOwnerEntity" },
                            "DynamicKey": { "Value": "BossCameraFired" },
                            "ContextScope": "TargetEntity",
                            "Value": { "FixedValue": { "Value": 1 } }
                        }]
                    }]
                }]
            }),
        );

        world
            .grant_modifier_simple("Boss_Part", "Boss_Part", "PartTagMod")
            .unwrap();
        world
            .grant_modifier_simple("Ally", "Boss_Part", "PartAuraOnAlly")
            .unwrap();
        world
            .grant_modifier_simple("Ally", "Ally", "AllyDeathObserver")
            .unwrap();
        world
            .grant_modifier_simple("Boss", "Boss", "BossListenAllPartDie")
            .unwrap();
        world
            .grant_modifier_simple("Boss", "Boss", "BossDieCamera")
            .unwrap();

        world.ready_queue.push("Boss_Part".to_string());
        world.natural_due_names.insert("Boss_Part".to_string());
        world
            .pending_dying_entities
            .push(("Boss".to_string(), "Ally".to_string()));
        world
            .pending_limbo_after_dying
            .push(("Boss_Part".to_string(), "Ally".to_string()));
        world
            .pending_skip_dead_enemies
            .push(("Boss_Part".to_string(), "Ally".to_string()));

        // Settle through the normal dying batch + finalize_attack_deaths path.
        world.settle_attack_boundary().unwrap();

        let part_after = world.get_entity("Boss_Part").unwrap();
        assert_eq!(part_after.current_hp, 0.0);
        assert!(part_after.is_unselectable);
        assert!(part_after.listen_die_dispatched);
        assert!(!part_after.deferred_listen_die);
        assert_eq!(part_after.death_state(), DeathState::Dead);
        assert!(part_after.locked_hp_thresholds.is_empty());

        // Queues and part modifiers (including RemoveWhenCasterDead on Ally) are cleaned up.
        assert!(!world.ready_queue.iter().any(|n| n == "Boss_Part"));
        assert!(!world.natural_due_names.contains("Boss_Part"));
        assert!(world.pending_dying_entities.is_empty());
        assert!(world.pending_limbo_after_dying.is_empty());
        assert!(world.pending_skip_dead_enemies.is_empty());
        assert!(world
            .modifier_engine
            .get_owner_modifier_uids("Boss_Part", None)
            .is_empty());
        assert!(!world
            .modifier_engine
            .has_modifier("Ally", "PartAuraOnAlly", None));

        // Event semantics: Boss + Boss_Part both dispatched OnListenCharacterDie & OnTriggerDeath,
        // PartTagMod was inspectable during Boss_Part's OnListenCharacterDie, BossDieCamera fired,
        // and BossListenAllPartDie never misfired on the dead Boss.
        assert_eq!(
            world
                .entity_dynamics
                .get_str("Ally", dotnet_hash("TotalDieCount")),
            Some(2.0)
        );
        assert_eq!(
            world
                .entity_dynamics
                .get_str("Ally", dotnet_hash("SawPartTagOnDie")),
            Some(1.0)
        );
        assert_eq!(
            world
                .entity_dynamics
                .get_str("Ally", dotnet_hash("AllyTriggerDeath")),
            Some(2.0)
        );
        assert_eq!(
            world
                .entity_dynamics
                .get_str("Boss", dotnet_hash("BossCameraFired")),
            Some(1.0)
        );
        assert_eq!(
            world
                .entity_dynamics
                .get_str("Boss", dotnet_hash("DeadBossMisfired")),
            None
        );
    }

    #[test]
    fn owner_death_clears_unselectable_limbo_and_deferred_insert_parts_without_double_fire() {
        let mut world = BattleWorld::new();
        world.add_entity(Entity::new(EntityId(1), "AllyA", 100.0, 1000.0, false));
        world.add_entity(Entity::new(EntityId(2), "AllyB", 100.0, 1000.0, false));

        let mut boss = Entity::new(EntityId(10), "Boss", 100.0, 1000.0, true);
        boss.current_hp = 0.0;
        world.add_entity(boss);

        // Part 1: already at 0 HP and already is_unselectable=true, stuck in DeathrattleLimbo
        // with deferred_listen_die (e.g. AML_Boss_00_Part1/Part3 in 420291).
        let mut limbo_part = Entity::new(EntityId(11), "LimboPart", 100.0, 500.0, true);
        limbo_part.is_body_part = true;
        limbo_part.body_part_owner = Some("Boss".to_string());
        limbo_part.current_hp = 0.0;
        limbo_part.is_unselectable = true;
        limbo_part.in_deathrattle_limbo = true;
        limbo_part.deferred_listen_die = true;
        limbo_part.deferred_listen_die_killer = "AllyA".to_string();
        limbo_part.pending_deathrattle_actions = 1;
        limbo_part.die_immediately_after_deathrattle = true;
        world.add_entity(limbo_part);

        // Part 2: already at 0 HP and is_unselectable=true, waiting in DeferredInsertDeath.
        let mut insert_part = Entity::new(EntityId(12), "InsertPart", 100.0, 500.0, true);
        insert_part.is_body_part = true;
        insert_part.body_part_owner = Some("Boss".to_string());
        insert_part.current_hp = 0.0;
        insert_part.is_unselectable = true;
        insert_part.deferred_insert_death_killer = "AllyA".to_string();
        world.add_entity(insert_part);

        // Part 3: already confirmed dead earlier (listen_die_dispatched=true) with
        // is_unselectable=false; must become unselectable without double-firing OnListenCharacterDie.
        let mut dead_part = Entity::new(EntityId(13), "AlreadyDeadPart", 100.0, 500.0, true);
        dead_part.is_body_part = true;
        dead_part.body_part_owner = Some("Boss".to_string());
        dead_part.current_hp = 0.0;
        dead_part.is_unselectable = false;
        dead_part.listen_die_dispatched = true;
        world.add_entity(dead_part);

        world.bundle_mut().load_global_modifier_value(
            "CountTriggerDeath",
            &json!({
                "_CallbackList": [{
                    "Event": "OnTriggerDeath",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                        "TargetType": { "Alias": "ModifierOwnerEntity" },
                        "DynamicKey": { "Value": "TDCount" },
                        "ContextScope": "TargetEntity",
                        "Value": { "FixedValue": { "Value": 1 } }
                    }]
                }]
            }),
        );
        world.bundle_mut().load_global_modifier_value(
            "CountListenDie",
            &json!({
                "_CallbackList": [{
                    "Event": "OnListenCharacterDie",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                        "TargetType": { "Alias": "ModifierOwnerEntity" },
                        "DynamicKey": { "Value": "DieCount" },
                        "ContextScope": "TargetEntity",
                        "Value": { "FixedValue": { "Value": 1 } }
                    }]
                }]
            }),
        );
        world
            .grant_modifier_simple("AllyA", "AllyA", "CountTriggerDeath")
            .unwrap();
        world
            .grant_modifier_simple("AllyB", "AllyB", "CountTriggerDeath")
            .unwrap();
        world
            .grant_modifier_simple("AllyB", "AllyB", "CountListenDie")
            .unwrap();

        world.dispatch_listen_die_once("Boss", "AllyB").unwrap();

        for name in ["LimboPart", "InsertPart", "AlreadyDeadPart"] {
            let e = world.get_entity(name).unwrap();
            assert_eq!(e.current_hp, 0.0, "{name} current_hp");
            assert!(e.is_unselectable, "{name} is_unselectable");
            assert!(e.listen_die_dispatched, "{name} listen_die_dispatched");
            assert!(!e.deferred_listen_die, "{name} deferred_listen_die");
            assert!(e.deferred_listen_die_killer.is_empty(), "{name} die killer");
            assert!(
                e.deferred_insert_death_killer.is_empty(),
                "{name} insert killer"
            );
            assert_eq!(e.death_state(), DeathState::Dead, "{name} death_state");
        }
        // Deferred killers on LimboPart and InsertPart are preserved (AllyA x2),
        // while Boss attributes OnTriggerDeath to AllyB (x1).
        assert_eq!(
            world
                .entity_dynamics
                .get_str("AllyA", dotnet_hash("TDCount")),
            Some(2.0)
        );
        assert_eq!(
            world
                .entity_dynamics
                .get_str("AllyB", dotnet_hash("TDCount")),
            Some(1.0)
        );
        // Total OnListenCharacterDie = Boss + LimboPart + InsertPart (3), NOT AlreadyDeadPart.
        assert_eq!(
            world
                .entity_dynamics
                .get_str("AllyB", dotnet_hash("DieCount")),
            Some(3.0)
        );
    }

    #[test]
    fn finalize_limbo_pause_in_listen_die_preserves_killer_and_matches_direct_parity() {
        let mut base = BattleWorld::new();
        base.set_free_run_rng_seed(Some(71));
        base.add_entity(Entity::new(EntityId(1), "AllyA", 100.0, 1000.0, false));
        base.add_entity(Entity::new(EntityId(2), "AllyB", 100.0, 1000.0, false));

        let mut boss = Entity::new(EntityId(10), "Boss", 100.0, 1000.0, true);
        boss.current_hp = 0.0;
        boss.in_deathrattle_limbo = true;
        boss.deferred_listen_die = true;
        boss.deferred_listen_die_killer = "AllyA".to_string();
        base.add_entity(boss);

        let mut part = Entity::new(EntityId(11), "Boss_Part", 100.0, 500.0, true);
        part.is_body_part = true;
        part.body_part_owner = Some("Boss".to_string());
        base.add_entity(part);

        base.bundle_mut()
            .load_global_modifier_value("BossTag", &json!({}));
        base.bundle_mut()
            .load_global_modifier_value("PartTag", &json!({}));
        base.bundle_mut().load_global_modifier_value(
            "StochasticOnBossDie",
            &json!({
                "_CallbackList": [
                    {
                        "Event": "OnListenCharacterDie",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.PredicateTaskList",
                                "Predicate": {
                                    "$type": "RPG.GameCore.ByIsContainModifier",
                                    "TargetType": { "Alias": "ParamEntity" },
                                    "ModifierName": { "Value": "BossTag" }
                                },
                                "SuccessTaskList": [{
                                    "$type": "RPG.GameCore.Retarget",
                                    "TargetType": { "Alias": "AllLightTeam" },
                                    "ByRandom": true,
                                    "MaxNumber": { "FixedValue": { "Value": 1 } },
                                    "TaskList": [{
                                        "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                                        "TargetType": { "Alias": "ParamEntity" },
                                        "DynamicKey": { "Value": "PickedOnBossDie" },
                                        "ContextScope": "TargetEntity",
                                        "Value": { "FixedValue": { "Value": 1 } }
                                    }]
                                }]
                            },
                            {
                                "$type": "RPG.GameCore.PredicateTaskList",
                                "Predicate": {
                                    "$type": "RPG.GameCore.ByIsContainModifier",
                                    "TargetType": { "Alias": "ParamEntity" },
                                    "ModifierName": { "Value": "PartTag" }
                                },
                                "SuccessTaskList": [{
                                    "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                                    "TargetType": { "Alias": "ModifierOwnerEntity" },
                                    "DynamicKey": { "Value": "SawPartDieWithTag" },
                                    "ContextScope": "TargetEntity",
                                    "Value": { "FixedValue": { "Value": 1 } }
                                }]
                            }
                        ]
                    },
                    {
                        "Event": "OnTriggerDeath",
                        "CallbackConfig": [{
                            "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                            "TargetType": { "Alias": "ModifierOwnerEntity" },
                            "DynamicKey": { "Value": "AllyATriggerDeath" },
                            "ContextScope": "TargetEntity",
                            "Value": { "FixedValue": { "Value": 1 } }
                        }]
                    }
                ]
            }),
        );
        base.bundle_mut().load_global_modifier_value(
            "BossDeadPartGuard",
            &json!({
                "_CallbackList": [{
                    "Event": "OnListenCharacterDie",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.PredicateTaskList",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByIsContainModifier",
                            "TargetType": { "Alias": "ParamEntity" },
                            "ModifierName": { "Value": "PartTag" }
                        },
                        "SuccessTaskList": [{
                            "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                            "TargetType": { "Alias": "ModifierOwnerEntity" },
                            "DynamicKey": { "Value": "DeadBossMisfired" },
                            "ContextScope": "TargetEntity",
                            "Value": { "FixedValue": { "Value": 1 } }
                        }]
                    }]
                }]
            }),
        );

        base.grant_modifier_simple("Boss", "Boss", "BossTag")
            .unwrap();
        base.grant_modifier_simple("Boss", "Boss", "BossDeadPartGuard")
            .unwrap();
        base.grant_modifier_simple("Boss_Part", "Boss_Part", "PartTag")
            .unwrap();
        base.grant_modifier_simple("AllyA", "AllyA", "StochasticOnBossDie")
            .unwrap();

        let mut direct = base.clone();
        direct.finalize_limbo_entity("Boss").unwrap();

        let mut paused = base;
        paused.pause_retargets(true).unwrap();
        let mut cont = paused.finalize_limbo_at_draw("Boss", true).unwrap();
        assert!(cont.is_some(), "expected pause on stochastic Retarget");
        assert!(paused.pending_random().is_some());
        // While paused mid-OnListenCharacterDie, Boss's modifiers remain live and Boss_Part
        // has not been torn down yet.
        assert!(paused.modifier_engine.has_modifier("Boss", "BossTag", None));
        assert_eq!(paused.get_entity("Boss_Part").unwrap().current_hp, 500.0);

        let mut stops = 0;
        while cont.is_some() {
            let point = paused.pending_random().unwrap();
            stops += 1;
            paused.resume_ability(&mut cont, &point.id, None).unwrap();
        }
        assert_eq!(stops, 1);
        assert!(paused.pending_random().is_none());

        // Bit-for-bit parity between paused resume and direct execution:
        // AllyA receives OnTriggerDeath for BOTH Boss and torn-down Boss_Part (2.0).
        for (label, w) in [("direct", &direct), ("paused", &paused)] {
            let part_after = w.get_entity("Boss_Part").unwrap();
            assert_eq!(part_after.current_hp, 0.0, "{label} part HP");
            assert!(part_after.is_unselectable, "{label} part unselectable");
            assert!(part_after.listen_die_dispatched, "{label} part listen_die");
            assert_eq!(
                part_after.death_state(),
                DeathState::Dead,
                "{label} part dead"
            );
            assert!(
                w.modifier_engine
                    .get_owner_modifier_uids("Boss", None)
                    .is_empty(),
                "{label} boss mods destroyed"
            );
            assert!(
                w.modifier_engine
                    .get_owner_modifier_uids("Boss_Part", None)
                    .is_empty(),
                "{label} part mods destroyed"
            );
            assert_eq!(
                w.entity_dynamics
                    .get_str("AllyA", dotnet_hash("AllyATriggerDeath")),
                Some(2.0),
                "{label} killer OnTriggerDeath preserved"
            );
            assert_eq!(
                w.entity_dynamics
                    .get_str("AllyA", dotnet_hash("SawPartDieWithTag")),
                Some(1.0),
                "{label} part tag visible on die"
            );
            assert_eq!(
                w.entity_dynamics
                    .get_str("Boss", dotnet_hash("DeadBossMisfired")),
                None,
                "{label} dead boss did not misfire"
            );
        }
        assert_eq!(paused.random_cursor(), direct.random_cursor());
        assert_eq!(paused.random_events(), direct.random_events());
        for ally in ["AllyA", "AllyB"] {
            assert_eq!(
                paused
                    .entity_dynamics
                    .get_str(ally, dotnet_hash("PickedOnBossDie")),
                direct
                    .entity_dynamics
                    .get_str(ally, dotnet_hash("PickedOnBossDie")),
                "{ally} PickedOnBossDie parity"
            );
        }
    }
}
