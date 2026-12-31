#![allow(unused_imports)]
use crate::damage::{calculate_damage, defense_multiplier, CritMode, DamageBreakdown, DamageInput};
use crate::entity::{Entity, EntityId};
use crate::expr::{dotnet_hash, eval_compiled_expr};
use crate::priority_table::{ActionKind, ActionScheduleCategory, DamageType};
use crate::scheduler::ActionScheduler;
use crate::sp::SkillPointManager;
use crate::status::{StatType, StatusCategory, StatusManager, StatusTagMask};
use crate::vm::executor::{
    resolve_custom_str, AvatarChangeBlueprint, BattleEventBlueprint, BattleEventSkillMeta,
    BattleWorld, CommonSkillDef, DamageEventRecord, ElationSkillSpec, PendingAfterAttack,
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

use crate::vm::executor::{RunResult, Stop};
use std::collections::VecDeque;

// Only a suspended hit owns a boxed frame. Split queues retain their unconsumed
// suffix: the front is not removed until its damage and callbacks have settled.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(in crate::vm) struct DamageFrame {
    scope: DamageScope,
    batch: DamageBatch,
    stage: DamageStage,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
enum DamageStage {
    #[default]
    Next,
    Prepare {
        task: std::sync::Arc<serde_json::Map<String, Value>>,
        step: PrepareStep,
    },
    Before(BeforeHit),
    PrimaryCrit(PreparedHit),
    PrimaryLanding { hit: PreparedHit, toughness: f64, landing: Landing },
    Breaking { hit: PreparedHit, landing: Landing, progress: BreakProgress },
    After(u8),
    Split,
    SplitBefore { input: DamageInput, has_weak: bool, parent: Box<ExecutionContext> },
    SplitCrit(DamageInput),
    SplitLanding(Landing),
    EnergyGranted,
    HitNotified,
    PriorAttackSettled(Vec<String>),
    AttackSettled,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
enum PrepareStep {
    Start,
    AttackData,
    Attack(f64),
    Listen(f64),
    DamageData,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct BeforeHit {
    next: u8,
    level: i32,
    enemy: bool,
    broken: bool,
    reduction: f64,
    barrier: bool,
    weak: bool,
    alive: bool,
    bypass: bool,
    break_effect_before_hit: f64,
    cutoff: Option<u64>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct DamageScope {
    targets: Vec<String>,
    attack_type: String,
    damage_data: Option<FxHashMap<String, f64>>,
    damage_meta: Option<FxHashMap<String, String>>,
    defender: Option<String>,
    tags: Vec<String>,
    param: Option<String>,
    param2: Option<String>,
    stack_len: usize,
    split_depth: usize,
    apc_depth: usize,
    hit_cutoff: Option<u64>,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct DamageBatch {
    targets: Vec<String>,
    attacker_id: String,
    prop_src_id: String,
    elem: String,
    atk_type: String,
    formula_type: String,
    final_formula: String,
    dmg_prop_name: String,
    extra_formula_type: String,
    explicit_stance_elem: Option<String>,
    is_elation: bool,
    is_true_dmg: bool,
    is_break_dmg: bool,
    is_additional_dmg: bool,
    is_dot_dmg: bool,
    is_indirect: bool,
    is_nonlethal: bool,
    is_phase1_pursued: bool,
    is_nested_sub: bool,
    is_primary_attack: bool,
    ignore_weakness: bool,
    attacker_is_enemy: bool,
    first_hit_atk_offset: f64,
    first_hit_dmg_boost_offset: f64,
    base_ddata: FxHashMap<String, f64>,
    hit_split: f64,
    raw_pct: f64,
    raw_val: f64,
    extra_pct: f64,
    stance_val: f64,
    sp_hit_ratio: f64,
    target_index: usize,
    total_captured: f64,
    any_alive_target_hit: bool,
    last_attacker_is_enemy: bool,
    deferred_splits: VecDeque<(VecDeque<String>, DamageInput)>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct PreparedHit {
    input: DamageInput,
    target_was_alive: bool,
    prev_hit_cutoff: Option<u64>,
    bh_delta: Option<BreakEffectBeforeHitDelta>,
    split_entries: Vec<(Vec<String>, f64)>,
    eff_mult: f64,
    eff_flat: f64,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct BarBreak {
    overflow: f64,
    red: bool,
    sub: bool,
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
enum BreakStep {
    Before,
    FlushBefore,
    Damage,
    Listen,
    FlushAfter,
    EnterRed,
    Finish,
}

// The current bar is already depleted. The next step may be before or after damage.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct BreakProgress {
    step: BreakStep,
    iteration: usize,
    bar: BarBreak,
    remaining: f64,
    order: u64,
    normal_broken: bool,
    damage: f64,
}

/// Attacker raw BreakEffect delta (`raw_hi - raw_lo`) captured across the
/// `OnBeforeHit*` / `OnBeforeBeingHit*` delayed-add window so Weakness Break
/// excludes attacker changes from that window in raw space before single plain
/// adsorption.
///
/// Matches native `OuterOrchestrator` (`0xD36E090`): `PushModifierDelayedAdd`
/// (`[comp+0x280]++`) is applied to attacker (`0xD36E737`) and defender
/// (`0xD36E73E`) right before `OnBeforeHit*` (after Prepare-phase events
/// 22..25) and flushed only after `0xD3717F0` (including `TryEnterBreakState`
/// and break damage) returns; a memosprite's master is not delayed.
#[derive(Debug, Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct BreakEffectBeforeHitDelta {
    pub attacker_raw_delta: f64,
}

// All hooks in these stages have already been dispatched. Only the stored
// suffix may run on return, even if a listener altered the target or its buffs.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct ShieldLoss {
    absorbed: f64,
    remaining: f64,
    team: bool,
    depleted: Option<Vec<u64>>,
    team_uids: Option<VecDeque<u64>>,
    depleted_team: Option<u64>,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct HpLoss {
    mortal_sent: bool,
    floor: f64,
    locked: bool,
    watch_overflow: bool,
    applied: bool,
    actual: f64,
    negative: f64,
    dead: bool,
    limbo: bool,
    notified: u8,
    shared_deaths: Vec<(String, u8)>,
}

impl HpLoss {
    fn valid(&self) -> bool {
        self.notified <= 5 && self.shared_deaths.iter().all(|(_, next)| (2..=5).contains(next))
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Landing {
    damage: DamageBreakdown,
    split_barrier: Option<bool>,
    shield: ShieldLoss,
    single: Option<(u64, f64)>,
    team_blocks: Option<VecDeque<(u64, u64)>>,
    overflow: Option<f64>,
    captured: Option<f64>,
    main: Option<(String, HpLoss)>,
    hp: HpLoss,
}

impl Landing {
    fn valid(&self, split: bool) -> bool {
        self.split_barrier.is_some() == split && self.hp.valid()
            && self.main.as_ref().is_none_or(|(_, hp)| hp.valid())
    }

    fn new(damage: DamageBreakdown, split_barrier: Option<bool>) -> Self {
        Self {
            damage, split_barrier,
            shield: ShieldLoss { remaining: damage.final_damage, team: true, ..Default::default() },
            single: None, team_blocks: None,
            overflow: None, captured: None, main: None, hp: HpLoss::default(),
        }
    }
}

impl DamageFrame {
    pub(in crate::vm) fn valid(&self, crit: bool) -> bool {
        if self.batch.target_index >= self.batch.targets.len() { return false; }
        let split = self.batch.deferred_splits.front().is_some_and(|(ids, _)| !ids.is_empty());
        match &self.stage {
            DamageStage::Next | DamageStage::Split => false,
            DamageStage::Prepare { step, .. } => !crit && !matches!(step, PrepareStep::Start) && self.batch.target_index == 0,
            DamageStage::Before(hit) => !crit && (1..=9).contains(&hit.next),
            DamageStage::After(next) => !crit && (1..=7).contains(next),
            DamageStage::PrimaryCrit(_) => crit,
            DamageStage::SplitCrit(_) => crit && split,
            DamageStage::SplitBefore { .. } => !crit && split,
            DamageStage::SplitLanding(hit) => !crit && split && hit.valid(true),
            DamageStage::PrimaryLanding { landing, .. } => !crit && landing.valid(false),
            DamageStage::Breaking { landing, progress, .. } => {
                !crit && landing.valid(false) && progress.iteration < 8
                    && !matches!(progress.step, BreakStep::Before)
                    && (!progress.bar.sub || matches!(progress.step, BreakStep::Damage | BreakStep::Finish))
            }
            _ => !crit && self.batch.deferred_splits.is_empty(),
        }
    }
}

impl BattleWorld {
    /// Sync an entity's effective `shield` as the max `shield_value` across its active modifiers.
    pub fn sync_entity_shield(&mut self, entity_id: &str) {
        if entity_id.is_empty() || entity_id == "__LEVEL__" {
            return;
        }
        let max_sh = self
            .modifier_engine
            .owner_modifier_uids_slice(entity_id, None)
            .iter()
            .filter_map(|&uid| {
                let m = self.modifier_engine.get_modifier(uid)?;
                if m.destroyed { None } else { Some(m.shield_value) }
            })
            .fold(0.0_f64, f64::max);
        if let Some(e) = self.get_entity_mut(entity_id) {
            e.shield = max_sh.max(0.0);
        }
    }

    /// Absorb incoming damage against personal shield (updating active shield modifiers)
    /// and optionally against `__LIGHT_TEAM__` team shield modifiers.
    pub fn absorb_entity_shield(
        &mut self,
        tid: &str,
        raw_dmg: f64,
        allow_team_shield: bool,
    ) -> Result<(f64, f64), String> {
        let mut shield = ShieldLoss { remaining: raw_dmg, team: allow_team_shield, ..Default::default() };
        self.run_shield_loss(tid, &mut shield, false).map_err(Stop::error)?;
        Ok((shield.absorbed, shield.remaining))
    }

    fn run_shield_loss(&mut self, tid: &str, shield: &mut ShieldLoss, can_suspend: bool) -> RunResult {
        if shield.depleted.is_none() && shield.team_uids.is_none() {
            if shield.remaining <= 0. { return Ok(()) }
            let Some(entity) = self.get_entity(tid) else { return Ok(()) };
            shield.team &= !entity.is_enemy && !entity.is_countdown;
            let absorbed = entity.shield.min(shield.remaining);
            if absorbed > 0.0 {
                if let Some(e) = self.get_entity_mut(tid) {
                    e.shield = (e.shield - absorbed).max(0.0);
                }
                shield.remaining -= absorbed;
                shield.absorbed += absorbed;
                let mut depleted_uids: Vec<u64> = Vec::new();
                let mod_uids = self.modifier_engine.get_owner_modifier_uids(tid, None);
                for uid in mod_uids {
                    if let Some(m) = self.modifier_engine.get_modifier_mut_preserving_flags(uid) {
                        if !m.destroyed && m.shield_value > 0.0 {
                            let new_shd = (m.shield_value - absorbed).max(0.0);
                            m.shield_value = new_shd;
                            if new_shd <= 1e-9 {
                                m.shield_value = 0.0;
                                depleted_uids.push(uid);
                            }
                        }
                    }
                }
                let mut ev_ctx = ExecutionContext::new("", "");
                ev_ctx.param_entity_id = Some(tid.to_string());
                ev_ctx.change_value = -absorbed;
                shield.depleted = Some(depleted_uids);
                self.run_event("OnListenShieldChange", None, None, &mut ev_ctx, can_suspend)?;
            }
        }
        if let Some(depleted) = shield.depleted.take() {
            for uid in depleted { self.destroy_modifier_with_lifecycle(uid)?; }
            self.sync_entity_shield(tid);
        }
        if (shield.team && shield.remaining > 0.) || shield.team_uids.is_some() {
            let team = shield.team_uids.get_or_insert_with(|| {
                self.modifier_engine.get_owner_modifier_uids("__LIGHT_TEAM__", None).into()
            });
            loop {
                if let Some(uid) = shield.depleted_team.take() {
                    if let Some(m) = self.modifier_engine.get_modifier_mut_preserving_flags(uid) {
                        m.shield_value = 0.0;
                    }
                    self.destroy_modifier_with_lifecycle(uid)?;
                }
                if shield.remaining <= 0. { break; }
                let Some(uid) = team.pop_front() else { break };
                let Some((destroyed, cur_shd)) = self
                    .modifier_engine
                    .get_modifier(uid)
                    .map(|m| (m.destroyed, m.shield_value))
                else {
                    continue;
                };
                if destroyed || cur_shd <= 0.0 {
                    continue;
                }
                let t_abs = cur_shd.min(shield.remaining);
                if t_abs <= 0.0 {
                    continue;
                }
                let new_shd = (cur_shd - t_abs).max(0.0);
                if let Some(m) = self.modifier_engine.get_modifier_mut_preserving_flags(uid) {
                    m.shield_value = new_shd;
                }
                shield.absorbed += t_abs;
                shield.remaining -= t_abs;
                let mut ev_ctx = ExecutionContext::new("", "");
                ev_ctx.param_entity_id = Some("__LIGHT_TEAM__".to_string());
                ev_ctx.change_value = -t_abs;
                shield.depleted_team = (new_shd <= 1e-9).then_some(uid);
                self.run_event("OnListenShieldChange", None, None, &mut ev_ctx, can_suspend)?;
            }
        }
        Ok(())
    }

    pub fn intercept_single_block_damage(
        &mut self,
        target_id: &str,
        raw_dmg: f64,
        allow_overflow: bool,
    ) -> Result<(f64, Option<f64>), String> {
        self.run_single_block(target_id, raw_dmg, allow_overflow, &mut None, false)
            .map_err(Stop::error)
    }

    fn run_single_block(
        &mut self, target_id: &str, raw_dmg: f64, allow_overflow: bool,
        pending: &mut Option<(u64, f64)>, can_suspend: bool,
    ) -> Result<(f64, Option<f64>), Stop> {
        if raw_dmg <= 0.0 {
            return Ok((raw_dmg, None));
        }
        if pending.is_none() {
            let block = self
                .modifier_engine
                .owner_modifier_uids_slice(target_id, None)
                .iter()
                .find_map(|&uid| {
                    let m = self.modifier_engine.get_modifier(uid)?;
                    (m.single_block_cur > 0.0 && m.behavior_flags.contains("SingleBlock"))
                        .then_some((uid, m.single_block_cur))
                });
            let Some((uid, cur_shld)) = block else { return Ok((raw_dmg, None)) };
            let new_shld = (cur_shld - raw_dmg).max(0.0);
            if let Some(m) = self.modifier_engine.get_modifier_mut_preserving_flags(uid) {
                m.single_block_cur = new_shld;
                m.dynamic_values.insert(-276442507, new_shld);
            }
            let mut sb_ctx = ExecutionContext::new(target_id, "");
            sb_ctx.param_entity_id = Some(target_id.to_string());
            *pending = Some((uid, cur_shld));
            self.run_event("OnSingleBlockChange", Some(target_id), None, &mut sb_ctx, can_suspend)?;
        }
        let Some((uid, cur_shld)) = pending.take() else { return Ok((raw_dmg, None)) };
        let absorbed = cur_shld.min(raw_dmg);
        let mut overflow = if allow_overflow {
            (raw_dmg - absorbed).max(0.0)
        } else {
            0.0
        };
        if raw_dmg >= cur_shld {
            if self.diag.trace_enabled {
                self.diag.delay_diag.push((
                    self.current_av,
                    target_id.to_string(),
                    cur_shld,
                    overflow,
                    format!("sb_break(cur={cur_shld:.1},raw={raw_dmg:.1},ov={overflow:.1})"),
                    self.current_turn_entity.clone().unwrap_or_default(),
                    Vec::new(),
                ));
            }
            let mut break_overflow: Option<f64> = None;
            if overflow > 0.0 {
                if let Some(e) = self.get_entity_mut(target_id) {
                    let cur_hp = e.current_hp;
                    let hp_floor = e.min_locked_hp_floor();
                    if hp_floor > 0.0 && cur_hp >= hp_floor - 1e-6 && cur_hp - overflow < hp_floor {
                        overflow = (cur_hp - hp_floor).max(0.0);
                    }
                    if e.is_enemy && e.monster_phase.max(1) < e.max_phase.max(1) && cur_hp - overflow <= 0.0 {
                        e.vm_limbo_pending = true;
                        overflow = cur_hp.max(0.0);
                    }
                    e.current_hp = (cur_hp - overflow).max(0.0);
                }
                break_overflow = Some(overflow);
            }
            self.destroy_modifier_with_lifecycle(uid)?;
            return Ok((0.0, break_overflow));
        }
        Ok((overflow, None))
    }

    pub fn intercept_team_block_damage(&mut self, target_id: &str, mut raw_dmg: f64) -> Result<f64, String> {
        self.run_team_blocks(target_id, &mut raw_dmg, &mut None, false).map_err(Stop::error)?;
        Ok(raw_dmg)
    }

    fn run_team_blocks(
        &mut self, target_id: &str, raw_dmg: &mut f64,
        pending: &mut Option<VecDeque<(u64, u64)>>, can_suspend: bool,
    ) -> RunResult {
        if *raw_dmg <= 0. || (pending.is_none() && self.modifier_engine.team_block_count == 0) {
            return Ok(());
        }
        let uids = pending.get_or_insert_with(|| {
            let mut uids: Vec<(u64, u64)> = Vec::new();
            for &uid in &self.modifier_engine.team_block_uids {
                if let Some(m) = self.modifier_engine.by_uid.get(&uid) {
                    if m.team_block_cur > 0.0 && !m.destroyed && m.behavior_flags.contains("TeamBlock") {
                        uids.push((m.spawn_order, uid));
                    }
                }
            }
            uids.sort_by_key(|&(so, uid)| (so, uid));
            uids.into()
        });
        let team_block_hash = dotnet_hash("MDF_TeamBlockValue");
        while let Some((_, uid)) = uids.pop_front() {
            let Some(m) = self.modifier_engine.get_modifier(uid) else {
                continue;
            };
            let cur = m.team_block_cur;
            if cur <= 0.0 {
                continue;
            }
            let mut cb_ctx = ExecutionContext::new(&m.caster_id, &m.ability_name);
            cb_ctx.modifier_owner_id = Some(m.owner_id.clone());
            cb_ctx.modifier_uid = Some(uid);
            cb_ctx.param_entity_id = Some(target_id.to_string());
            if let Some(pred) = &m.team_block_predicate {
                if !eval_predicate(self, Some(pred), &cb_ctx)? {
                    continue;
                }
            }
            let eff_rate = m.team_block_rate.clamp(0.0, 1.0);
            let absorbed = cur.min(*raw_dmg * eff_rate);
            if absorbed > 0.0 {
                let owner_id = m.owner_id.clone();
                let new_val = (cur - absorbed).max(0.0);
                if let Some(m) = self.modifier_engine.get_modifier_mut_preserving_flags(uid) {
                    m.team_block_cur = new_val;
                    m.dynamic_values.insert(team_block_hash, new_val);
                }
                self.modifier_engine.invalidate_stat_cache(&owner_id);
                self.check_dynamic_value_changes(None, Some(uid), team_block_hash, cur, new_val)?;
                *raw_dmg -= absorbed;
                cb_ctx.change_value = -absorbed;
                self.run_event("OnModifierTeamBlockChange", Some(&owner_id), None, &mut cb_ctx, can_suspend)?;
                if *raw_dmg <= 0.0 {
                    break;
                }
            }
        }
        *raw_dmg = raw_dmg.max(0.0);
        Ok(())
    }

    pub(in crate::vm) fn apply_shared_loss(
        &mut self,
        main_id: &str,
        loss: f64,
        attacker_id: &str,
        attack_type: &str,
        nonlethal: bool,
    ) -> Result<f64, String> {
        self.apply_shared_loss_ex(
            main_id,
            loss,
            attacker_id,
            attack_type,
            nonlethal,
            true,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_shared_loss_ex(
        &mut self,
        main_id: &str,
        loss: f64,
        attacker_id: &str,
        attack_type: &str,
        nonlethal: bool,
        by_damage: bool,
        source_modifier_uid: Option<u64>,
    ) -> Result<f64, String> {
        let mut hp = HpLoss::default();
        self.run_shared_loss(
            main_id,
            loss,
            attacker_id,
            attack_type,
            nonlethal,
            by_damage,
            source_modifier_uid,
            &mut hp,
            false,
        )
        .map_err(Stop::error)?;
        Ok(hp.actual)
    }

    fn queue_hit_death(&mut self, tid: &str, attacker_id: &str) -> bool {
        let Some(e) = self.get_entity_mut(tid) else { return false };
        if e.current_hp > 0.0 || e.is_infinite_hp || e.in_attack_limbo || e.listen_die_dispatched {
            return false;
        }
        e.in_attack_limbo = true;
        self.pending_dying_entities.push((tid.to_owned(), attacker_id.to_owned()));
        true
    }

    // The hit owns the limbo notifications, not the later death settlement.
    fn run_hit_limbo(
        &mut self, tid: &str, attacker: &str, next: &mut u8, can_suspend: bool,
    ) -> RunResult {
        while *next < 5 {
            let (event, owner, param) = match *next {
                2 => ("OnTriggerLimbo", Some(attacker), tid),
                3 => ("OnBeingLimbo", Some(tid), attacker),
                _ => ("OnListenCharacterLimbo", None, tid),
            };
            *next += 1;
            let mut ctx = ExecutionContext::new(owner.unwrap_or(tid), "");
            ctx.param_entity_id = Some(param.to_owned());
            self.run_event(event, owner, None, &mut ctx, can_suspend)?;
        }
        Ok(())
    }

    fn enter_hit_limbo(&mut self, tid: &str, attacker: &str) -> Result<(), String> {
        if self.queue_hit_death(tid, attacker) {
            self.run_hit_limbo(tid, attacker, &mut 2, false).map_err(Stop::error)?;
        }
        Ok(())
    }

    fn sync_damaged_parts(&mut self, main: &str, attacker: &str) -> Result<(), String> {
        for part in self.update_shared_hp(main) {
            self.enter_hit_limbo(&part, attacker)?;
        }
        Ok(())
    }

    /// Resolve the active HP-shared main controller for `tid`, if `tid` is a
    /// sub-entity in `hp_shared_groups` and its main controller still owns the
    /// shared HP pool (alive, infinite HP, or awaiting phase/attack/deathrattle limbo).
    fn active_hp_shared_main(&self, tid: &str) -> Option<String> {
        let main_id = self.hp_shared_groups.get(tid)?;
        if main_id == tid {
            return None;
        }
        let main = self.get_entity(main_id)?;
        let active = main.current_hp > 0.0
            || main.is_infinite_hp
            || main.vm_limbo_pending
            || main.vm_phase_change_pending
            || main.in_attack_limbo
            || main.in_deathrattle_limbo;
        active.then(|| main_id.clone())
    }

    #[allow(clippy::too_many_arguments)]
    fn run_shared_loss(
        &mut self,
        main_id: &str,
        loss: f64,
        attacker_id: &str,
        attack_type: &str,
        is_nonlethal: bool,
        by_damage: bool,
        source_modifier_uid: Option<u64>,
        hp: &mut HpLoss,
        can_suspend: bool,
    ) -> RunResult {
        if !hp.applied {
            if !hp.mortal_sent {
                let should_fire_mortal = match self.get_entity(main_id) {
                    Some(main_ent)
                        if main_ent.current_hp > 0.0
                            && !main_ent.is_infinite_hp
                            && !main_ent.vm_phase_change_pending =>
                    {
                        let old_hp = main_ent.current_hp;
                        let phase_floor = if is_nonlethal { old_hp.min(1.0) } else { 0.0 };
                        let locked_floor = main_ent.min_locked_hp_floor();
                        !is_nonlethal
                            && phase_floor <= 0.0
                            && locked_floor <= 0.0
                            && main_ent.is_enemy
                            && !main_ent.is_infinite_hp
                            && loss > 0.0
                            && old_hp > 0.0
                            && old_hp - loss <= 0.0
                    }
                    Some(_) => return Ok(()),
                    None => false,
                };
                if should_fire_mortal {
                    let mut mortal_ctx = ExecutionContext::new(main_id, "");
                    mortal_ctx.param_entity_id = Some(attacker_id.to_string());
                    mortal_ctx.change_value = loss;
                    if by_damage {
                        mortal_ctx.current_attack_type = attack_type.to_string();
                        mortal_ctx
                            .param_flags
                            .push("IsHPChangeByDamage".to_string());
                    }
                    hp.mortal_sent = true;
                    self.run_event(
                        "OnBeforeMortallyWonded",
                        Some(main_id),
                        None,
                        &mut mortal_ctx,
                        can_suspend,
                    )?;
                }
            }
            hp.applied = true;
            let mut lock_hp_reached = false;
            if let Some(main_ent) = self.get_entity_mut(main_id) {
                if main_ent.current_hp <= 0.0
                    || main_ent.is_infinite_hp
                    || main_ent.vm_phase_change_pending
                {
                    return Ok(());
                }
                let was_alive = main_ent.current_hp > 0.0;
                let old_hp = main_ent.current_hp;
                let phase_floor = if is_nonlethal { old_hp.min(1.0) } else { 0.0 };
                let locked_floor = main_ent.min_locked_hp_floor();
                let mut eff_loss = loss;
                if locked_floor > 0.0
                    && old_hp >= locked_floor - 1e-6
                    && old_hp - eff_loss < locked_floor - 1e-6
                {
                    lock_hp_reached = true;
                    eff_loss = (old_hp - locked_floor).max(0.0);
                }
                if !is_nonlethal
                    && locked_floor <= 0.0
                    && phase_floor <= 0.0
                    && main_ent.is_enemy
                    && !main_ent.is_infinite_hp
                    && eff_loss > 0.0
                    && old_hp > 0.0
                    && old_hp - eff_loss <= 0.0
                    && main_ent.monster_phase.max(1) < main_ent.max_phase.max(1)
                {
                    main_ent.vm_limbo_pending = true;
                    hp.limbo = true;
                }
                let floor = locked_floor.max(phase_floor);
                main_ent.current_hp = (old_hp - eff_loss).max(floor);
                hp.actual = (old_hp - main_ent.current_hp).max(0.0);
                if was_alive
                    && main_ent.current_hp <= 0.0
                    && !main_ent.is_infinite_hp
                    && !main_ent.vm_limbo_pending
                {
                    hp.dead = true;
                }
            }
            if lock_hp_reached {
                let mut lock_ctx = ExecutionContext::new(main_id.to_owned(), "");
                lock_ctx.param_entity_id = Some(main_id.to_owned());
                self.run_event(
                    "OnLockHPThresholdReached",
                    Some(main_id),
                    None,
                    &mut lock_ctx,
                    can_suspend,
                )?;
            }
        }
        self.notify_hit_loss(
            main_id,
            attacker_id,
            attack_type,
            hp,
            true,
            by_damage,
            source_modifier_uid,
            can_suspend,
        )?;
        if hp.limbo {
            self.trigger_or_defer_limbo(main_id, attacker_id)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn notify_hit_loss(
        &mut self,
        tid: &str,
        attacker_id: &str,
        attack_type: &str,
        hp: &mut HpLoss,
        sync_parts: bool,
        by_damage: bool,
        source_modifier_uid: Option<u64>,
        can_suspend: bool,
    ) -> RunResult {
        let loss = if hp.actual > 0.0 {
            hp.actual
        } else {
            hp.negative
        };
        if loss <= 0.0 {
            return Ok(());
        }
        let hp_attacker = by_damage.then_some(attacker_id);
        if hp.notified == 0 {
            if hp.dead {
                hp.dead = self.queue_hit_death(tid, attacker_id);
            }
            if sync_parts && hp.actual > 0.0 {
                for part in self.update_shared_hp(tid) {
                    if self.queue_hit_death(&part, attacker_id) {
                        hp.shared_deaths.push((part, 2));
                    }
                }
            }
            hp.notified = 1;
            let mut hp_ctx = Self::hp_change_context(
                tid,
                -loss,
                hp_attacker,
                attack_type,
                by_damage,
                source_modifier_uid,
            );
            self.run_event("OnHPChange", Some(tid), None, &mut hp_ctx, can_suspend)?;
        }
        if hp.notified == 1 {
            hp.notified = 2;
            let mut listen_ctx =
                Self::listen_hp_context(tid, -loss, hp_attacker, attack_type, by_damage);
            self.run_event("OnListenHPChange", None, None, &mut listen_ctx, can_suspend)?;
        }
        if hp.dead {
            self.run_hit_limbo(tid, attacker_id, &mut hp.notified, can_suspend)?;
        }
        for (part, next) in &mut hp.shared_deaths {
            self.run_hit_limbo(part, attacker_id, next, can_suspend)?;
        }
        Ok(())
    }

    // Primary and split hits differ in single-block, mortal and death ordering.
    // Keep those branches explicit; both must resume after the last paid side effect.
    #[allow(clippy::too_many_arguments)]
    fn run_landing(
        &mut self, tid: &str, attacker_id: &str, attack_type: &str, nonlethal: bool,
        hit: &mut Landing, can_suspend: bool,
    ) -> RunResult {
        let split = hit.split_barrier.is_some();
        let is_nonlethal = !split && nonlethal;
        if hit.captured.is_none() {
            let shields_started = hit.shield.depleted.is_some() || hit.shield.team_uids.is_some();
            let infinite = !shields_started && hit.single.is_none() && hit.team_blocks.is_none()
                && self.get_entity(tid).is_none_or(|e| e.is_infinite_hp || e.vm_phase_change_pending);
            if infinite {
                hit.shield.remaining = 0.;
            } else {
                if hit.team_blocks.is_none() {
                    if !shields_started && !split {
                        (hit.shield.remaining, hit.overflow) = self.run_single_block(
                            tid, hit.damage.final_damage, true, &mut hit.single, can_suspend,
                        )?;
                    }
                    self.run_shield_loss(tid, &mut hit.shield, can_suspend)?;
                }
                if hit.shield.remaining > 0. {
                    self.run_team_blocks(tid, &mut hit.shield.remaining, &mut hit.team_blocks, can_suspend)?;
                } else {
                    hit.shield.remaining = 0.;
                }
            }
            let barrier = hit.split_barrier.unwrap_or_else(|| self.get_entity(tid).is_some_and(|e| e.barrier_guarded));
            hit.captured = Some(hit.overflow.unwrap_or_else(|| {
                if barrier { 0. } else { (hit.damage.final_damage - hit.shield.absorbed).max(0.) }
            }));
            if hit.shield.remaining > 0. {
                hit.main = self
                    .active_hp_shared_main(tid)
                    .map(|mid| (mid, HpLoss::default()));
            }
        }
        let hp = &mut hit.hp;
        if !hp.applied {
            if let Some((main, shared)) = &mut hit.main {
                self.run_shared_loss(
                    main,
                    hit.shield.remaining,
                    attacker_id,
                    if split { "" } else { attack_type },
                    is_nonlethal,
                    true,
                    None,
                    shared,
                    can_suspend,
                )?;
                hp.actual = shared.actual;
                hp.applied = true;
            } else {
                let mut rem = hit.shield.remaining;
                if !hp.mortal_sent {
                    hp.floor = if self.hp_shared_no_sub_die.contains(tid) { 0.001 } else { 0. };
                    let Some(te) = self.get_entity_mut(tid) else { return Ok(()) };
                    if te.is_infinite_hp || te.vm_phase_change_pending { return Ok(()) }
                    let hp_floor = te.min_locked_hp_floor();
                    hp.watch_overflow = !split && hp_floor > 0.0;
                    let before_hp = te.current_hp;
                    if is_nonlethal {
                        let floor = before_hp.min(1.0);
                        hp.floor = hp.floor.max(floor);
                        rem = rem.min((before_hp - floor).max(0.0));
                    }
                    if hp_floor > 0. && before_hp >= hp_floor - 1e-6 && before_hp - rem < hp_floor - 1e-6 {
                        hp.locked = true;
                        rem = (before_hp - hp_floor).max(0.);
                    }
                    if !is_nonlethal && (split || hp_floor <= 0.) && hp.floor <= 0. && te.is_enemy
                        && rem > 0. && before_hp > 0. && before_hp - rem <= 0.
                    {
                        if split && te.monster_phase.max(1) < te.max_phase.max(1) {
                            te.vm_limbo_pending = true;
                            hp.limbo = true;
                        } else {
                            let mut mortal_ctx = ExecutionContext::new(tid, "");
                            mortal_ctx.param_entity_id = Some(if split { tid } else { attacker_id }.to_owned());
                            if !split { mortal_ctx.current_attack_type = attack_type.to_owned(); }
                            mortal_ctx.change_value = rem;
                            mortal_ctx.param_flags.push("IsHPChangeByDamage".to_owned());
                            hp.mortal_sent = true;
                            hit.shield.remaining = rem;
                            self.run_event("OnBeforeMortallyWonded", Some(tid), None, &mut mortal_ctx, can_suspend)?;
                        }
                    }
                }
                if let Some(te) = self.get_entity_mut(tid) {
                        let locked_floor = te.min_locked_hp_floor();
                        let hp_floor = locked_floor.max(hp.floor);
                        let before_hp = te.current_hp;
                        if locked_floor > 0.0
                            && before_hp >= locked_floor - 1e-6
                            && before_hp - rem < locked_floor - 1e-6
                        {
                            hp.locked = true;
                            if !split { rem = (before_hp - locked_floor).max(0.0); }
                        } else if !split && !is_nonlethal
                            && hp_floor <= 0.0
                            && te.is_enemy
                            && !te.is_infinite_hp
                            && rem > 0.0
                            && before_hp > 0.0
                            && before_hp - rem <= 0.0
                            && te.monster_phase.max(1) < te.max_phase.max(1)
                        {
                            te.vm_limbo_pending = true;
                            hp.limbo = true;
                        }
                        if !split && !te.is_enemy
                            && te.negative_hp_enabled
                            && rem > 0.0
                            && before_hp > 0.0
                            && before_hp - rem < before_hp.min(1.0)
                        {
                            let neg_floor = before_hp.min(1.0).max(hp_floor);
                            te.current_hp = neg_floor;
                            hp.actual = (before_hp - neg_floor).max(0.0);
                            let overflow = (rem - hp.actual).max(0.0);
                            if overflow > 0.0 {
                                te.negative_hp += overflow;
                            }
                            if hp.actual == 0.0 {
                                hp.negative = rem;
                            }
                        } else {
                            te.current_hp = (te.current_hp - rem).max(hp_floor);
                            hp.actual = (before_hp - te.current_hp).max(0.0);
                            if before_hp > 0.0 && te.current_hp <= 0.0 && !te.vm_limbo_pending {
                                hp.dead = true;
                            }
                        }
                }
                hp.applied = true;
                if hp.locked {
                    let mut lock_ctx = ExecutionContext::new(tid, "");
                    lock_ctx.param_entity_id = Some(tid.to_owned());
                    self.run_event("OnLockHPThresholdReached", Some(tid), None, &mut lock_ctx, can_suspend)?;
                }
            }
        }
        self.notify_hit_loss(
            tid,
            attacker_id,
            attack_type,
            hp,
            hit.main.is_none(),
            true,
            None,
            can_suspend,
        )?;
        if std::mem::take(&mut hp.watch_overflow) {
            let overflow = hit.shield.remaining - hp.actual;
            if overflow > 1e-6 {
                let mut ctx = ExecutionContext::new(tid, "");
                ctx.param_entity_id = Some(tid.to_owned());
                ctx.change_value = -overflow;
                self.run_event("OnHPOverflow", Some(tid), None, &mut ctx, can_suspend)?;
            }
        }
        if hp.limbo { self.trigger_or_defer_limbo(tid, attacker_id)?; }
        Ok(())
    }

    fn defense_before_shred(&mut self, target: &str) -> Option<f64> {
        let entity = self.get_entity(target)?;
        if entity.is_enemy && entity.monster_id == 0 {
            return None; // Entity::new has no monster template or level curve.
        }
        // Enemy DefenceAddedRatio is already accounted for separately in DefShred.
        Some(self.calculate_entity_stat(target, StatType::Def, false, None))
    }

    // A local guard, not a proof: earlier means and callbacks can still move a kill
    // or phase change. The full axis needs a fresh run with natural RNG.
    fn crosses_hp_threshold(&self, input: DamageInput, target: &str) -> bool {
        let Some(e) = self.get_entity(target) else { return true };
        let owner = self
            .active_hp_shared_main(target)
            .and_then(|main| self.get_entity(&main))
            .unwrap_or(e);
        let floor = owner.min_locked_hp_floor();
        let reaches = |crit| {
            let hit = calculate_damage(&DamageInput { force_crit: Some(crit), ..input });
            let hp = owner.current_hp - (hit.final_damage - e.shield).max(0.0);
            if floor > 0.0 { hp < floor - 1e-6 } else { hp <= 0.0 }
        };
        // Team block callbacks can prevent a lethal hit. Never run them speculatively.
        match (reaches(false), reaches(true)) {
            (false, false) => false,
            (true, true) => self.modifier_engine.team_block_count != 0
                || self.modifier_engine.has_behavior_flag(target, "SingleBlock", None),
            _ => true,
        }
    }

    fn roll_damage(
        &self,
        mut input: DamageInput,
        ctx: &ExecutionContext,
        attacker: &str,
        target: &str,
        can_suspend: bool,
    ) -> Result<Option<DamageBreakdown>, String> {
        if self.free_run_rng_seed.is_some() && input.force_crit.is_none()
            && !input.attacker_is_enemy && !input.is_true_damage
        {
            if self.expects_ordinary_crits() && input.crit_rate > 0.0 && input.crit_rate < 1.0
                && !self.modifier_engine.hit_reads_crit(&self.bundle, attacker, target)
                && !self.crosses_hp_threshold(input, target)
            {
                // Reuse the damage pipeline, not the legacy Expected mode's boolean heuristic.
                input.crit_mode = CritMode::Expected;
                let mut hit = calculate_damage(&input);
                hit.is_crit = false;
                hit.expected_crit_rate = Some(input.crit_rate);
                return Ok(Some(hit));
            }
            let Some(crit) = self.pick_chance(ctx, crate::vm::random::RandomKind::Crit,
                Some(target), input.crit_rate, can_suspend)? else { return Ok(None) };
            input.force_crit = Some(crit);
        }
        Ok(Some(calculate_damage(&input)))
    }

    #[inline(never)]
    pub(in crate::vm) fn run_damage_targets(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
        targets: Vec<String>,
        can_suspend: bool,
    ) -> RunResult {
        let atk_prop = map.get("AttackProperty").and_then(Value::as_object);
        let formula_type = atk_prop
            .and_then(|p| p.get("FormulaType"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if targets.is_empty() {
            return Ok(());
        }
        let final_formula = atk_prop
            .and_then(|p| p.get("FinalFormulaType"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let is_elation = formula_type == "ByElationDamage"
            || atk_prop.is_some_and(|p| p.contains_key("ElationDamagePercentage"))
            || atk_prop
                .and_then(|p| p.get("IsElationDamage"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let dmg_prop_name = atk_prop
            .and_then(|p| p.get("DamageProperty"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let atk_type = atk_prop
            .and_then(|p| p.get("AttackType"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| {
                if ctx.current_attack_type.is_empty() {
                    "Normal".to_string()
                } else {
                    ctx.current_attack_type.clone()
                }
            });
        let is_true_dmg = atk_type == "TrueDamage"
            || atk_prop
                .and_then(|p| p.get("IsTrueDamage"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let is_break_dmg = formula_type == "ByBreakDamage";
        let ignore_weakness = atk_prop
            .and_then(|p| {
                p.get("IgnoreWeakness")
                    .or_else(|| p.get("ForceMatchStanceWeakness"))
            })
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let explicit_stance_elem: Option<&str> = atk_prop
            .and_then(|p| p.get("StanceDamageType"))
            .and_then(|sdt| {
                sdt.get("DamageType")
                    .and_then(Value::as_str)
                    .or_else(|| sdt.as_str())
            })
            .map(normalize_element)
            .filter(|s| !s.is_empty());
        let is_additional_dmg = atk_type == "Pursued" || atk_type == "ElementDamage";
        let is_dot_dmg = atk_type == "DOT";
        let is_indirect = atk_prop
            .and_then(|p| p.get("IsIndirect"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let is_nonlethal = atk_prop
            .and_then(|p| p.get("IsNonlethal"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let attacker_id = if let Some(ov_spec) = map.get("OverrideAttacker") {
            resolve_target_type(self, Some(ov_spec), ctx)
                .into_iter()
                .next()
                .unwrap_or_else(|| ctx.caster_id.clone())
        } else {
            ctx.caster_id.clone()
        };
        if self.in_charm_action && !self.get_entity(&attacker_id).is_some_and(|e| e.is_enemy) {
            let charm_tgt = self
                .charm_active_target
                .clone()
                .or_else(|| targets.first().cloned());
            if let Some(ctgt) = charm_tgt {
                let mut charm_ctx = ExecutionContext::new(&attacker_id, &ctx.ability_name);
                charm_ctx.param_entity_id = Some(ctgt);
                charm_ctx.param_entity2_id = Some(attacker_id.clone());
                let mut result = self.run_event("OnListenCharmMakeDamage", None, None, &mut charm_ctx, can_suspend);
                if let Err(Stop::Paused(p)) = &mut result { p.push_parent(ctx); }
                return result;
            }
            return Ok(());
        }
        let prop_src_id = if let Some(ov_prop_spec) = map.get("OverrideDamagePropertySource") {
            resolve_target_type(self, Some(ov_prop_spec), ctx)
                .into_iter()
                .next()
                .unwrap_or_else(|| attacker_id.clone())
        } else {
            attacker_id.clone()
        };
        let inherit_dmg_type = atk_prop
            .and_then(|p| p.get("InheritDamageType"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let inherited_elem = if inherit_dmg_type {
            atk_prop
                .and_then(|p| p.get("InheritTargetType"))
                .and_then(|spec| resolve_target_type(self, Some(spec), ctx).into_iter().next())
                .and_then(|tid| self.get_entity(&tid))
                .map(|e| e.element.clone())
                .filter(|s| !s.is_empty())
        } else {
            None
        };
        let raw_elem = if let Some(ie) = inherited_elem {
            ie
        } else {
            match atk_prop.and_then(|p| p.get("DamageType")) {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Object(dm)) => {
                    if matches!(
                        dm.get("SourceType").and_then(Value::as_str),
                        Some("ReadTargetType" | "ReadTargetTypeNew")
                    ) {
                        resolve_target_type(self, dm.get("ReadTargetType"), ctx)
                            .first()
                            .and_then(|tid| self.get_entity(tid))
                            .map(|e| e.element.clone())
                            .unwrap_or_default()
                    } else {
                        dm.get("DamageType")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string()
                    }
                }
                _ => String::new(),
            }
        };
        let elem = if !raw_elem.is_empty() {
            normalize_element(&raw_elem).to_string()
        } else {
            self.get_entity(&attacker_id)
                .map(|e| normalize_element(&e.element).to_string())
                .unwrap_or_default()
        };

        // Pre-attack lifecycle hooks (matches combat_ops.py::_prepare_attack_hooks)
        // Dispatched ONCE per (attack_seq, attacker_id) BEFORE evaluating HitSplitRatio
        // and reading attacker stats; nested sub-attacks inside OnAfterAttack are skipped.
        let is_equip_sub = ctx.ability_name.starts_with("Ability2") || ctx.ability_name.starts_with("Ability5");
        let is_phase1_pursued =
            atk_type == "Pursued" && self.in_modifier_phase1_depth > 0 && ctx.modifier_uid.is_some();
        let is_modifier_pursued = atk_type == "Pursued" && ctx.modifier_uid.is_some();
        let is_nested_sub = is_true_dmg
            || is_dot_dmg
            || is_modifier_pursued
            || is_break_dmg
            || self.in_after_attack
            || is_equip_sub;
        let is_primary_attack = !is_nested_sub && !is_additional_dmg && !is_indirect;
        let scope = DamageScope {
            targets: std::mem::replace(&mut ctx.attack_target_ids, targets.clone()),
            attack_type: std::mem::replace(&mut ctx.current_attack_type, atk_type.clone()),
            damage_data: ctx.damage_data.take(),
            damage_meta: ctx.damage_meta.take(),
            defender: ctx.current_damage_defender.take(),
            tags: std::mem::take(&mut ctx.damage_tags),
            param: ctx.param_entity_id.clone(),
            param2: ctx.param_entity2_id.clone(),
            stack_len: ctx.param_entity_stack.len(),
            split_depth: self.hit_damage_split_stack.len(),
            apc_depth: self.apc_defer_depth,
            hit_cutoff: self.modifier_engine.active_hit_order_cutoff,
        };
        let batch = DamageBatch {
            targets, attacker_id, prop_src_id, elem, atk_type,
            formula_type: formula_type.to_owned(), final_formula: final_formula.to_owned(),
            dmg_prop_name: dmg_prop_name.to_owned(), explicit_stance_elem: explicit_stance_elem.map(str::to_owned),
            is_elation, is_true_dmg, is_break_dmg, is_additional_dmg, is_dot_dmg, is_indirect,
            is_nonlethal, is_phase1_pursued, is_nested_sub, is_primary_attack, ignore_weakness,
            ..Default::default()
        };
        self.prepare_damage_batch(map, ctx, batch, scope, PrepareStep::Start, can_suspend)
    }

    #[inline(never)]
    fn prepare_damage_batch(
        &mut self, map: &serde_json::Map<String, Value>, ctx: &mut ExecutionContext,
        mut batch: DamageBatch, scope: DamageScope, mut step: PrepareStep, can_suspend: bool,
    ) -> RunResult {
        let atk_prop = map.get("AttackProperty").and_then(Value::as_object);
        let attacker_id = &batch.attacker_id;
        let targets = &batch.targets;
        let elem = &batch.elem;
        let hooks = (|| -> RunResult {
            if matches!(step, PrepareStep::Start) && batch.is_primary_attack {
                let acc_targets = self.attack_targets_by_attacker.entry(attacker_id.clone()).or_default();
                for tid in targets {
                    if !acc_targets.contains(tid) { acc_targets.push(tid.clone()); }
                }
                if self.attack_scope_depth == 0 || self.prepare_attack_fired.insert((self.attack_seq, attacker_id.clone())) {
                    step = PrepareStep::AttackData;
                    self.run_event("OnAttackerPrepareAttackData", Some(attacker_id), None, ctx, can_suspend)?;
                }
            }
            if matches!(step, PrepareStep::AttackData) {
                step = PrepareStep::Attack(self.calculate_entity_stat(attacker_id, StatType::AtkBase, false, None));
                self.run_event("OnBeforeAttack", Some(attacker_id), None, ctx, can_suspend)?;
            }
            if let PrepareStep::Attack(previous) = step {
                let delta = self.calculate_entity_stat(attacker_id, StatType::AtkBase, false, None) - previous;
                if delta > 1e-12 { batch.first_hit_atk_offset = -delta; }
                step = PrepareStep::Listen(self.calculate_entity_stat(attacker_id, StatType::DmgBoost, false, None));
                self.run_event_with_params("OnListenBeforeAttack", None, ctx, attacker_id,
                    Some(targets.first().map(String::as_str)), can_suspend)?;
            }
            if let PrepareStep::Listen(previous) = step {
                let delta = self.calculate_entity_stat(attacker_id, StatType::DmgBoost, false, None) - previous;
                if delta.abs() > 1e-12 { batch.first_hit_dmg_boost_offset = -delta; }
            }
            if !matches!(step, PrepareStep::DamageData) {
                let custom_name = str_val(
                    atk_prop
                        .and_then(|p| p.get("CustomName"))
                        .or_else(|| map.get("CustomName")),
                );
                let damage_tags: Vec<String> = atk_prop
                    .and_then(|p| p.get("DamageTag"))
                    .or_else(|| map.get("DamageTag"))
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .map(|tag| match tag {
                                Value::Object(m) => format!(
                                    "{}:{}",
                                    m.get("EnumIndex").and_then(Value::as_i64).unwrap_or(0),
                                    m.get("Value").and_then(Value::as_i64).unwrap_or(0)
                                ),
                                Value::String(s) => s.clone(),
                                Value::Number(n) => n.to_string(),
                                other => other.to_string(),
                            })
                            .collect()
                    })
                    .unwrap_or_default();

                let mut shared_dmeta: FxHashMap<String, String> = FxHashMap::default();
                shared_dmeta.insert("AttackerID".to_string(), attacker_id.clone());
                shared_dmeta.insert("Element".to_string(), elem.clone());
                if !custom_name.is_empty() {
                    shared_dmeta.insert("CustomName".to_string(), custom_name.clone());
                }
                ctx.damage_meta = Some(shared_dmeta);
                ctx.damage_tags = damage_tags;
                if !batch.is_true_dmg {
                    ctx.damage_data = Some(FxHashMap::default());
                    step = PrepareStep::DamageData;
                    self.run_event("OnAttackerPrepareDamageData", Some(attacker_id), None, ctx, can_suspend)?;
                }
            }
            Ok(())
        })();
        if let Err(mut stop) = hooks {
            if let Stop::Paused(p) = &mut stop {
                let stage = DamageStage::Prepare { task: std::sync::Arc::new(map.clone()), step };
                p.push_damage(Box::new(DamageFrame { scope, batch, stage }));
            } else {
                self.leave_damage_scope(scope, ctx);
            }
            return Err(stop);
        }
        let prepared = self.finish_damage_preparation(map, ctx, batch, &scope);
        match prepared {
            Ok(Some(batch)) => self.run_damage_hits(batch, scope, ctx, can_suspend, DamageStage::Next, None),
            other => {
                self.leave_damage_scope(scope, ctx);
                other.map(|_| ()).map_err(Stop::Error)
            }
        }
    }

    #[inline(never)]
    fn finish_damage_preparation(
        &mut self, map: &serde_json::Map<String, Value>, ctx: &mut ExecutionContext,
        batch: DamageBatch, scope: &DamageScope,
    ) -> Result<Option<DamageBatch>, String> {
        let atk_prop = map.get("AttackProperty").and_then(Value::as_object);
        let DamageBatch { targets, attacker_id, elem, atk_type, is_true_dmg, is_break_dmg, is_elation,
            is_nonlethal, is_dot_dmg, is_primary_attack, ref final_formula, ref formula_type, .. } = batch;
        let base_ddata = if is_true_dmg { FxHashMap::default() } else { ctx.damage_data.take().unwrap_or_default() };
        let mut hit_split = self.eval_dynamic_value(
            atk_prop.and_then(|p| p.get("HitSplitRatio")),
            ctx,
            1.0,
        );
        let equal_split = map
            .get("EqualSplitInTargets")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if equal_split {
            let real_cnt = targets
                .iter()
                .filter(|tid| {
                    tid.as_str() != "__LEVEL__"
                        && self.get_entity(tid).is_some_and(|e| {
                            e.current_hp > 0.0 || e.is_infinite_hp || e.in_deathrattle_limbo
                        })
                })
                .count();
            if real_cnt > 1 {
                hit_split /= real_cnt as f64;
            }
        }
        let raw_pct = if is_break_dmg {
            if let Some(v) = atk_prop.and_then(|p| p.get("BreakDamagePercentage")) {
                self.eval_dynamic_value(Some(v), ctx, 0.0)
            } else {
                self.eval_dynamic_value(
                    atk_prop
                        .and_then(|p| p.get("DamagePercentage"))
                        .or_else(|| map.get("DamagePercentage")),
                    ctx,
                    0.0,
                )
            }
        } else if is_elation {
            if let Some(v) = atk_prop.and_then(|p| p.get("ElationDamagePercentage")) {
                self.eval_dynamic_value(Some(v), ctx, 0.0)
            } else {
                self.eval_dynamic_value(
                    atk_prop
                        .and_then(|p| p.get("DamagePercentage"))
                        .or_else(|| map.get("DamagePercentage")),
                    ctx,
                    0.0,
                )
            }
        } else {
            self.eval_dynamic_value(
                atk_prop
                    .and_then(|p| p.get("DamagePercentage"))
                    .or_else(|| map.get("DamagePercentage")),
                ctx,
                0.0,
            )
        };
        let raw_val = self.eval_dynamic_value(
            atk_prop
                .and_then(|p| p.get("DamageValue"))
                .or_else(|| map.get("DamageValue")),
            ctx,
            0.0,
        );
        let extra_formula_type = atk_prop
            .and_then(|p| p.get("ExtraFormulaType"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let extra_pct = if !extra_formula_type.is_empty() {
            if let Some(v) = atk_prop.and_then(|p| p.get("ExtraDamagePercentage")) {
                self.eval_dynamic_value(Some(v), ctx, 0.0)
            } else {
                0.0
            }
        } else {
            0.0
        };
        let stance_spec = atk_prop
            .and_then(|p| p.get("StanceValue"))
            .or_else(|| map.get("StanceValue"));
        let raw_stance = self.eval_dynamic_value(stance_spec, ctx, 0.0);
        let stance_val = raw_stance * hit_split;
        let sp_hit_ratio = self.eval_dynamic_value(
            atk_prop
                .and_then(|p| p.get("SPHitRatio"))
                .or_else(|| map.get("SPHitRatio")),
            ctx,
            0.0,
        );

        let attacker_is_enemy = self.get_entity(&attacker_id).is_some_and(|e| e.is_enemy);
        let attacker_is_battle_event = self
            .get_entity(&attacker_id)
            .is_some_and(|e| e.is_battle_event);
        let is_enemy_to_player_base_dmg = final_formula == "ByBaseDamage"
            && raw_pct == 0.0
            && attacker_is_enemy
            && !targets.is_empty()
            && targets
                .iter()
                .all(|t| self.get_entity(t).is_some_and(|e| !e.is_enemy));
        let is_level_base_dmg =
            final_formula == "ByBaseDamage" && attacker_id == "__LEVEL__" && is_true_dmg;
        let is_enemy_self_base_dmg = final_formula == "ByBaseDamage"
            && attacker_is_enemy
            && !targets.is_empty()
            && targets
                .iter()
                .all(|t| self.get_entity(t).is_some_and(|e| e.is_enemy));
        let is_battle_event_base_dmg = final_formula == "ByBaseDamage"
            && attacker_is_battle_event
            && (formula_type == "ByDefenderMaxHP" || raw_pct == 0.0);
        let by_base_fastpath = is_enemy_to_player_base_dmg
            || is_level_base_dmg
            || is_enemy_self_base_dmg
            || is_battle_event_base_dmg;
        if by_base_fastpath {
            let src_max_hp = if is_enemy_self_base_dmg
                && formula_type == "ByMaxHP"
                && self.get_entity(&attacker_id).is_some()
            {
                Some(self.calculate_entity_stat(&attacker_id, StatType::MaxHpPercent, false, None))
            } else {
                None
            };
            let attacker_removed = ctx.modifier_uid.is_none()
                && self.get_entity(&attacker_id).is_some_and(|e| e.removed_from_battle);
            let mut total_captured = 0.0;
            for tid in &targets {
                if attacker_removed {
                    continue;
                }
                let (target_was_alive, tgt_is_enemy) = self
                    .get_entity(tid)
                    .map(|e| ((e.current_hp > 0.0 || e.is_infinite_hp) && !e.removed_from_battle, e.is_enemy))
                    .unwrap_or((false, false));
                if !target_was_alive {
                    continue;
                }
                ctx.current_damage_defender = Some(tid.clone());
                let raw_dmg = if formula_type == "ByDefenderMaxHP" {
                    let base_hp =
                        self.calculate_entity_stat(tid, StatType::MaxHpPercent, false, None);
                    (base_hp * (raw_pct * hit_split) + raw_val * hit_split).max(0.0)
                } else if (is_level_base_dmg || is_enemy_self_base_dmg)
                    && formula_type == "ByMaxHP"
                {
                    let base_hp = src_max_hp.unwrap_or_else(|| {
                        self.calculate_entity_stat(tid, StatType::MaxHpPercent, false, None)
                    });
                    (base_hp * (raw_pct * hit_split) + raw_val * hit_split).max(0.0)
                } else {
                    (raw_val * hit_split).max(0.0)
                };
                let mut actual_hp_loss = 0.0;
                let mut neg_hp_event_dmg = 0.0;
                let mut became_dead = false;
                let mut lock_hp_reached = false;
                let is_inf = self
                    .get_entity(tid)
                    .map(|e| e.is_infinite_hp || e.vm_phase_change_pending)
                    .unwrap_or(true);
                let mut shd_absorbed = 0.0;
                let mut rem = if !is_inf && raw_dmg > 0.0 {
                    if !is_true_dmg {
                        let (abs, after_shd) = self.absorb_entity_shield(tid, raw_dmg, true)?;
                        shd_absorbed = abs;
                        if after_shd > 0.0 {
                            self.intercept_team_block_damage(tid, after_shd)?
                        } else {
                            0.0
                        }
                    } else {
                        raw_dmg
                    }
                } else {
                    0.0
                };
                let shared_main_alive = self.active_hp_shared_main(tid).is_some();
                let mut should_fire_mortal = false;
                let mut phase_floor: f64 = if self.hp_shared_no_sub_die.contains(tid) {
                    0.001
                } else {
                    0.0
                };
                let mut limbo_triggered = false;
                let mut can_apply_dmg = false;
                let orig_rem = rem;
                let mut locked_hp_floor = 0.0f64;
                if shared_main_alive && !is_inf && rem > 0.0 {
                    actual_hp_loss = self.propagate_hp_shared_group_with_floor(
                        tid,
                        rem,
                        &attacker_id,
                        &atk_type,
                        is_nonlethal,
                    )?;
                } else {
                    if let Some(te) = self.get_entity_mut(tid) {
                        if !te.is_infinite_hp && !te.vm_phase_change_pending && raw_dmg > 0.0 {
                            can_apply_dmg = true;
                            let hp_floor = te.min_locked_hp_floor();
                            locked_hp_floor = hp_floor;
                            let before_hp = te.current_hp;
                            if is_nonlethal {
                                let nonlethal_floor = before_hp.min(1.0);
                                phase_floor = phase_floor.max(nonlethal_floor);
                                rem = rem.min((before_hp - nonlethal_floor).max(0.0));
                            }
                            if hp_floor > 0.0
                                && before_hp >= hp_floor - 1e-6
                                && before_hp - rem < hp_floor - 1e-6
                            {
                                lock_hp_reached = true;
                                rem = (before_hp - hp_floor).max(0.0);
                            }
                            if !is_nonlethal && phase_floor <= 0.0 && te.is_enemy && rem > 0.0 && before_hp > 0.0 && before_hp - rem <= 0.0 {
                                if te.monster_phase.max(1) < te.max_phase.max(1) {
                                    te.vm_limbo_pending = true;
                                    limbo_triggered = true;
                                } else {
                                    should_fire_mortal = true;
                                }
                            }
                        }
                    }
                    if should_fire_mortal {
                        let mut mortal_ctx = ExecutionContext::new(tid, "");
                        mortal_ctx.param_entity_id = Some(tid.clone());
                        mortal_ctx.change_value = rem;
                        mortal_ctx.param_flags.push("IsHPChangeByDamage".to_string());
                        self.dispatch_event("OnBeforeMortallyWonded", Some(tid), &mut mortal_ctx)?;
                    }
                    if can_apply_dmg {
                        if let Some(te) = self.get_entity_mut(tid) {
                            let hp_floor = te.min_locked_hp_floor().max(phase_floor);
                            let before_hp = te.current_hp;
                            if !te.is_enemy
                                && te.negative_hp_enabled
                                && rem > 0.0
                                && before_hp > 0.0
                                && before_hp - rem < before_hp.min(1.0)
                            {
                                let neg_floor = before_hp.min(1.0).max(hp_floor);
                                te.current_hp = neg_floor;
                                actual_hp_loss = (before_hp - neg_floor).max(0.0);
                                let overflow = (rem - actual_hp_loss).max(0.0);
                                if overflow > 0.0 {
                                    te.negative_hp += overflow;
                                }
                                if actual_hp_loss == 0.0 {
                                    neg_hp_event_dmg = rem;
                                }
                            } else {
                                te.current_hp = (te.current_hp - rem).max(hp_floor);
                                actual_hp_loss = (before_hp - te.current_hp).max(0.0);
                                if before_hp > 0.0 && te.current_hp <= 0.0 && !te.vm_limbo_pending {
                                    became_dead = true;
                                }
                            }
                        }
                    }
                    if lock_hp_reached {
                        let mut lock_ctx = ExecutionContext::new(tid, "");
                        lock_ctx.param_entity_id = Some(tid.clone());
                        self.dispatch_event("OnLockHPThresholdReached", Some(tid), &mut lock_ctx)?;
                    }
                    if actual_hp_loss > 0.0 {
                        self.sync_damaged_parts(tid, &attacker_id)?;
                    }
                }
                if became_dead {
                    self.enter_hit_limbo(tid, &attacker_id)?;
                }
                if actual_hp_loss > 0.0 {
                    self.emit_hp_change(
                        tid,
                        -actual_hp_loss,
                        Some(&attacker_id),
                        &atk_type,
                        true,
                    )?;
                } else if neg_hp_event_dmg > 0.0 {
                    self.emit_hp_change(
                        tid,
                        -neg_hp_event_dmg,
                        Some(&attacker_id),
                        &atk_type,
                        true,
                    )?;
                }
                let hp_overflow = (orig_rem - actual_hp_loss).max(0.0);
                if locked_hp_floor > 0.0 && hp_overflow > 1e-6 {
                    let mut ov_ctx = ExecutionContext::new(tid, "");
                    ov_ctx.param_entity_id = Some(tid.clone());
                    ov_ctx.change_value = -hp_overflow;
                    self.dispatch_event("OnHPOverflow", Some(tid), &mut ov_ctx)?;
                }
                if limbo_triggered {
                    self.trigger_or_defer_limbo(tid, &attacker_id)?;
                }
                if attacker_is_enemy
                    && !tgt_is_enemy
                    && !is_true_dmg
                    && !is_dot_dmg
                    && target_was_alive
                    && sp_hit_ratio > 0.0
                {
                    let sp_base = self.resolve_enemy_sp_hit_base(&attacker_id, &ctx.ability_name);
                    let sp_hit = sp_base * sp_hit_ratio * hit_split;
                    if sp_hit > 0.0 {
                        let energy_tid = self
                            .get_entity(tid)
                            .and_then(|e| {
                                if e.is_memosprite {
                                    e.master_name.clone()
                                } else {
                                    None
                                }
                            })
                            .unwrap_or_else(|| tid.clone());
                        let can_gain = self
                            .get_entity(&energy_tid)
                            .is_some_and(|e| !e.uses_special_sp);
                        if can_gain {
                            let tgt_err = self.calculate_entity_stat(&energy_tid, StatType::Err, false, None);
                            let raw_sp_gain = sp_hit * tgt_err;
                            if let Some(te) = self.get_entity_mut(&energy_tid) {
                                te.energy = (te.energy + raw_sp_gain).clamp(0.0, te.max_energy);
                            }
                            if raw_sp_gain > 0.0 {
                                self.notify_clamped_property_change(&energy_tid, "CurrentSP", raw_sp_gain)?;
                            }
                        }
                    }
                }
                let cap_dmg = if self.get_entity(tid).is_some_and(|e| e.barrier_guarded) {
                    0.0
                } else {
                    (raw_dmg - shd_absorbed).max(0.0)
                };
                total_captured += cap_dmg;
                let is_converted_base_dmg = is_enemy_self_base_dmg
                    && raw_dmg > 0.0
                    && atk_type == "Pursued"
                    && ctx
                        .modifier_owner_id
                        .as_deref()
                        .is_some_and(|oid| self.get_entity(oid).is_some_and(|e| !e.is_enemy));
                // A fixed-damage hit is logged once, before shield and HP-floor clamping.
                let native_fixed_hit = self.native_challenge && !is_inf
                    && (is_enemy_self_base_dmg || is_battle_event_base_dmg);
                if is_enemy_to_player_base_dmg || is_converted_base_dmg || native_fixed_hit {
                    if raw_dmg > 0.0 {
                        let rec_atk = if is_converted_base_dmg {
                            ctx.modifier_owner_id
                                .as_deref()
                                .unwrap_or(attacker_id.as_str())
                        } else {
                            attacker_id.as_str()
                        };
                        let bd = DamageBreakdown {
                            base_dmg: raw_dmg,
                            crit_mult: 1.0,
                            is_crit: false,
                            expected_crit_rate: None,
                            dmg_boost_mult: 1.0,
                            def_mult: 1.0,
                            res_mult: 1.0,
                            vuln_mult: 1.0,
                            reduction_mult: 1.0,
                            barrier_mult: 1.0,
                            fatigue_mult: 1.0,
                            final_damage: raw_dmg,
                            dmg_boost: 0.0,
                            def_shred: 0.0,
                            eff_res: 0.0,
                            elation_point_num: 0.0,
                            punchline_mult: 1.0,
                        };
                        self.record_damage_event(
                            rec_atk,
                            tid,
                            &ctx.ability_name,
                            &elem,
                            &ctx.current_skill_type,
                            &atk_type,
                            0.0,
                            false,
                            bd,
                        );
                    }
                }
                if is_enemy_to_player_base_dmg {
                    let mut dmap = base_ddata.clone();
                    dmap.insert("FinalDamage".to_string(), raw_dmg);
                    dmap.insert("Result_FinalDamageBase".to_string(), raw_dmg);
                    ctx.damage_data = Some(dmap);
                    ctx.param_entity_stack.push(scope.param.clone());
                    let r1 = self.dispatch_event_with_p1(
                        "OnAfterBeingHitAll",
                        Some(tid),
                        ctx,
                        &attacker_id,
                    );
                    let r2 = if r1.is_ok() {
                        self.dispatch_event_with_p12(
                            "OnListenAfterBeingHitAll",
                            None,
                            ctx,
                            tid,
                            Some(&attacker_id),
                        )
                    } else {
                        r1
                    };
                    ctx.param_entity_stack.pop();
                    r2?;
                }
            }
            if is_enemy_to_player_base_dmg && !is_true_dmg {
                let mut final_dd = base_ddata;
                final_dd.insert("FinalDamage".to_string(), total_captured);
                final_dd.insert("Result_FinalDamageBase".to_string(), total_captured);
                ctx.damage_data = Some(final_dd);
                self.dispatch_event_with_p1(
                    "OnListenAfterHitAll",
                    None,
                    ctx,
                    &attacker_id,
                )?;
            } else if is_enemy_self_base_dmg
                && ctx.modifier_uid.is_none()
                && atk_type != "Pursued"
                && is_primary_attack
            {
                let eff_sk_type = if ctx.current_skill_type.is_empty() {
                    atk_type.clone()
                } else {
                    ctx.current_skill_type.clone()
                };
                let merged_targets = self
                    .attack_targets_by_attacker
                    .get(&attacker_id)
                    .cloned()
                    .unwrap_or_else(|| targets.clone());
                let same_attacker = self
                    .pending_after_attack
                    .as_ref()
                    .is_some_and(|p| p.attacker_id == attacker_id);
                if same_attacker {
                    if let Some(p) = self.pending_after_attack.as_mut() {
                        p.total_damage += total_captured;
                        for tid in merged_targets {
                            if !p.target_ids.contains(&tid) {
                                p.target_ids.push(tid);
                            }
                        }
                    }
                } else {
                    if self.pending_after_attack.is_some() {
                        self.settle_attack_boundary()?;
                    }
                    self.pending_after_attack = Some(PendingAfterAttack {
                        attacker_id: attacker_id.clone(),
                        ability_name: ctx.ability_name.clone(),
                        target_ids: merged_targets,
                        attack_type: atk_type,
                        skill_type: eff_sk_type,
                        total_damage: total_captured,
                        base_ddata,
                    });
                }
                if self.attack_scope_depth == 0 {
                    self.settle_attack_boundary()?;
                }
            }
            return Ok(None);
        }
        if is_break_dmg && is_dot_dmg {
            ctx.current_attack_type = "Dot".to_string();
        }
        ctx.param_entity_stack.push(scope.param.clone());
        Ok(Some(DamageBatch {
            targets, attacker_id, elem, atk_type, base_ddata,
            extra_formula_type: extra_formula_type.to_owned(),
            attacker_is_enemy, last_attacker_is_enemy: attacker_is_enemy,
            hit_split, raw_pct, raw_val, extra_pct, stance_val, sp_hit_ratio,
            ..batch
        }))
    }

    fn leave_damage_scope(&mut self, scope: DamageScope, ctx: &mut ExecutionContext) {
        ctx.attack_target_ids = scope.targets;
        ctx.current_attack_type = scope.attack_type;
        ctx.damage_data = scope.damage_data;
        ctx.damage_meta = scope.damage_meta;
        ctx.current_damage_defender = scope.defender;
        ctx.damage_tags = scope.tags;
        ctx.param_entity_id = scope.param;
        ctx.param_entity2_id = scope.param2;
        ctx.param_entity_stack.truncate(scope.stack_len);
        self.hit_damage_split_stack.truncate(scope.split_depth);
        self.apc_defer_depth = scope.apc_depth;
        self.modifier_engine.active_hit_order_cutoff = scope.hit_cutoff;
        if !self.in_after_attack {
            self.restore_pending_exit_break_tdr();
        }
    }

    pub(in crate::vm) fn resume_damage(
        &mut self,
        frame: Box<DamageFrame>,
        ctx: &mut ExecutionContext,
        crit: bool,
    ) -> RunResult {
        if !frame.valid(true) { return Err(Stop::Error("invalid suspended crit frame".into())); }
        let DamageFrame { batch, scope, stage } = *frame;
        self.run_damage_hits(batch, scope, ctx, true, stage, Some(crit))
    }

    pub(in crate::vm) fn resume_damage_listener(
        &mut self,
        frame: Box<DamageFrame>,
        ctx: &mut ExecutionContext,
        result: RunResult,
    ) -> RunResult {
        let DamageFrame { batch, scope, stage } = *frame;
        if result.is_err() {
            if let DamageStage::SplitBefore { parent, .. } = stage {
                *ctx = *parent;
            }
            self.leave_damage_scope(scope, ctx);
            return result;
        }
        if let DamageStage::Prepare { task, step } = stage {
            return self.prepare_damage_batch(&task, ctx, batch, scope, step, true);
        }
        self.run_damage_hits(batch, scope, ctx, true, stage, None)
    }

    // Before-hit state is read once. Changes from later listeners may affect the
    // formula, but must not replace the target snapshot or reset the split stack.
    #[inline(never)]
    fn prepare_primary_hit(
        &mut self, batch: &mut DamageBatch, ctx: &mut ExecutionContext,
        stage: &mut DamageStage, can_suspend: bool,
    ) -> Result<Option<PreparedHit>, Stop> {
        let DamageBatch {
            ref targets, ref attacker_id, ref prop_src_id, ref elem, ref atk_type,
            ref formula_type, ref final_formula, ref dmg_prop_name, ref extra_formula_type,
            is_elation, is_true_dmg, is_break_dmg, is_additional_dmg, is_dot_dmg,
            is_indirect, is_phase1_pursued, is_nested_sub, first_hit_atk_offset,
            first_hit_dmg_boost_offset, ref base_ddata, hit_split, raw_pct, raw_val,
            extra_pct, target_index: t_idx, ..
        } = *batch;
        let Some(tid) = targets.get(t_idx) else { return Ok(None) };
        let mut before = if let DamageStage::Before(saved) = std::mem::take(stage) {
            saved
        } else {
            let Some(e) = self.get_entity(tid) else { return Ok(None) };
            let target_was_alive = e.current_hp > 0.0 || e.is_infinite_hp;
            if !e.is_alive_or_limbo() || e.is_departed || e.removed_from_battle {
                return Ok(None);
            }
            ctx.current_damage_defender = Some(tid.clone());
            if target_was_alive {
                batch.any_alive_target_hit = true;
            }

            let mut ddata = if base_ddata.is_empty() {
                FxHashMap::default()
            } else {
                base_ddata.clone()
            };
            ddata.insert("DamagePercentage".to_string(), raw_pct * hit_split);
            ddata.insert("DamageValue".to_string(), raw_val * hit_split);
            ddata.insert("AttackData_RawDamagePercentage".to_string(), raw_pct);
            ddata.insert("AttackData_RawDamageValue".to_string(), raw_val);
            ddata.insert(
                "IsConvertDamage".to_string(),
                if is_true_dmg { 1.0 } else { 0.0 },
            );

            ctx.param_entity_id = Some(tid.clone());
            ctx.damage_data = Some(ddata);

            // Pre-hit callbacks so modifiers can inject damage bonuses via ModifyDamageData / HitDamageSplit
            let before = BeforeHit {
                next: 0, level: e.level, enemy: e.is_enemy, broken: e.is_broken,
                reduction: e.toughness_dmg_reduction, barrier: e.barrier_guarded, alive: target_was_alive,
                weak: !elem.is_empty() && e.weaknesses.iter().any(|w| normalize_element(w) == elem),
                bypass: e.in_deathrattle_limbo && e.deathrattle_stripped && !self.in_after_attack,
                break_effect_before_hit: 0.0,
                cutoff: self.modifier_engine.active_hit_order_cutoff,
            };
            self.hit_damage_split_stack.push((1.0, Vec::new()));
            before
        };
        let BeforeHit {
            level: tgt_level, enemy: tgt_is_enemy, broken: tgt_is_broken,
            reduction: tgt_tdr, barrier: tgt_barrier, weak: has_weak, alive: target_was_alive,
            bypass: tgt_dr_bypass, cutoff: prev_hit_cutoff, ..
        } = before;
        for i in before.next..9 {
            let result = match i {
                0 if !is_nested_sub && !is_additional_dmg && !is_indirect && !is_true_dmg && !is_dot_dmg
                    && self.before_being_attacked_fired.insert((self.attack_seq, attacker_id.clone(), tid.clone())) =>
                    self.run_event_with_params("OnBeforeBeingAttacked", Some(tid), ctx, attacker_id, None, can_suspend),
                1 if !is_true_dmg => self.run_event("OnBeforeHitAll", Some(attacker_id), None, ctx, can_suspend),
                2 if !is_true_dmg => self.run_event_with_params("OnListenBeforeHitAll", None, ctx, attacker_id, Some(Some(tid)), can_suspend),
                3 if !is_true_dmg => self.run_event_with_params("OnBeforeBeingHitAll", Some(tid), ctx, attacker_id, None, can_suspend),
                4 => {
                    self.apc_defer_depth += 1;
                    self.modifier_engine.active_hit_order_cutoff = Some(self.modifier_engine.next_order_snapshot());
                    before.break_effect_before_hit = self
                        .raw_unified_family_stat_parts(attacker_id, StatType::BreakEffect, false, None)
                        .map_or(0.0, |parts| parts.2);
                    if is_true_dmg || is_nested_sub { break; }
                    continue;
                }
                5 => self.run_event("OnBeforeHit", Some(attacker_id), None, ctx, can_suspend),
                6 => self.run_event_with_params("OnListenBeforeHit", None, ctx, attacker_id, Some(Some(tid)), can_suspend),
                7 if !is_additional_dmg && !is_indirect => self.run_event_with_params("OnBeforeBeingHit", Some(tid), ctx, attacker_id, None, can_suspend),
                8 if !is_additional_dmg && !is_indirect => self.run_event_with_params("OnListenBeforeBeingHit", None, ctx, tid, Some(Some(attacker_id)), can_suspend),
                _ => continue,
            };
            if let Err(stop) = result {
                *stage = DamageStage::Before(BeforeHit { next: i + 1, ..before });
                return Err(stop);
            }
        }
        let (split_self_ratio, split_entries) = self
            .hit_damage_split_stack
            .pop()
            .unwrap_or((1.0, Vec::new()));
        let lo = before.break_effect_before_hit;
        let bh_atk_delta = self
            .raw_unified_family_stat_parts(attacker_id, StatType::BreakEffect, false, None)
            .map_or(lo, |parts| parts.2) - lo;
        let bh_delta = (bh_atk_delta.abs() >= 1e-12).then_some(BreakEffectBeforeHitDelta {
            attacker_raw_delta: bh_atk_delta,
        });

        // Mirror Python SimCombatPort.attack: skip damage & toughness when attacker (without modifier snapshot) or target was removed from battle (e.g. ForceKill)
        let attacker_removed = ctx.modifier_uid.is_none()
            && self.get_entity(attacker_id).is_some_and(|e| e.removed_from_battle);
        let target_removed = self.get_entity(tid).is_some_and(|e| e.removed_from_battle);
        if attacker_removed || target_removed {
            self.modifier_engine.active_hit_order_cutoff = prev_hit_cutoff;
            self.apc_defer_depth = self.apc_defer_depth.saturating_sub(1);
            if self.apc_defer_depth == 0 {
                self.flush_dirty_apc()?;
            }
            return Ok(None);
        }
        let elem_pen_key = element_penetrate_prop(elem).map(|p| format!("Attacker_{p}"));

        // Recompute live attacker & target stats AFTER pre-attack and pre-hit callbacks
        let live_prop_ent = self.get_entity(prop_src_id);
        let caster_snap = if live_prop_ent.is_none() {
            ctx.modifier_uid
                .and_then(|u| self.modifier_engine.get_modifier(u))
                .and_then(|m| m.caster_snapshot.clone())
        } else {
            None
        };
        let (attacker_level, attacker_is_enemy, elem_dmg_boost) = if let Some(e) = live_prop_ent
        {
            let edb = if elem.is_empty()
                || e.element.is_empty()
                || normalize_element(&e.element) == elem
            {
                e.base_elem_dmg_boost
            } else {
                0.0
            };
            (e.level, e.is_enemy, edb)
        } else if let Some(snap) = caster_snap.as_ref() {
            let edb = if elem.is_empty()
                || snap.element.is_empty()
                || normalize_element(&snap.element) == elem
            {
                snap.base_elem_dmg_boost
            } else {
                0.0
            };
            (snap.level, snap.is_enemy, edb)
        } else {
            (80, false, 0.0)
        };
        let base_stat = if is_elation {
            crate::damage::elation_basic_level_damage(attacker_level)
        } else if formula_type == "ByDefenderMaxHP" {
            self.calculate_entity_stat(tid, StatType::MaxHpPercent, false, None)
        } else if let Some(snap) = caster_snap.as_ref() {
            if formula_type == "ByMaxHP" || dmg_prop_name == "MaxHP" || formula_type == "BySummonerMaxHP" {
                snap.max_hp
            } else if formula_type == "ByDefence" || dmg_prop_name == "Defence" {
                snap.def
            } else {
                snap.atk
            }
        } else if formula_type == "ByMaxHP" || dmg_prop_name == "MaxHP" {
            self.calculate_entity_stat(prop_src_id, StatType::MaxHpPercent, false, None)
        } else if formula_type == "BySummonerMaxHP" {
            let sum_id = self
                .get_entity(prop_src_id)
                .and_then(|e| e.master_name.clone())
                .unwrap_or_else(|| prop_src_id.clone());
            self.calculate_entity_stat(&sum_id, StatType::MaxHpPercent, false, None)
        } else if formula_type == "ByDefence" || dmg_prop_name == "Defence" {
            self.calculate_entity_stat(prop_src_id, StatType::Def, false, None)
        } else {
            let atk = self.calculate_entity_stat(prop_src_id, StatType::AtkBase, false, None);
            if t_idx == 0 && prop_src_id == attacker_id && first_hit_atk_offset.abs() > 1e-12 {
                atk + first_hit_atk_offset
            } else {
                atk
            }
        };
        let base_crit_rate = if let Some(snap) = caster_snap.as_ref() {
            snap.crit_rate
        } else {
            self.calculate_entity_stat(prop_src_id, StatType::CritRate, false, None)
        };
        let base_crit_dmg = if let Some(snap) = caster_snap.as_ref() {
            snap.crit_dmg
        } else {
            self.calculate_entity_stat(prop_src_id, StatType::CritDmg, false, None)
        };
        let base_dmg_boost = (if let Some(snap) = caster_snap.as_ref() {
            snap.dmg_boost
        } else {
            self.calculate_entity_stat(prop_src_id, StatType::DmgBoost, false, None)
        }) + elem_dmg_boost
            + if t_idx == 0 && first_hit_dmg_boost_offset.abs() > 1e-12 {
                first_hit_dmg_boost_offset
            } else {
                0.0
            };
        let base_res_pen = if let Some(snap) = caster_snap.as_ref() {
            snap.res_pen
        } else {
            self.calculate_entity_stat(prop_src_id, StatType::ResPen, false, None)
                + self.modifier_engine.get_element_res_pen(prop_src_id, elem)
        };
        let base_def_ignore = if let Some(snap) = caster_snap.as_ref() {
            snap.def_ignore
        } else {
            self.calculate_entity_stat(
                prop_src_id,
                StatType::DefShred,
                false,
                Some(StatusCategory::Buff),
            )
        };
        let base_elation = if let Some(snap) = caster_snap.as_ref() {
            snap.elation
        } else {
            self.calculate_entity_stat(prop_src_id, StatType::Elation, false, None)
        };
        let base_elation_extra = if let Some(snap) = caster_snap.as_ref() {
            snap.elation_extra
        } else {
            self.calculate_entity_stat(prop_src_id, StatType::ElationExtra, false, None)
        };
        let perm_base_mult = self.modifier_engine.get_base_damage_multi_ratio(attacker_id);

        let dd = ctx.damage_data.as_ref().ok_or_else(|| Stop::Error("missing prepared hit data".into()))?;
        let dget = |k: &str| dd.get(k).copied().unwrap_or(0.0);
        let base_mult_ratio = dget("Attacker_BaseDamageMultiRatio");
        let (eff_mult, eff_flat) = if is_break_dmg {
            let base_break = crate::damage::avatar_break_base_damage(attacker_level);
            let mut be = if let Some(snap) = caster_snap.as_ref() {
                snap.break_effect
            } else {
                self.calculate_entity_stat(prop_src_id, StatType::BreakEffect, false, None)
            };
            if let Some(master_name) = self
                .get_entity(prop_src_id)
                .filter(|e| e.is_memosprite)
                .and_then(|e| e.master_name.clone())
            {
                let master_be = self.calculate_entity_stat(&master_name, StatType::BreakEffect, false, None);
                be = be.max(master_be);
            }
            let tgt_max_hp =
                self.calculate_entity_stat(tid, StatType::MaxHpPercent, false, None);
            let (tgt_max_tough, tgt_is_boss) = self
                .get_entity(tid)
                .map(|e| (e.max_toughness, e.is_boss))
                .unwrap_or((0.0, false));
            let pct_eff = raw_pct * hit_split;
            let base_val = if elem == "Quantum" && atk_type == "Pursued" {
                let tough_mult = 0.5 + (tgt_max_tough / 120.0);
                base_break * pct_eff * tough_mult * (1.0 + be)
            } else if elem == "Physical" && atk_type == "DOT" {
                let tough_mult = 0.5 + (tgt_max_tough / 120.0);
                let hp_ratio = if tgt_is_boss { 0.07 } else { 0.16 };
                (tgt_max_hp * hp_ratio).min(2.0 * base_break * tough_mult) * (1.0 + be)
            } else {
                base_break * pct_eff * (1.0 + be)
            };
            let extra_break_boost = dget("Attacker_BreakDamageExtraAddedRatio")
                + self
                    .modifier_engine
                    .get_modifier_property_sum(attacker_id, "BreakDamageExtraAddedRatio");
            let mut flat_v = base_val * (1.0 + extra_break_boost.max(-0.99));
            if base_mult_ratio > 0.0 {
                flat_v *= base_mult_ratio;
            }
            if (perm_base_mult - 1.0).abs() > 1e-12 {
                flat_v *= perm_base_mult;
            }
            (0.0, flat_v)
        } else {
            let added_pct = dget("AttackData_DamagePercentage");
            let added_flat = dget("AttackData_DamageValue");
            let mut em = dget("DamagePercentage") + added_pct * hit_split;
            let mut ef = dget("DamageValue") + added_flat * hit_split;
            if base_mult_ratio > 0.0 {
                em *= base_mult_ratio;
                ef *= base_mult_ratio;
            }
            if (perm_base_mult - 1.0).abs() > 1e-12
                && !(final_formula == "ByBaseDamage" && raw_pct == 0.0)
            {
                em *= perm_base_mult;
                ef *= perm_base_mult;
            }
            if !extra_formula_type.is_empty() && extra_pct.abs() > 1e-12 {
                let extra_stat_val = match extra_formula_type.as_str() {
                    "ByDefence" => {
                        self.calculate_entity_stat(prop_src_id, StatType::Def, false, None)
                    }
                    "ByMaxHP" => self.calculate_entity_stat(
                        prop_src_id,
                        StatType::MaxHpPercent,
                        false,
                        None,
                    ),
                    "ByDefenderMaxHP" => self.calculate_entity_stat(
                        tid,
                        StatType::MaxHpPercent,
                        false,
                        None,
                    ),
                    "ByAttack" => {
                        self.calculate_entity_stat(prop_src_id, StatType::AtkBase, false, None)
                    }
                    _ => 0.0,
                };
                let mut extra_eff_pct = (if base_mult_ratio > 0.0 {
                    extra_pct * base_mult_ratio
                } else {
                    extra_pct
                }) * hit_split;
                if (perm_base_mult - 1.0).abs() > 1e-12 {
                    extra_eff_pct *= perm_base_mult;
                }
                ef += extra_stat_val * extra_eff_pct;
            }
            (em, ef)
        };

        let bonus_cr = dget("Attacker_CriticalChanceBase")
            + dget("Attacker_CriticalChance")
            + dget("CriticalChance");
        let bonus_cd = dget("Attacker_CriticalDamageBase")
            + dget("Attacker_CriticalDamage")
            + dget("CriticalDamage");
        let bonus_dmg =
            dget("Attacker_AllDamageTypeAddedRatio") + dget("AllDamageTypeAddedRatio");
        let elem_pen_dd = elem_pen_key.as_deref().map(dget).unwrap_or(0.0);
        let bonus_rp = dget("Attacker_AllDamageTypePenetrate")
            + elem_pen_dd
            + dget("AllDamageTypePenetrate")
            - dget("Defender_AllDamageTypeResistance");
        let bonus_di = -dget("Defender_DefenceAddedRatio") + dget("DefenceIgnore");
        let bonus_vuln =
            dget("Defender_AllDamageTypeTakenRatio") + dget("AllDamageTypeTakenRatio");

        let eff_crit_rate = if let Some(&fixed_cr) = dd.get("Attacker_FixedCriticalChance") {
            fixed_cr
        } else {
            base_crit_rate + bonus_cr
        };
        let force_crit = if dget("AttackData_ForceCritical") > 0.0 {
            Some(true)
        } else {
            None
        };

        // Defender AllDamageReduce & AllDamageTypeResistance aggregation (combat_ops.py:900-910)
        let mut red_mult = 1.0;
        let def_red_dd = dget("Defender_AllDamageReduce");
        if def_red_dd > 0.0 {
            red_mult *= (1.0 - def_red_dd).max(0.0);
        }
        let mut tgt_res_mod = 0.0;
        for &uid in self.modifier_engine.owner_prop_uids_slice(tid) {
            if let Some(m) = self.modifier_engine.get_modifier(uid) {
                if !m.stats_detached {
                    if let Some(&m_red) = m.properties.get("AllDamageReduce") {
                        if m_red > 0.0 {
                            red_mult *= (1.0 - m_red).max(0.0);
                        }
                    }
                    if let Some(&m_res) = m.properties.get("AllDamageTypeResistance") {
                        tgt_res_mod += m_res;
                    }
                }
            }
        }
        if dd
            .get("AttackData_ConstFinalDamage")
            .is_some_and(|&v| v <= 0.0)
        {
            red_mult = 0.0;
        }
        let combined_dmg_red = (1.0 - red_mult).max(0.0);

        let tgt_def_shred = self.calculate_entity_stat(
            tid,
            StatType::DefShred,
            false,
            if tgt_is_enemy {
                None
            } else {
                Some(StatusCategory::Debuff)
            },
        );
        let tgt_vuln =
            self.calculate_entity_stat(tid, StatType::Vulnerability, false, None) + bonus_vuln;
        let tgt_def_override = self.defense_before_shred(tid);
        let base_res = if tgt_is_enemy {
            self.get_entity(tid)
                .and_then(|e| e.damage_res.get(elem).copied())
                .unwrap_or(if has_weak { 0.0 } else { 0.20 })
        } else {
            0.0
        };

        let base_elation_pt = if let Some(&ov) = dd.get("AttackData_ElationPointNum") {
            ov
        } else if !is_indirect && self.elation_time_override_points > 0.0 {
            self.elation_time_override_points
        } else if (self.in_elation_time || ctx.current_skill_type == "Elation") && !is_indirect {
            self.elation_points
        } else {
            let mut echo_pt = self.entity_property(attacker_id, "ElationEchoPoint");
            if echo_pt <= 0.0 && prop_src_id != attacker_id {
                echo_pt = self.entity_property(prop_src_id, "ElationEchoPoint");
            }
            if echo_pt <= 0.0 && ctx.caster_id != *attacker_id {
                echo_pt = self.entity_property(&ctx.caster_id, "ElationEchoPoint");
            }
            if echo_pt > 0.0 || is_indirect {
                echo_pt
            } else {
                self.elation_points
            }
        };
        let elation_point_num = base_elation_pt + dget("AttackData_ElationPointNumDelta");
        let extra_elation = dget("Attacker_ElationDamageAddedRatio");
        let extra_elation_extra = dget("Attacker_ElationDamageExtraAddedRatio");

        let primary_mult = if !split_entries.is_empty() {
            eff_mult * split_self_ratio
        } else {
            eff_mult
        };
        let primary_flat = if !split_entries.is_empty() {
            eff_flat * split_self_ratio
        } else {
            eff_flat
        };
        let attacker_is_countdown = self
            .get_entity(attacker_id)
            .map(|e| e.is_countdown || e.is_battle_event)
            .unwrap_or(false);
        let resolved_force_crit = if is_break_dmg || is_dot_dmg || is_phase1_pursued {
            Some(false)
        } else if force_crit.is_some() || self.free_run_rng_seed.is_some() {
            force_crit
        } else if !self.oracle.crit_oracle_queues.is_empty() && !is_true_dmg && (attacker_is_enemy || attacker_is_countdown) {
            Some(false)
        } else if !self.oracle.crit_oracle_queues.is_empty() && !attacker_is_enemy && !is_true_dmg {
            let av_cents = (self.current_av * 100.0).round() as i64;
            let atk_base = self
                .get_entity(attacker_id)
                .and_then(|e| {
                    if e.is_memosprite {
                        e.master_name.clone()
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| attacker_id.clone());
            let mut key = (av_cents, atk_base.clone());
            if !self.oracle.crit_oracle_queues.contains_key(&key) {
                if let Some((prefix, _)) = atk_base.split_once('_') {
                    key = (av_cents, prefix.to_string());
                }
            }
            if let Some(q) = self.oracle.crit_oracle_queues.get_mut(&key) {
                if !q.is_empty() {
                    let ab_nm = ctx.ability_name.as_str();
                    let tgt_nm = tid.as_str();
                    let idx = q
                        .iter()
                        .position(|(_, ab, tgt)| ab == ab_nm && tgt == tgt_nm)
                        .or_else(|| q.iter().position(|(_, ab, _)| !ab_nm.is_empty() && ab == ab_nm))
                        .or_else(|| q.iter().position(|(_, _, tgt)| !tgt_nm.is_empty() && tgt == tgt_nm))
                        .unwrap_or(0);
                    let (gt_crit, _, _) = q.remove(idx);
                    if !gt_crit && eff_crit_rate < 0.9999 {
                        Some(false)
                    } else {
                        Some(true)
                    }
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        let dmg_input = DamageInput {
            base_stat,
            skill_multiplier: primary_mult,
            flat_damage: primary_flat,
            attacker_level,
            target_level: tgt_level,
            target_is_enemy: tgt_is_enemy,
            attacker_is_enemy,
            target_def_override: tgt_def_override,
            target_base_res: base_res + tgt_res_mod,
            target_is_broken: tgt_is_broken,
            toughness_dmg_reduction: tgt_tdr,
            in_deathrattle_bypass: tgt_dr_bypass,
            crit_rate: eff_crit_rate,
            crit_dmg: base_crit_dmg + bonus_cd,
            force_crit: resolved_force_crit,
            crit_mode: self.crit_mode,
            crit_roll: DamageInput::default().crit_roll,
            dmg_boost: base_dmg_boost + bonus_dmg,
            target_def_shred: tgt_def_shred,
            attacker_def_ignore: base_def_ignore + bonus_di,
            res_pen: base_res_pen + bonus_rp,
            vuln: tgt_vuln,
            is_true_damage: is_true_dmg,
            ignore_dmg_boost: is_break_dmg,
            damage_type: if is_dot_dmg {
                DamageType::DoT
            } else if is_break_dmg {
                DamageType::Break
            } else {
                DamageType::Direct
            },
            is_elation_dmg: is_elation,
            elation_val: base_elation + extra_elation,
            elation_extra_val: base_elation_extra + extra_elation_extra,
            elation_point_num,
            barrier_guarded: tgt_barrier,
            target_damage_reduction: combined_dmg_red,
            fatigue: self.calculate_entity_stat(attacker_id, StatType::Fatigue, false, None),
            min_fatigue_ratio: 0.2,
            level_final_damage_added_ratio: self
                .modifier_engine
                .get_level_final_damage_added_ratio(attacker_id),
        };

        Ok(Some(PreparedHit {
            input: dmg_input, target_was_alive, prev_hit_cutoff, bh_delta,
            split_entries, eff_mult, eff_flat,
        }))
    }

    #[inline(never)]
    fn run_primary_hits(
        &mut self, batch: &mut DamageBatch, ctx: &mut ExecutionContext,
        stage: &mut DamageStage, mut crit: Option<bool>, can_suspend: bool,
    ) -> Result<Option<DamageStage>, Stop> {
        for t_idx in batch.target_index..batch.targets.len() {
            batch.target_index = t_idx;
            if matches!(stage, DamageStage::Next | DamageStage::Before(_)) {
                let Some(hit) = self.prepare_primary_hit(batch, ctx, stage, can_suspend)? else { continue };
                *stage = DamageStage::PrimaryCrit(hit);
            }
            let DamageBatch {
                ref targets, ref attacker_id, ref elem, ref atk_type, ref explicit_stance_elem,
                is_true_dmg, is_break_dmg, is_dot_dmg, is_nonlethal, ignore_weakness,
                hit_split, stance_val, sp_hit_ratio, ..
            } = *batch;
            let tid = &targets[t_idx];
            let explicit_stance_elem = explicit_stance_elem.as_deref();
            let has_explicit_stance_type = explicit_stance_elem.is_some();
            let (hit, eff_toughness_dmg, mut landing, mut progress) = match std::mem::take(stage) {
                DamageStage::PrimaryCrit(hit) => {
                    let mut bd = if let Some(chosen) = crit.take() {
                        calculate_damage(&DamageInput { force_crit: Some(chosen), ..hit.input })
                    } else {
                        let Some(bd) = self.roll_damage(hit.input, ctx, attacker_id, tid, can_suspend)? else {
                            return Ok(Some(DamageStage::PrimaryCrit(hit)));
                        };
                        bd
                    };
                    let tgt_is_enemy = hit.input.target_is_enemy;
                    let tgt_is_broken = hit.input.target_is_broken;
                    let tgt_barrier = hit.input.barrier_guarded;
                    let mut damage_blocked = false;
                    if !is_true_dmg
                        && (self.modifier_engine.has_behavior_flag(tid, "BlockDamage", None)
                            || (!is_dot_dmg
                                && self
                                    .modifier_engine
                                    .has_behavior_flag(tid, "BlockDamageExcludeDot", None)))
                    {
                        bd.final_damage = 0.0;
                        damage_blocked = true;
                        self.attack_blocked_targets.insert(tid.clone());
                    }

                    // Compute effective toughness damage (including ForceStanceDamage / IgnoreWeakness / already-broken)
                    let tgt_can_stance = self
                        .get_entity(tid)
                        .is_some_and(|e| e.max_toughness > 0.0 && !e.toughness_locked);
                    let eff_toughness_dmg = if tgt_is_enemy
                        && !tgt_barrier
                        && !damage_blocked
                        && stance_val > 0.0
                        && tgt_can_stance
                    {
                        let extra_stance_ratio = ctx
                            .damage_data
                            .as_ref()
                            .and_then(|d| d.get("Attacker_StanceBreakAddedRatio").copied())
                            .unwrap_or(0.0);
                        let break_eff =
                            self.calculate_entity_stat(attacker_id, StatType::BreakEfficiency, false, None)
                                + extra_stance_ratio;
                        let mut eff_amt = stance_val * (1.0 + break_eff);
                        let skill_stance_entry = self.ability_stance_damage_types.get(&ctx.ability_name);
                        let untyped_skill_stance =
                            !has_explicit_stance_type && matches!(skill_stance_entry, Some(None));
                        let stance_elem = if let Some(es) = explicit_stance_elem {
                            es
                        } else if let Some(Some(ss)) = skill_stance_entry {
                            normalize_element(ss)
                        } else {
                            elem.as_str()
                        };
                        let has_stance_weak = !stance_elem.is_empty()
                            && self.get_entity(tid).is_some_and(|e| {
                                e.weaknesses
                                    .iter()
                                    .any(|w| normalize_element(w) == stance_elem)
                            });
                        let elem_match =
                            ignore_weakness || untyped_skill_stance || tgt_is_broken || has_stance_weak;
                        let mut can_red = elem_match && eff_amt > 0.0;
                        if !elem_match
                            && eff_amt > 0.0
                            && self
                                .modifier_engine
                                .has_behavior_flag(attacker_id, "ForceStanceDamage", None)
                        {
                            let force_ratio = self
                                .modifier_engine
                                .get_modifier_property_max(attacker_id, "ForceStanceBreakRatio")
                                .filter(|&v| v > 0.0)
                                .unwrap_or(1.0);
                            eff_amt *= force_ratio;
                            can_red = eff_amt > 0.0;
                        }
                        if can_red { eff_amt } else { 0.0 }
                    } else {
                        0.0
                    };
                    self.apc_defer_depth = self.apc_defer_depth.saturating_sub(1);
                    if self.apc_defer_depth == 0 {
                        self.flush_dirty_apc()?;
                    }
                    (hit, eff_toughness_dmg, Landing::new(bd, None), None)
                }
                DamageStage::PrimaryLanding { hit, toughness, landing } => (hit, toughness, landing, None),
                DamageStage::Breaking { hit, landing, progress } => (hit, 0.0, landing, Some(progress)),
                DamageStage::After(next) => {
                    self.run_after_hit(batch, ctx, stage, next, can_suspend)?;
                    continue;
                }
                _ => return Err(Stop::Error("invalid primary hit stage".into())),
            };
            if progress.is_none() {
                if let Err(mut stop) = self.run_landing(tid, attacker_id, atk_type, is_nonlethal, &mut landing, can_suspend) {
                    if let Stop::Paused(p) = &mut stop { p.push_parent(ctx); }
                    *stage = DamageStage::PrimaryLanding { hit, toughness: eff_toughness_dmg, landing };
                    return Err(stop);
                }
                let bd = landing.damage;
                batch.total_captured += landing.captured.unwrap_or_default();
                let PreparedHit { input: dmg_input, target_was_alive, ref split_entries, .. } = hit;
                let tgt_is_enemy = dmg_input.target_is_enemy;
                let attacker_is_enemy = dmg_input.attacker_is_enemy;
                batch.last_attacker_is_enemy = attacker_is_enemy;
                // Enemy hit energy gain for ally targets
                if attacker_is_enemy
                    && !tgt_is_enemy
                    && !is_true_dmg
                    && !is_dot_dmg
                    && target_was_alive
                    && sp_hit_ratio > 0.0
                {
                    let sp_base = self.resolve_enemy_sp_hit_base(attacker_id, &ctx.ability_name);
                    let sp_hit = sp_base * sp_hit_ratio * hit_split;
                    if sp_hit > 0.0 {
                        let energy_tid = self
                            .get_entity(tid)
                            .and_then(|e| {
                                if e.is_memosprite {
                                    e.master_name.clone()
                                } else {
                                    None
                                }
                            })
                            .unwrap_or_else(|| tid.clone());
                        let can_gain = self
                            .get_entity(&energy_tid)
                            .is_some_and(|e| !e.uses_special_sp);
                        if can_gain {
                            let tgt_err = self.calculate_entity_stat(&energy_tid, StatType::Err, false, None);
                            let raw_sp_gain = sp_hit * tgt_err;
                            if let Some(te) = self.get_entity_mut(&energy_tid) {
                                te.energy = (te.energy + raw_sp_gain).clamp(0.0, te.max_energy);
                            }
                            if raw_sp_gain > 0.0 {
                                self.notify_clamped_property_change(&energy_tid, "CurrentSP", raw_sp_gain)?;
                            }
                        }
                    }
                }

                if bd.final_damage > 0.0 || bd.base_dmg > 0.0 || !split_entries.is_empty() {
                    let atk_t = if is_break_dmg && !is_dot_dmg {
                        "Break"
                    } else {
                        atk_type.as_str()
                    };
                    self.record_damage_event(
                        attacker_id,
                        tid,
                        &ctx.ability_name,
                        elem,
                        &ctx.current_skill_type,
                        atk_t,
                        eff_toughness_dmg,
                        is_dot_dmg,
                        bd,
                    );
                }
            }

            let bd = landing.damage;
            let mut hit_cap = landing.captured.unwrap_or_default();
            if eff_toughness_dmg > 0.0 || progress.is_some() {
                let result = self.run_toughness_reduction(
                    attacker_id, tid, elem, eff_toughness_dmg, &ctx.ability_name,
                    hit.bh_delta, can_suspend, &mut progress,
                );
                if let Err(Stop::Paused(mut p)) = result {
                    p.push_parent(ctx);
                    *stage = DamageStage::Breaking {
                        hit, landing, progress: progress.expect("suspended break"),
                    };
                    return Err(Stop::Paused(p));
                }
                let break_dmg_sum = result?;
                hit_cap += break_dmg_sum;
                batch.total_captured += break_dmg_sum;
            }
            let PreparedHit { input: dmg_input, prev_hit_cutoff, split_entries, eff_mult, eff_flat, .. } = hit;

            for (st_ids, st_ratio) in split_entries {
                if st_ratio > 1e-9 {
                    let mut sp_tpl = dmg_input;
                    sp_tpl.skill_multiplier = eff_mult * st_ratio;
                    sp_tpl.flat_damage = eff_flat * st_ratio;
                    batch.deferred_splits.push_back((st_ids.into(), sp_tpl));
                }
            }

            self.modifier_engine.active_hit_order_cutoff = prev_hit_cutoff;

            if let Some(dmap) = ctx.damage_data.as_mut() {
                if let Some(rate) = bd.expected_crit_rate {
                    dmap.insert("ExpectedCritRate".to_string(), rate);
                } else {
                    dmap.insert("IsCrit".to_string(), if bd.is_crit { 1.0 } else { 0.0 });
                }
                dmap.insert("FinalDamage".to_string(), hit_cap);
                dmap.insert("Result_FinalDamageBase".to_string(), hit_cap);
                // Damage exceeding the target's remaining HP is reported separately.
                // Listeners that record only effective damage subtract this field.
                dmap.insert("Result_OverflowHPDamage".to_string(), (landing.shield.remaining - landing.hp.actual).max(0.0));
            }
            self.run_after_hit(batch, ctx, stage, 0, can_suspend)?;
        }
        Ok(None)
    }

    fn run_after_hit(
        &mut self, batch: &DamageBatch, ctx: &mut ExecutionContext,
        stage: &mut DamageStage, after: u8, can_suspend: bool,
    ) -> RunResult {
        let DamageBatch { ref attacker_id, is_true_dmg, is_nested_sub, is_additional_dmg, .. } = *batch;
        let tid = &batch.targets[batch.target_index];
        for i in after..7 {
            let result = match i {
                0 if !is_true_dmg && !is_nested_sub => self.run_event("OnAfterHit", Some(attacker_id), None, ctx, can_suspend),
                1 if !is_true_dmg && !is_nested_sub => self.run_event_with_params("OnListenAfterHit", None, ctx, attacker_id, Some(Some(tid)), can_suspend),
                2 if !is_true_dmg && !is_nested_sub && !is_additional_dmg => self.run_event_with_params("OnAfterBeingHit", Some(tid), ctx, attacker_id, None, can_suspend),
                3 if !is_true_dmg && !is_nested_sub && !is_additional_dmg => self.run_event_with_params("OnListenAfterBeingHit", None, ctx, tid, Some(Some(attacker_id)), can_suspend),
                4 => self.run_event_with_params("OnAfterBeingHitAll", Some(tid), ctx, attacker_id, None, can_suspend),
                5 => self.run_event_with_params("OnListenAfterBeingHitAll", None, ctx, tid, Some(Some(attacker_id)), can_suspend),
                6 if !is_true_dmg => self.run_event("OnAfterHitAll", Some(attacker_id), None, ctx, can_suspend),
                _ => continue,
            };
            if let Err(stop) = result {
                *stage = DamageStage::After(i + 1);
                return Err(stop);
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn run_split_hits(
        &mut self, batch: &mut DamageBatch, ctx: &mut ExecutionContext,
        stage: &mut DamageStage, mut crit: Option<bool>, can_suspend: bool,
    ) -> Result<Option<DamageStage>, Stop> {
        let DamageBatch {
            ref attacker_id, ref elem, ref atk_type, is_true_dmg, is_break_dmg,
            is_dot_dmg, is_phase1_pursued, attacker_is_enemy, ..
        } = *batch;
        // The parent context holds the RNG anchor. A split listener runs in its
        // own context, whose damage data must survive until the child returns.
        while let Some((st_ids, sp_tpl)) = batch.deferred_splits.front_mut() {
            let Some(st_id) = st_ids.front() else {
                batch.deferred_splits.pop_front();
                continue;
            };
            let mut landing = match std::mem::take(stage) {
                DamageStage::SplitLanding(hit) => hit,
                DamageStage::SplitCrit(mut input) => {
                    input.force_crit = crit.take();
                    Landing::new(calculate_damage(&input), Some(input.barrier_guarded))
                }
                start => {
                    let (mut sp_input, st_has_weak, st_ctx) = if let DamageStage::SplitBefore { input, has_weak, parent } = start {
                        (input, has_weak, std::mem::replace(ctx, *parent))
                    } else {
                        let Some(e) = self.get_entity(st_id) else {
                            st_ids.pop_front();
                            continue;
                        };
                        let st_has_weak = !elem.is_empty() && e.weaknesses.iter().any(|w| normalize_element(w) == elem);
                        let mut sp_input = *sp_tpl;
                        sp_input.target_level = e.level;
                        sp_input.target_is_enemy = e.is_enemy;
                        sp_input.target_is_broken = e.is_broken;
                        sp_input.toughness_dmg_reduction = e.toughness_dmg_reduction;
                        sp_input.barrier_guarded = e.barrier_guarded;
                        let mut st_ctx = ExecutionContext::new(attacker_id, &ctx.ability_name);
                        if !is_true_dmg {
                            st_ctx.param_entity_id = Some(attacker_id.clone());
                            st_ctx.current_attack_type = atk_type.clone();
                            st_ctx.damage_data = Some(FxHashMap::default());
                            st_ctx.damage_tags = ctx.damage_tags.clone();
                            if let Err(stop) = self.run_event("OnBeforeBeingHitAll", Some(st_id), None, &mut st_ctx, can_suspend) {
                                if matches!(stop, Stop::Paused(_)) {
                                    *stage = DamageStage::SplitBefore {
                                        input: sp_input, has_weak: st_has_weak, parent: Box::new(std::mem::take(ctx)),
                                    };
                                }
                                return Err(stop);
                            }
                        }
                        (sp_input, st_has_weak, st_ctx)
                    };
                    let st_is_enemy = sp_input.target_is_enemy;
                    let mut st_red_mult: f64 = 1.0;
                    let mut st_res_mod: f64 = 0.0;
                    if !is_true_dmg {
                        if let Some(sdd) = st_ctx.damage_data.as_ref() {
                            let sg = |k: &str| sdd.get(k).copied().unwrap_or(0.0);
                            sp_input.dmg_boost += sg("Attacker_AllDamageTypeAddedRatio");
                            sp_input.attacker_def_ignore -= sg("Defender_DefenceAddedRatio");
                            sp_input.crit_dmg += sg("Attacker_CriticalDamageBase") + sg("Attacker_CriticalDamage");
                            let bmr = sg("Attacker_BaseDamageMultiRatio");
                            if bmr > 0.0 {
                                sp_input.skill_multiplier *= bmr;
                                sp_input.flat_damage *= bmr;
                            }
                            sp_input.elation_val += sg("Attacker_ElationDamageAddedRatio");
                            sp_input.elation_extra_val += sg("Attacker_ElationDamageExtraAddedRatio");
                            sp_input.elation_point_num += sg("AttackData_ElationPointNumDelta");
                            st_res_mod += sg("Defender_AllDamageTypeResistance");
                            let sdr = sg("Defender_AllDamageReduce");
                            if sdr > 0.0 {
                                st_red_mult *= (1.0 - sdr).max(0.0);
                            }
                            sp_input.vuln = self.calculate_entity_stat(st_id, StatType::Vulnerability, false, None)
                                + sg("Defender_AllDamageTypeTakenRatio");
                        }
                        for &uid in self.modifier_engine.owner_prop_uids_slice(st_id) {
                            if let Some(m) = self.modifier_engine.get_modifier(uid) {
                                if !m.stats_detached {
                                    if let Some(&mr) = m.properties.get("AllDamageReduce") {
                                        if mr > 0.0 {
                                            st_red_mult *= (1.0 - mr).max(0.0);
                                        }
                                    }
                                    if let Some(&mres) = m.properties.get("AllDamageTypeResistance") {
                                        st_res_mod += mres;
                                    }
                                }
                            }
                        }
                    } else {
                        sp_input.vuln = self.calculate_entity_stat(st_id, StatType::Vulnerability, false, None);
                    }
                    sp_input.target_damage_reduction = (1.0 - st_red_mult).max(0.0);
                    sp_input.target_def_shred = self.calculate_entity_stat(
                        st_id,
                        StatType::DefShred,
                        false,
                        if st_is_enemy { None } else { Some(StatusCategory::Debuff) },
                    );
                    sp_input.target_def_override = self.defense_before_shred(st_id);
                    let st_base_res = if st_is_enemy {
                        self.get_entity(st_id)
                            .and_then(|e| e.damage_res.get(elem).copied())
                            .unwrap_or(if st_has_weak { 0.0 } else { 0.20 })
                    } else {
                        0.0
                    };
                    sp_input.target_base_res = st_base_res + st_res_mod;
                    if self.free_run_rng_seed.is_none() && !self.oracle.crit_oracle_queues.is_empty()
                        && !attacker_is_enemy
                        && !is_true_dmg
                        && !is_break_dmg
                        && !is_dot_dmg
                        && !is_phase1_pursued
                        && !self
                            .get_entity(attacker_id)
                            .is_some_and(|e| e.is_countdown || e.is_battle_event)
                    {
                        let av_cents = (self.current_av * 100.0).round() as i64;
                        let atk_base = self
                            .get_entity(attacker_id)
                            .and_then(|e| {
                                if e.is_memosprite {
                                    e.master_name.clone()
                                } else {
                                    None
                                }
                            })
                            .unwrap_or_else(|| attacker_id.clone());
                        let mut key = (av_cents, atk_base.clone());
                        if !self.oracle.crit_oracle_queues.contains_key(&key) {
                            if let Some((prefix, _)) = atk_base.split_once('_') {
                                key = (av_cents, prefix.to_string());
                            }
                        }
                        if let Some(q) = self.oracle.crit_oracle_queues.get_mut(&key) {
                            if !q.is_empty() {
                                let ab_nm = ctx.ability_name.as_str();
                                let tgt_nm = st_id.as_str();
                                let idx = q
                                    .iter()
                                    .position(|(_, ab, tgt)| ab == ab_nm && tgt == tgt_nm)
                                    .or_else(|| q.iter().position(|(_, ab, _)| !ab_nm.is_empty() && ab == ab_nm))
                                    .or_else(|| q.iter().position(|(_, _, tgt)| !tgt_nm.is_empty() && tgt == tgt_nm))
                                    .unwrap_or(0);
                                let (gt_crit, _, _) = q.remove(idx);
                                if !gt_crit && sp_input.crit_rate < 0.9999 {
                                    sp_input.force_crit = Some(false);
                                } else {
                                    sp_input.force_crit = Some(true);
                                }
                            }
                        }
                    }
                    let Some(sp_bd) = self.roll_damage(sp_input, ctx, attacker_id, st_id, can_suspend)? else {
                        return Ok(Some(DamageStage::SplitCrit(sp_input)));
                    };
                    Landing::new(sp_bd, Some(sp_input.barrier_guarded))
                }
            };
            if let Err(mut stop) = self.run_landing(st_id, attacker_id, atk_type, false, &mut landing, can_suspend) {
                if let Stop::Paused(p) = &mut stop { p.push_parent(ctx); }
                *stage = DamageStage::SplitLanding(landing);
                return Err(stop);
            }
            batch.total_captured += landing.captured.unwrap_or_default();
            let sp_bd = landing.damage;
            if sp_bd.final_damage > 0.0 {
                let atk_t = if is_break_dmg && !is_dot_dmg {
                    "Break"
                } else {
                    atk_type.as_str()
                };
                self.record_damage_event(
                    attacker_id,
                    st_id,
                    &ctx.ability_name,
                    elem,
                    &ctx.current_skill_type,
                    atk_t,
                    0.0,
                    is_dot_dmg,
                    sp_bd,
                );
            }
            st_ids.pop_front();
        }
        *stage = DamageStage::Split;
        Ok(None)
    }

    #[inline(never)]
    fn run_damage_hits(
        &mut self,
        mut batch: DamageBatch,
        scope: DamageScope,
        ctx: &mut ExecutionContext,
        can_suspend: bool,
        mut stage: DamageStage,
        crit: Option<bool>,
    ) -> RunResult {
        let result = (|| -> Result<Option<DamageStage>, Stop> {
            match stage {
                DamageStage::Next | DamageStage::Before(_) | DamageStage::PrimaryCrit(_)
                | DamageStage::PrimaryLanding { .. } | DamageStage::Breaking { .. } | DamageStage::After(_) => {
                    if let Some(roll) = self.run_primary_hits(&mut batch, ctx, &mut stage, crit, can_suspend)? {
                        return Ok(Some(roll));
                    }
                    ctx.param_entity_stack.pop();
                    ctx.param_entity_id = scope.param.clone();
                    if batch.is_break_dmg && batch.is_dot_dmg {
                        ctx.current_attack_type = batch.atk_type.clone();
                    }
                    stage = DamageStage::Split;
                }
                DamageStage::Prepare { .. } => return Err(Stop::Error("unprepared damage batch".into())),
                _ => {}
            }
            if matches!(stage, DamageStage::Split | DamageStage::SplitBefore { .. } | DamageStage::SplitCrit(_) | DamageStage::SplitLanding(_)) {
                if let Some(roll) = self.run_split_hits(&mut batch, ctx, &mut stage, crit, can_suspend)? {
                    return Ok(Some(roll));
                }
            }
            let DamageBatch {
                ref targets, ref attacker_id, is_true_dmg, is_additional_dmg, is_dot_dmg,
                is_indirect, is_primary_attack, ref base_ddata, hit_split, sp_hit_ratio, ..
            } = batch;
            if matches!(stage, DamageStage::Split) {
                // Ally primary hit energy gain (once per DamageByAttackProperty)
                if batch.any_alive_target_hit
                    && !is_true_dmg
                    && !is_dot_dmg
                    && !is_additional_dmg
                    && !is_indirect
                    && !self.in_after_attack
                    && !batch.last_attacker_is_enemy
                    && !self.skill_sp_explicit_modify_granted
                    && sp_hit_ratio > 0.0
                {
                    let ep_tid = self
                        .get_entity(attacker_id)
                        .and_then(|ae| {
                            if ae.is_memosprite && ae.max_energy <= 0.0 {
                                ae.master_name.clone()
                            } else {
                                None
                            }
                        })
                        .unwrap_or_else(|| attacker_id.clone());
                    let can_gain = self
                        .get_entity(&ep_tid)
                        .is_some_and(|e| !e.uses_special_sp);
                    if can_gain {
                        let err = self.calculate_entity_stat(&ep_tid, StatType::Err, false, None);
                        if let Some(act_sp_base) = self.active_skill_sp_base {
                            if act_sp_base > 0.0 {
                                let gain = act_sp_base * sp_hit_ratio * hit_split * err;
                                let mut actual_gain = 0.0;
                                if let Some(ae) = self.get_entity_mut(&ep_tid) {
                                    let prev = ae.energy;
                                    ae.energy = (ae.energy + gain).clamp(0.0, ae.max_energy);
                                    actual_gain = ae.energy - prev;
                                }
                                self.skill_sp_ratio_granted = true;
                                self.notify_clamped_property_change(&ep_tid, "CurrentSP", gain)?;
                                if self
                                    .modifier_engine
                                    .has_event_listeners("OnSPChange", Some(&ep_tid))
                                {
                                    let mut sp_ctx =
                                        ExecutionContext::new(ctx.caster_id.clone(), ctx.ability_name.clone());
                                    sp_ctx.param_entity_id = Some(ep_tid.clone());
                                    sp_ctx.change_value = actual_gain;
                                    sp_ctx.change_value2 = gain;
                                    sp_ctx.change_raw_delta = gain;
                                    sp_ctx.change_clamped_add = (gain - actual_gain).max(0.0);
                                    if let Err(mut stop) = self.run_event("OnSPChange", Some(&ep_tid), None, &mut sp_ctx, can_suspend) {
                                        if let Stop::Paused(p) = &mut stop { p.push_parent(ctx); }
                                        stage = DamageStage::EnergyGranted;
                                        return Err(stop);
                                    }
                                }
                            }
                        }
                    }
                }

                stage = DamageStage::EnergyGranted;
            }

            if matches!(stage, DamageStage::EnergyGranted) {
                let mut final_dd = base_ddata.clone();
                final_dd.insert("FinalDamage".to_string(), batch.total_captured);
                final_dd.insert("Result_FinalDamageBase".to_string(), batch.total_captured);
                ctx.damage_data = Some(final_dd);
                stage = DamageStage::HitNotified;
                if !is_true_dmg {
                    self.run_event_with_params("OnListenAfterHitAll", None, ctx, attacker_id, None, can_suspend)?;
                }
            }
            if is_primary_attack && !matches!(stage, DamageStage::AttackSettled) {
                let pending = if let DamageStage::PriorAttackSettled(targets) = std::mem::take(&mut stage) {
                    Some(targets)
                } else {
                    let merged = self.attack_targets_by_attacker.get(attacker_id)
                        .cloned().unwrap_or_else(|| targets.clone());
                    if let Some(p) = self.pending_after_attack.as_mut().filter(|p| p.attacker_id == *attacker_id) {
                        p.total_damage += batch.total_captured;
                        for tid in merged {
                            if !p.target_ids.contains(&tid) { p.target_ids.push(tid); }
                        }
                        None
                    } else {
                        if self.pending_after_attack.is_some() {
                            if let Err(mut stop) = self.run_attack_boundary(can_suspend) {
                                if let Stop::Paused(p) = &mut stop { p.push_parent(ctx); }
                                stage = DamageStage::PriorAttackSettled(merged);
                                return Err(stop);
                            }
                        }
                        Some(merged)
                    }
                };
                if let Some(target_ids) = pending {
                    self.pending_after_attack = Some(PendingAfterAttack {
                        attacker_id: attacker_id.clone(), ability_name: ctx.ability_name.clone(), target_ids,
                        attack_type: std::mem::take(&mut batch.atk_type),
                        skill_type: ctx.current_skill_type.clone(), total_damage: batch.total_captured,
                        base_ddata: std::mem::take(&mut batch.base_ddata),
                    });
                }
                if self.attack_scope_depth == 0 {
                    stage = DamageStage::AttackSettled;
                    if let Err(mut stop) = self.run_attack_boundary(can_suspend) {
                        if let Stop::Paused(p) = &mut stop { p.push_parent(ctx); }
                        return Err(stop);
                    }
                }
            }
            Ok(None)
        })();
        match result {
            Ok(Some(stage)) => Err(Stop::pause_damage(Box::new(DamageFrame { scope, batch, stage }), ctx)),
            Err(Stop::Paused(mut paused)) => {
                paused.push_damage(Box::new(DamageFrame { scope, batch, stage }));
                Err(Stop::Paused(paused))
            }
            other => {
                self.leave_damage_scope(scope, ctx);
                other.map(|_| ())
            }
        }
    }

    pub(crate) fn apply_toughness_reduction(
        &mut self,
        attacker_id: &str,
        tid: &str,
        elem: &str,
        eff_toughness_dmg: f64,
        ability_name: &str,
        bh_delta: Option<BreakEffectBeforeHitDelta>,
    ) -> Result<f64, String> {
        self.run_toughness_reduction(
            attacker_id, tid, elem, eff_toughness_dmg, ability_name, bh_delta, false, &mut None,
        ).map_err(Stop::error)
    }

    fn deplete_stance_bar(&mut self, tid: &str, rem_amount: &mut f64) -> Option<BarBreak> {
        let in_red = self.get_entity(tid).is_some_and(|e| e.is_broken);
        let (overflow, red, sub) = if in_red {
            let te = self.get_entity_mut(tid)?;
            if !(te.red_stance_active && te.current_red_stance > 0.0) {
                return None;
            }
            let cur_bar = te.current_red_stance;
            let cut = cur_bar.min(*rem_amount);
            let ov = (*rem_amount - cut).max(0.0);
            te.current_red_stance = (cur_bar - cut).max(0.0);
            *rem_amount = 0.0;
            if te.current_red_stance > 0.0 {
                return None;
            }
            te.red_stance_count = (te.red_stance_count - 1).max(0);
            if te.red_stance_count > 0 && te.max_red_stance > 0.0 {
                te.current_red_stance = (te.max_red_stance - ov).max(0.0);
                te.red_stance_active = true;
                *rem_amount = if te.current_red_stance > 0.0 {
                    0.0
                } else {
                    ov - te.max_red_stance
                };
            } else {
                te.red_stance_active = false;
                te.current_red_stance = 0.0;
            }
            (ov, true, false)
        } else {
            let te = self.get_entity_mut(tid)?;
            if te.current_toughness <= 0.0 {
                return None;
            }
            let cut = te.current_toughness.min(*rem_amount);
            let ov = (*rem_amount - cut).max(0.0);
            te.current_toughness = (te.current_toughness - cut).max(0.0);
            if te.current_toughness <= 1e-6 {
                te.current_toughness = 0.0;
            }
            if te.current_toughness > 0.0 {
                return None;
            }
            let cur_sc = te.current_stance_count.max(1);
            if cur_sc > 1 {
                te.current_stance_count = cur_sc - 1;
                te.current_toughness = (te.max_toughness - ov).max(0.0);
                *rem_amount = if te.current_toughness <= 1e-6 && ov > te.max_toughness {
                    ov - te.max_toughness
                } else {
                    0.0
                };
                (ov, false, true)
            } else {
                te.current_stance_count = 0;
                te.is_broken = true;
                te.delay_action(0.25);
                let pushed_back = te.distance_remaining > 1e-6;
                if pushed_back {
                    self.ready_queue.retain(|n| n != tid);
                    self.natural_due_names.remove(tid);
                }
                *rem_amount = ov;
                (ov, false, false)
            }
        };
        Some(BarBreak { overflow, red, sub })
    }

    #[allow(clippy::too_many_arguments)]
    fn run_toughness_reduction(
        &mut self,
        attacker_id: &str,
        tid: &str,
        elem: &str,
        eff_toughness_dmg: f64,
        ability_name: &str,
        bh_delta: Option<BreakEffectBeforeHitDelta>,
        can_suspend: bool,
        resume: &mut Option<BreakProgress>,
    ) -> Result<f64, Stop> {
        use BreakStep::*;
        let (start, mut rem_amount, break_loop_start_order, mut did_normal_break_this_hit,
            mut total_break_dmg) = if let Some(saved) = resume.as_ref() {
            (saved.iteration, saved.remaining, saved.order, saved.normal_broken, saved.damage)
        } else {
            let planned_bar = self.get_entity(tid).map_or(0.0, |e| {
                if !e.is_broken { e.current_toughness }
                else if e.red_stance_active { e.current_red_stance.max(0.0) }
                else { 0.0 }
            });
            let mut st_ctx = ExecutionContext::new(tid, ability_name);
            st_ctx.param_entity_id = Some(attacker_id.to_string());
            st_ctx.change_value = planned_bar.min(eff_toughness_dmg);
            st_ctx.change_value2 = eff_toughness_dmg;
            self.dispatch_event("OnBeforeBeingStanceDamage", Some(tid), &mut st_ctx)?;
            (0, eff_toughness_dmg, self.modifier_engine.next_order_snapshot(), false, 0.0)
        };

        for iteration in start..8 {
            let mut progress = if let Some(saved) = resume.take() {
                saved
            } else {
                if rem_amount <= 1e-9 { break; }
                let Some(bar) = self.deplete_stance_bar(tid, &mut rem_amount) else { break };
                BreakProgress {
                    iteration, bar, remaining: rem_amount, order: break_loop_start_order,
                    normal_broken: did_normal_break_this_hit, damage: total_break_dmg, step: Before,
                }
            };

            // Advance the cursor before dispatch: the event itself owns any unfinished callbacks.
            loop {
                let result = match progress.step {
                    Before => {
                        progress.step = FlushBefore;
                        if progress.bar.sub { continue; }
                        let mut ctx = ExecutionContext::new(tid, ability_name);
                        ctx.param_entity_id = Some(attacker_id.to_string());
                        self.run_event("OnBeforeBeingBreak", Some(tid), None, &mut ctx, can_suspend)
                    }
                    FlushBefore => {
                        progress.step = Damage;
                        self.run_dirty_apc(Vec::new(), can_suspend)
                    }
                    Damage => {
                        progress.damage += self.apply_break_damage(
                            attacker_id, tid, elem, ability_name, bh_delta, &progress,
                        )?;
                        progress.step = if progress.bar.sub { Finish } else { Listen };
                        let mut ctx = ExecutionContext::new(attacker_id, ability_name);
                        ctx.param_entity_id = Some(tid.to_string());
                        self.run_event("OnTriggerBreak", Some(attacker_id), None, &mut ctx, can_suspend)
                    }
                    Listen => {
                        // Silver Wolf's OnListenBreak bug follows Ruan Mei's break damage in 4.8.
                        progress.step = FlushAfter;
                        let mut ctx = ExecutionContext::new(tid, ability_name);
                        ctx.param_entity_id = Some(tid.to_string());
                        ctx.param_entity2_id = Some(attacker_id.to_string());
                        self.run_event("OnListenBreak", None, None, &mut ctx, can_suspend)
                    }
                    FlushAfter => {
                        progress.step = EnterRed;
                        self.run_dirty_apc(Vec::new(), can_suspend)
                    }
                    EnterRed => {
                        progress.step = Finish;
                        if progress.bar.red { break; }
                        progress.normal_broken = true;
                        let Some(te) = self.get_entity_mut(tid).filter(|e| {
                            e.max_red_stance > 0.0 && e.red_stance_count > 0
                        }) else {
                            progress.remaining = 0.0;
                            break;
                        };
                        te.red_stance_active = true;
                        te.current_red_stance = te.max_red_stance;
                        if progress.bar.overflow > 1e-9 {
                            progress.remaining = progress.bar.overflow;
                        }
                        let mut ctx = ExecutionContext::new(tid, ability_name);
                        ctx.param_entity_id = Some(attacker_id.to_string());
                        self.run_event("OnEnterRedStance", Some(tid), None, &mut ctx, can_suspend)
                    }
                    Finish => break,
                };
                if let Err(stop @ Stop::Paused(_)) = result {
                    *resume = Some(progress);
                    return Err(stop);
                }
                result?;
            }
            total_break_dmg = progress.damage;
            if progress.bar.red || progress.remaining <= 1e-9 { break; }
            rem_amount = progress.remaining;
            did_normal_break_this_hit = progress.normal_broken;
        }
        Ok(total_break_dmg)
    }

    fn apply_break_damage(
        &mut self,
        attacker_id: &str,
        tid: &str,
        elem: &str,
        ability_name: &str,
        bh_delta: Option<BreakEffectBeforeHitDelta>,
        progress: &BreakProgress,
    ) -> Result<f64, String> {
        let is_red_stance_break = progress.bar.red;
        let is_sub_stance = progress.bar.sub;
        let was_already_broken = is_red_stance_break;
        let did_normal_break_this_hit = progress.normal_broken;
        let break_loop_start_order = progress.order;
        // Compute Weakness Break damage (matching simulator/effects.py:512-668)
        let (atk_lvl, atk_is_memo, atk_master) = self
            .get_entity(attacker_id)
            .map(|e| (e.level, e.is_memosprite, e.master_name.clone()))
            .unwrap_or((80, false, None));
        let base_break = crate::damage::avatar_break_base_damage(atk_lvl);
        let elem_mult = match elem {
            "Physical" | "Fire" => 2.0,
            "Wind" => 1.5,
            "Quantum" | "Imaginary" => 0.5,
            _ => 1.0,
        };

        // Exclude attacker raw BreakEffect delta from the `OnBeforeHit*` delayed-add
        // window in raw space BEFORE single plain adsorption, then take
        // `max(attacker, master)` for memosprites. Matches native `OuterOrchestrator`
        // (`0xD36E090`): `PushModifierDelayedAdd` (`+0x280`) is pushed only on
        // attacker (`0xD36E737`) and defender (`0xD36E73E`) and flushed after
        // `0xD3717F0` returns (`0xD36E8B0..0xD36E8D5`), so a memosprite's master is
        // not delayed and reads its live unified BreakEffect directly.
        let atk_bh_delta = bh_delta.map(|d| d.attacker_raw_delta).unwrap_or(0.0);
        let mut be =
            self.calculate_break_effect_excluding_bh_delta(attacker_id, atk_bh_delta);
        if atk_is_memo {
            if let Some(ref m_name) = atk_master {
                let m_be = self.calculate_entity_stat(
                    m_name,
                    StatType::BreakEffect,
                    false,
                    None,
                );
                if m_be > be {
                    be = m_be;
                }
            }
        }
        let (max_toughness, tgt_lvl, tgt_is_enemy, base_res, base_tdr, tgt_is_boss) = self
            .get_entity(tid)
            .map(|e| {
                let br = e.damage_res.get(elem).copied().unwrap_or(0.0);
                (e.max_toughness, e.level, e.is_enemy, br, e.toughness_dmg_reduction, e.is_boss)
            })
            .unwrap_or((0.0, 100, true, 0.0, 0.10, false));
        let tough_mult = 0.5 + (max_toughness / 120.0);
        let def_shred = self.calculate_entity_stat(tid, StatType::DefShred, false, None);
        let mut def_ignore = self.calculate_entity_stat(attacker_id, StatType::DefShred, false, None);
        let mut res_pen = self.calculate_entity_stat(attacker_id, StatType::ResPen, false, None);
        let mut vuln = self.calculate_entity_stat(tid, StatType::Vulnerability, false, None);
        if did_normal_break_this_hit && is_red_stance_break {
            for &uid in self.modifier_engine.owner_prop_uids_slice(tid) {
                if let Some(m) = self.modifier_engine.get_modifier(uid) {
                    if !m.stats_detached && m.spawn_order >= break_loop_start_order {
                        vuln -= m.properties.get("AllDamageTypeTakenRatio").copied().unwrap_or(0.0);
                    }
                }
            }
        }
        let mut red_mult = 1.0_f64;
        let mut vm_base_multi = 1.0_f64;
        let mut extra_break_boost = 0.0_f64;

        // Collect attacker OnBeforeHitAll / OnListenBeforeHitAll for ElementDamage
        {
            let mut brk_dmeta: FxHashMap<String, String> = FxHashMap::default();
            brk_dmeta.insert("Element".to_string(), elem.to_string());
            brk_dmeta.insert("CustomName".to_string(), String::new());
            let mut brk_hit_ctx = ExecutionContext::new(attacker_id, ability_name);
            brk_hit_ctx.param_entity_id = Some(tid.to_string());
            brk_hit_ctx.attack_target_ids = vec![tid.to_string()];
            brk_hit_ctx.current_attack_type = "ElementDamage".to_string();
            brk_hit_ctx.damage_data = Some(FxHashMap::default());
            brk_hit_ctx.damage_meta = Some(brk_dmeta.clone());
            self.dispatch_event("OnBeforeHitAll", Some(attacker_id), &mut brk_hit_ctx)?;
            self.dispatch_event_with_p12(
                "OnListenBeforeHitAll",
                None,
                &mut brk_hit_ctx,
                attacker_id,
                Some(tid),
            )?;
            let dd = brk_hit_ctx.damage_data.as_ref();
            if let Some(dd) = dd {
                let dget = |k: &str| dd.get(k).copied().unwrap_or(0.0);
                def_ignore += -dget("Defender_DefenceAddedRatio");
                let elem_pen = element_penetrate_prop(elem)
                    .map(|p| dget(&format!("Attacker_{p}")))
                    .unwrap_or(0.0);
                res_pen += dget("Attacker_AllDamageTypePenetrate") + elem_pen;
                res_pen += self.modifier_engine.get_element_res_pen(attacker_id, elem);
                res_pen -= dget("Defender_AllDamageTypeResistance");
                vuln += dget("Defender_AllDamageTypeTakenRatio");
                vuln += dget("Defender_BreakDamageTakenRatio");
                let atk_bmr = dget("Attacker_BaseDamageMultiRatio");
                if atk_bmr != 0.0 {
                    vm_base_multi *= atk_bmr;
                }
                extra_break_boost += dget("Attacker_BreakDamageExtraAddedRatio");
                let atk_def_red = dget("Defender_AllDamageReduce");
                if atk_def_red > 0.0 {
                    red_mult *= (1.0 - atk_def_red).max(0.0);
                }
                if dd
                    .get("AttackData_ConstFinalDamage")
                    .is_some_and(|&v| v <= 0.0)
                {
                    red_mult = 0.0;
                }
            } else {
                res_pen += self.modifier_engine.get_element_res_pen(attacker_id, elem);
            }
        }
        for &uid in self.modifier_engine.owner_prop_uids_slice(attacker_id) {
            if let Some(m) = self.modifier_engine.get_modifier(uid) {
                if !m.stats_detached {
                    extra_break_boost += m
                        .properties
                        .get("BreakDamageExtraAddedRatio")
                        .copied()
                        .unwrap_or(0.0);
                }
            }
        }
        vm_base_multi *= self.modifier_engine.get_base_damage_multi_ratio(attacker_id);

        // Collect target OnBeforeBeingHitAll & static defender modifiers
        if tgt_is_enemy {
            let mut tgt_dmeta: FxHashMap<String, String> = FxHashMap::default();
            tgt_dmeta.insert("Element".to_string(), elem.to_string());
            tgt_dmeta.insert("CustomName".to_string(), String::new());
            let mut tgt_hit_ctx = ExecutionContext::new(tid, ability_name);
            tgt_hit_ctx.param_entity_id = Some(attacker_id.to_string());
            tgt_hit_ctx.current_attack_type = "ElementDamage".to_string();
            tgt_hit_ctx.damage_data = Some(FxHashMap::default());
            tgt_hit_ctx.damage_meta = Some(tgt_dmeta);
            self.dispatch_event("OnBeforeBeingHitAll", Some(tid), &mut tgt_hit_ctx)?;
            let mut tgt_res_mod = 0.0;
            if let Some(tdd) = tgt_hit_ctx.damage_data.as_ref() {
                let tdget = |k: &str| tdd.get(k).copied().unwrap_or(0.0);
                vuln += tdget("Defender_AllDamageTypeTakenRatio");
                vuln += tdget("Defender_BreakDamageTakenRatio");
                def_ignore += -tdget("Defender_DefenceAddedRatio");
                let t_elem_pen = element_penetrate_prop(elem)
                    .map(|p| tdget(&format!("Attacker_{p}")))
                    .unwrap_or(0.0);
                res_pen += tdget("Attacker_AllDamageTypePenetrate") + t_elem_pen;
                let tgt_bmr = tdget("Attacker_BaseDamageMultiRatio");
                if tgt_bmr != 0.0 {
                    vm_base_multi *= tgt_bmr;
                }
                extra_break_boost += tdget("Attacker_BreakDamageExtraAddedRatio");
                tgt_res_mod = tdget("Defender_AllDamageTypeResistance");
                let def_red = tdget("Defender_AllDamageReduce");
                if def_red > 0.0 {
                    red_mult *= (1.0 - def_red).max(0.0);
                }
                if tdd
                    .get("AttackData_ConstFinalDamage")
                    .is_some_and(|&v| v <= 0.0)
                {
                    red_mult = 0.0;
                }
            }
            for &uid in self.modifier_engine.owner_prop_uids_slice(tid) {
                if let Some(m) = self.modifier_engine.get_modifier(uid) {
                    if m.stats_detached {
                        continue;
                    }
                    if did_normal_break_this_hit
                        && is_red_stance_break
                        && m.spawn_order >= break_loop_start_order
                    {
                        continue;
                    }
                    if let Some(&m_red) = m.properties.get("AllDamageReduce") {
                        if m_red > 0.0 {
                            red_mult *= (1.0 - m_red).max(0.0);
                        }
                    }
                    tgt_res_mod += m
                        .properties
                        .get("AllDamageTypeResistance")
                        .copied()
                        .unwrap_or(0.0);
                    vuln += m
                        .properties
                        .get("BreakDamageTakenRatio")
                        .copied()
                        .unwrap_or(0.0);
                }
            }
            res_pen += -tgt_res_mod;
        }

        let dr = (1.0 - red_mult).clamp(0.0, 1.0);
        let def_mult = defense_multiplier(
            atk_lvl, tgt_lvl, self.defense_before_shred(tid), def_shred + def_ignore,
        );
        let res_mult = 1.0 - (base_res - res_pen);
        let vuln_mult = 1.0 + vuln;
        let tough_red_mult = if was_already_broken {
            1.0
        } else {
            (1.0 - base_tdr).max(0.0)
        };
        let break_dmg = base_break
            * elem_mult
            * tough_mult
            * (1.0 + be)
            * (1.0 + extra_break_boost.max(-0.99))
            * def_mult
            * res_mult
            * vuln_mult
            * tough_red_mult
            * (1.0 - dr)
            * vm_base_multi;
        if self.record_break_damage && break_dmg > 0.0 {
            let bd = DamageBreakdown {
                base_dmg: base_break * elem_mult * tough_mult,
                crit_mult: 1.0,
                is_crit: false,
                expected_crit_rate: None,
                dmg_boost_mult: (1.0 + be) * (1.0 + extra_break_boost.max(-0.99)),
                def_mult,
                res_mult,
                vuln_mult,
                reduction_mult: tough_red_mult,
                barrier_mult: 1.0 - dr,
                fatigue_mult: 1.0,
                final_damage: break_dmg,
                dmg_boost: be,
                def_shred: def_shred + def_ignore,
                eff_res: base_res - res_pen,
                elation_point_num: 0.0,
                punchline_mult: 1.0,
            };
            self.record_damage_event(
                attacker_id,
                tid,
                "WeaknessBreak",
                elem,
                "Break",
                "Break",
                0.0,
                false,
                bd,
            );
        }

        // Apply break HP loss (matching effects.py:670-704)
        let mut break_killed = false;
        let mut real_break_loss = 0.0;
        let is_inf = self
            .get_entity(tid)
            .is_some_and(|e| e.is_infinite_hp || e.vm_phase_change_pending);
        if !is_inf && break_dmg > 0.0 {
            let (_shd_abs, break_rem) = self.absorb_entity_shield(tid, break_dmg, true)?;
            let mut break_limbo_triggered = false;
            let mut break_lock_hp_reached = false;
            if break_rem > 0.0 {
                let is_shared_sub = self.active_hp_shared_main(tid).is_some();
                if is_shared_sub {
                    real_break_loss =
                        self.propagate_hp_shared_group(tid, break_rem, attacker_id)?;
                } else {
                    let mut break_should_fire_mortal = false;
                    let phase_floor = if self.hp_shared_no_sub_die.contains(tid) {
                        0.001
                    } else {
                        0.0
                    };
                    let mut rem = break_rem;
                    if let Some(te) = self.get_entity_mut(tid) {
                        let locked_floor = te.min_locked_hp_floor();
                        let old_hp = te.current_hp;
                        if locked_floor > 0.0
                            && old_hp >= locked_floor - 1e-6
                            && old_hp - rem < locked_floor - 1e-6
                        {
                            break_lock_hp_reached = true;
                            rem = (old_hp - locked_floor).max(0.0);
                        }
                        if phase_floor <= 0.0 && te.is_enemy && rem > 0.0 && old_hp > 0.0 && old_hp - rem <= 0.0 {
                            if te.monster_phase.max(1) < te.max_phase.max(1) {
                                te.vm_limbo_pending = true;
                                break_limbo_triggered = true;
                            } else {
                                break_should_fire_mortal = true;
                            }
                        }
                    }
                    if break_should_fire_mortal {
                        let mut mortal_ctx = ExecutionContext::new(tid, "");
                        mortal_ctx.param_entity_id = Some(tid.to_string());
                        mortal_ctx.change_value = rem;
                        mortal_ctx.param_flags.push("IsHPChangeByDamage".to_string());
                        self.dispatch_event("OnBeforeMortallyWonded", Some(tid), &mut mortal_ctx)?;
                    }
                    if let Some(te) = self.get_entity_mut(tid) {
                        let was_strictly_alive = te.current_hp > 0.0;
                        let locked_floor = te.min_locked_hp_floor();
                        let hp_floor = locked_floor.max(phase_floor);
                        let old_hp = te.current_hp;
                        if locked_floor > 0.0
                            && old_hp >= locked_floor - 1e-6
                            && old_hp - rem < locked_floor - 1e-6
                        {
                            break_lock_hp_reached = true;
                        }
                        te.current_hp = (old_hp - rem).max(hp_floor);
                        real_break_loss = (old_hp - te.current_hp).max(0.0);
                        if was_strictly_alive && te.current_hp <= 0.0 && !te.vm_limbo_pending {
                            break_killed = true;
                        }
                    }
                }
                if !is_shared_sub {
                    self.sync_damaged_parts(tid, attacker_id)?;
                }
            }
            if break_lock_hp_reached {
                let mut lock_ctx = ExecutionContext::new(tid, "");
                lock_ctx.param_entity_id = Some(tid.to_string());
                self.dispatch_event("OnLockHPThresholdReached", Some(tid), &mut lock_ctx)?;
            }
            if real_break_loss > 0.0 {
                self.emit_hp_change(tid, -real_break_loss, Some(attacker_id), "ElementDamage", true)?;
            }
            if break_killed {
                self.enter_hit_limbo(tid, attacker_id)?;
            }
            if break_limbo_triggered {
                self.trigger_or_defer_limbo(tid, attacker_id)?;
            }
        }

        // Dispatch OnBeingBreak / OnRedStanceBeingBreak + elemental debuff (skipped on sub-stance bar depletion).
        if !is_sub_stance {
            let mut brk_ev_ctx = ExecutionContext::new(tid, ability_name);
            brk_ev_ctx.param_entity_id = Some(attacker_id.to_string());
            if is_red_stance_break {
                self.dispatch_event("OnRedStanceBeingBreak", Some(tid), &mut brk_ev_ctx)?;
            } else {
                self.dispatch_event("OnBeingBreak", Some(tid), &mut brk_ev_ctx)?;
            }

            // Apply elemental break debuff modifier (matching executor.py:282-350)
            let mod_name_opt = match elem {
                "Physical" => Some("MCommon_Element_Bleed"),
                "Fire" => Some("MCommon_Element_Burn"),
                "Ice" => Some("MCommon_Element_Frozen"),
                "Lightning" | "Thunder" => Some("MCommon_Element_Electric"),
                "Wind" => Some("MCommon_Element_Poison"),
                "Quantum" => Some("MCommon_Element_Entangle"),
                "Imaginary" => Some("MCommon_Element_Confine"),
                _ => None,
            };
            if let Some(mod_name) = mod_name_opt {
                let mut entangle_ok = true;
                if matches!(elem, "Quantum" | "Imaginary") {
                    let opposing_team = self
                        .get_entity(attacker_id)
                        .zip(self.get_entity(tid))
                        .is_some_and(|(a, t)| a.is_enemy != t.is_enemy);
                    let ctrl_immune = self.modifier_engine.has_behavior_flag(tid, "Endurance", None)
                        || self.modifier_engine.has_behavior_flag(tid, "EnduranceLogicOnly", None)
                        || (opposing_team
                            && (self.modifier_engine.has_behavior_flag(tid, "EnduranceEnemyOnly", None)
                                || self.modifier_engine.has_behavior_flag(tid, "EnduranceEnemyLogicOnly", None)))
                        || self.get_entity(tid).is_some_and(|e| {
                            e.debuff_resist.get("STAT_CTRL").copied().unwrap_or(0.0) >= 1.0 - 1e-6
                        });
                    if ctrl_immune {
                        entangle_ok = false;
                    } else if self.oracle.v2_modifier_oracle_enabled {
                        entangle_ok = self.check_v2_modifier_oracle(attacker_id, tid, mod_name, ability_name);
                    }
                }
                if entangle_ok {
                    let mut dyn_map: FxHashMap<i32, f64> = FxHashMap::default();
                    let mut init_count: Option<i32> = None;
                    let init_life: f64;
                    match elem {
                        "Quantum" => {
                            init_life = 1.0;
                            dyn_map.insert(dotnet_hash("MDF_DamagePercentage"), 0.6);
                            dyn_map.insert(dotnet_hash("MDF_BeingHitDamageValue"), 0.0);
                            dyn_map.insert(dotnet_hash("MDF_ActionDelayRatio"), 0.20);
                            dyn_map.insert(560166466, 1.0);
                            dyn_map.insert(808921108, 5.0);
                            dyn_map.insert(dotnet_hash("Max_Count"), 5.0);
                        }
                        "Wind" => {
                            init_life = 2.0;
                            init_count = Some(if tgt_is_boss { 3 } else { 1 });
                            dyn_map.insert(dotnet_hash("MDF_DamagePercentage"), 1.0);
                            dyn_map.insert(dotnet_hash("DOT_TriggerRatio"), 1.0);
                        }
                        "Fire" => {
                            init_life = 2.0;
                            dyn_map.insert(dotnet_hash("MDF_DamagePercentage"), 1.0);
                            dyn_map.insert(dotnet_hash("DOT_TriggerRatio"), 1.0);
                        }
                        "Lightning" | "Thunder" => {
                            init_life = 2.0;
                            dyn_map.insert(dotnet_hash("MDF_DamagePercentage"), 2.0);
                            dyn_map.insert(dotnet_hash("DOT_TriggerRatio"), 1.0);
                        }
                        "Ice" => {
                            init_life = 1.0;
                            dyn_map.insert(dotnet_hash("MDF_DamagePercentage"), 1.0);
                        }
                        "Physical" => {
                            init_life = 2.0;
                            dyn_map.insert(dotnet_hash("MDF_DamagePercentage"), 2.0);
                            dyn_map.insert(dotnet_hash("DOT_TriggerRatio"), 1.0);
                            dyn_map.insert(dotnet_hash("MDF_EliteRatio"), 0.07);
                            dyn_map.insert(dotnet_hash("MDF_CommonRatio"), 0.16);
                            dyn_map.insert(dotnet_hash("MDF_DamageMax"), 2.0 * base_break * tough_mult);
                        }
                        "Imaginary" => {
                            init_life = 1.0;
                            dyn_map.insert(dotnet_hash("MDF_ActionDelayRatio"), 0.30);
                            dyn_map.insert(-811945046, 0.10);
                        }
                        _ => {
                            init_life = 2.0;
                        }
                    }
                    let brk_mod_ctx = ExecutionContext::new(attacker_id, "");
                    self.add_modifier_with_lifecycle(
                        tid,
                        mod_name,
                        "",
                        Some(init_life),
                        init_count,
                        None,
                        false,
                        None,
                        false,
                        dyn_map,
                        FxHashMap::default(),
                        false,
                        &brk_mod_ctx,
                    )?;
                }
            }
        }
        Ok(break_dmg)
    }

    pub(crate) fn exec_heal_hp(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.sync_views_fast();
        let targets = resolve_target_type(self, map.get("TargetType"), ctx);
        if targets.is_empty() {
            return Ok(());
        }
        let formula_type_opt = map.get("FormulaType").and_then(Value::as_str);
        let formula_type = formula_type_opt.unwrap_or("HealByHealerMaxHP");
        let pct = self.eval_dynamic_value(map.get("HealPercentage"), ctx, 0.0);
        let flat = self.eval_dynamic_value(
            map.get("ModifyValue").or_else(|| map.get("HealValue")),
            ctx,
            0.0,
        );
        let alive_only = map.get("AliveOnly").and_then(Value::as_bool).unwrap_or(true);
        let caster_id = if let Some(healer) = map.get("HealerTargetType") {
            let healers = resolve_target_type(self, Some(healer), ctx);
            let [healer_id] = healers.as_slice() else {
                return Err(format!("{} HealHP: expected one HealerTargetType, got {healers:?}", ctx.ability_name));
            };
            healer_id.clone()
        } else {
            ctx.caster_id.clone()
        };
        let snap_healer_max_hp =
            self.calculate_entity_stat(&caster_id, StatType::MaxHpPercent, false, None);
        let snap_healer_def = self.calculate_entity_stat(&caster_id, StatType::Def, false, None);
        let snap_healer_atk =
            self.calculate_entity_stat(&caster_id, StatType::AtkBase, false, None);
        let legacy_prop = map.get("HealProperty").and_then(Value::as_str);

        for tid in targets {
            let cur_hp = match self.get_entity(&tid) {
                Some(e) if e.current_hp > 0.0 || (!alive_only && e.in_revivable_limbo) => e.current_hp,
                _ => continue,
            };
            if self
                .modifier_engine
                .has_behavior_flag(&tid, "DisableHealHP", None)
            {
                continue;
            }
            let base_heal = if formula_type_opt.is_none() && legacy_prop.is_some() {
                let base_stat = match legacy_prop.unwrap_or("MaxHP") {
                    "Attack" => snap_healer_atk,
                    "Defence" => snap_healer_def,
                    _ => snap_healer_max_hp,
                };
                base_stat * pct + flat
            } else {
                match formula_type {
                    "HealByHealerMaxHP" => snap_healer_max_hp * pct + flat,
                    "HealByTargetMaxHP" => {
                        let tgt_max = self.calculate_entity_stat(
                            &tid,
                            StatType::MaxHpPercent,
                            false,
                            None,
                        );
                        tgt_max * pct + flat
                    }
                    "HealByTargetLostHP" => {
                        let tgt_max = self.calculate_entity_stat(
                            &tid,
                            StatType::MaxHpPercent,
                            false,
                            None,
                        );
                        (tgt_max - cur_hp).max(0.0) * pct + flat
                    }
                    "HealByBaseValue" => flat,
                    "HealByHealerDefence" => snap_healer_def * pct + flat,
                    "HealByHealerAttack" => snap_healer_atk * pct + flat,
                    _ => snap_healer_max_hp * pct + flat,
                }
            };

            let mut heal_data: FxHashMap<String, f64> = FxHashMap::default();
            heal_data.insert("HealRatioAdded".to_string(), 0.0);
            heal_data.insert("BaseHeal".to_string(), base_heal);
            heal_data.insert("HealValue".to_string(), 0.0);
            heal_data.insert("ActualHealValue".to_string(), 0.0);
            heal_data.insert("OverflowHealValue".to_string(), 0.0);

            let mut pre_deal_ctx = ExecutionContext::new(&caster_id, &ctx.ability_name);
            pre_deal_ctx.current_skill_type = ctx.current_skill_type.clone();
            pre_deal_ctx.current_attack_type = ctx.current_attack_type.clone();
            pre_deal_ctx.param_entity_id = Some(tid.clone());
            pre_deal_ctx.heal_data = Some(heal_data);
            self.dispatch_event("OnBeforeDealHeal", Some(&caster_id), &mut pre_deal_ctx)?;
            let heal_data = pre_deal_ctx.heal_data.unwrap_or_default();

            let mut pre_recv_ctx = ExecutionContext::new(&caster_id, &ctx.ability_name);
            pre_recv_ctx.current_skill_type = ctx.current_skill_type.clone();
            pre_recv_ctx.current_attack_type = ctx.current_attack_type.clone();
            pre_recv_ctx.param_entity_id = Some(caster_id.clone());
            pre_recv_ctx.heal_data = Some(heal_data);
            self.dispatch_event("OnBeforeBeingHeal", Some(&tid), &mut pre_recv_ctx)?;
            let mut heal_data = pre_recv_ctx.heal_data.unwrap_or_default();

            let final_heal = if formula_type == "HealByBaseValue" {
                base_heal.max(0.0)
            } else {
                let cur_ohb =
                    self.calculate_entity_stat(&caster_id, StatType::OutgoingHealing, false, None);
                let heal_ratio_added = heal_data.get("HealRatioAdded").copied().unwrap_or(0.0);
                (base_heal * (1.0 + cur_ohb + heal_ratio_added)).max(0.0)
            };

            let max_hp = self.calculate_entity_stat(&tid, StatType::MaxHpPercent, false, None);
            let mut actual_heal = 0.0;
            let mut revived = false;
            if let Some(e) = self.get_entity_mut(&tid) {
                let before_hp = e.current_hp;
                if before_hp <= 0.0 && (alive_only || !e.in_revivable_limbo) {
                    continue;
                }
                let neg_cleared = e.negative_hp.min(final_heal);
                e.negative_hp -= neg_cleared;
                let rem_heal = (final_heal - neg_cleared).max(0.0);
                e.current_hp += rem_heal;
                e.clamp_hp(max_hp);
                actual_heal = neg_cleared + (e.current_hp - before_hp).max(0.0);
                if e.in_revivable_limbo && e.current_hp > 0.0 {
                    revived = true;
                    e.in_revivable_limbo = false;
                    e.deferred_listen_die = false;
                    e.deferred_listen_die_killer.clear();
                }
            }
            let overflow = (final_heal - actual_heal).max(0.0);
            heal_data.insert("HealValue".to_string(), final_heal);
            heal_data.insert("ActualHealValue".to_string(), actual_heal);
            heal_data.insert("OverflowHealValue".to_string(), overflow);
            if self.diag.trace_enabled {
                self.diag.delay_diag.push((
                    self.current_av,
                    format!("{}->{}", caster_id, tid),
                    final_heal,
                    actual_heal,
                    "heal".to_string(),
                    ctx.ability_name.clone(),
                    vec![format!("hp={:.1}", self.get_entity(&tid).map(|e| e.current_hp).unwrap_or(0.0))],
                ));
            }

            if actual_heal > 0.0 {
                self.sync_hp_shared_subtargets(&tid);
                self.emit_hp_change(&tid, actual_heal, None, "", false)?;
            }

            let mut post_deal_ctx = ExecutionContext::new(&caster_id, &ctx.ability_name);
            post_deal_ctx.current_skill_type = ctx.current_skill_type.clone();
            post_deal_ctx.current_attack_type = ctx.current_attack_type.clone();
            post_deal_ctx.param_entity_id = Some(tid.clone());
            post_deal_ctx.heal_data = Some(heal_data);
            self.dispatch_event("OnAfterDealHeal", Some(&caster_id), &mut post_deal_ctx)?;
            let heal_data = post_deal_ctx.heal_data.unwrap_or_default();

            let mut post_recv_ctx = ExecutionContext::new(&caster_id, &ctx.ability_name);
            post_recv_ctx.current_skill_type = ctx.current_skill_type.clone();
            post_recv_ctx.current_attack_type = ctx.current_attack_type.clone();
            post_recv_ctx.param_entity_id = Some(caster_id.clone());
            post_recv_ctx.heal_data = Some(heal_data);
            self.dispatch_event("OnAfterBeingHeal", Some(&tid), &mut post_recv_ctx)?;
            if revived {
                let mut revive = ExecutionContext::new(&caster_id, &ctx.ability_name);
                revive.param_entity_id = Some(caster_id.clone());
                self.dispatch_event("OnBeingRevived", Some(&tid), &mut revive)?;
                revive.param_entity_id = Some(tid);
                revive.param_entity2_id = Some(caster_id.clone());
                self.dispatch_event("OnListenRevive", None, &mut revive)?;
            }
        }
        Ok(())
    }

    pub fn resolve_enemy_sp_hit_base(&self, attacker_id: &str, ability_name: &str) -> f64 {
        if self.current_enemy_sp_hit_base > 0.0 {
            return self.current_enemy_sp_hit_base;
        }
        if !ability_name.is_empty() {
            if let Some(skills) = self.enemy_skill_sp_hit_bases.get(attacker_id) {
                for (sk_key, sp_base) in skills {
                    if !sk_key.is_empty()
                        && (ability_name.contains(&format!("_{}_", sk_key))
                            || ability_name.ends_with(&format!("_{}", sk_key)))
                    {
                        return *sp_base;
                    }
                }
            }
        }
        0.0
    }

    /// Dispatch `OnHPChange` and `OnListenHPChange` (1-to-1 with `runtime.py::on_hp_lost`/`on_heal_applied`).
    pub fn emit_hp_change(
        &mut self,
        target_id: &str,
        delta: f64,
        attacker_id: Option<&str>,
        attack_type: &str,
        by_damage: bool,
    ) -> Result<(), String> {
        self.emit_hp_change_ex(target_id, delta, attacker_id, attack_type, by_damage, None)
    }

    pub fn emit_hp_change_ex(
        &mut self,
        target_id: &str,
        delta: f64,
        attacker_id: Option<&str>,
        attack_type: &str,
        by_damage: bool,
        source_modifier_uid: Option<u64>,
    ) -> Result<(), String> {
        if delta == 0.0 {
            return Ok(());
        }
        let mut hp_ctx = Self::hp_change_context(target_id, delta, attacker_id, attack_type, by_damage, source_modifier_uid);
        self.dispatch_event("OnHPChange", Some(target_id), &mut hp_ctx)?;
        let mut listen_ctx = Self::listen_hp_context(target_id, delta, attacker_id, attack_type, by_damage);
        self.dispatch_event("OnListenHPChange", None, &mut listen_ctx)
    }

    fn hp_change_context(
        target_id: &str, delta: f64, attacker_id: Option<&str>, attack_type: &str,
        by_damage: bool, source_modifier_uid: Option<u64>,
    ) -> ExecutionContext {
        let mut hp_ctx = ExecutionContext::new(target_id.to_string(), "");
        hp_ctx.change_value = delta;
        hp_ctx.callback_modifier_uid = source_modifier_uid;
        if by_damage {
            if let Some(aid) = attacker_id.filter(|s| !s.is_empty()) {
                let mut dmeta = FxHashMap::default();
                dmeta.insert("AttackerID".to_string(), aid.to_string());
                hp_ctx.damage_meta = Some(dmeta);
            }
            hp_ctx.param_entity_id = attacker_id.map(str::to_string);
            hp_ctx.current_attack_type = attack_type.to_string();
            hp_ctx.param_flags.push("IsHPChangeByDamage".to_string());
        }
        hp_ctx
    }

    fn listen_hp_context(target_id: &str, delta: f64, attacker_id: Option<&str>, attack_type: &str, by_damage: bool) -> ExecutionContext {
        let mut listen_ctx = ExecutionContext::new(target_id.to_string(), "");
        listen_ctx.param_entity_id = Some(target_id.to_string());
        listen_ctx.param_entity2_id = attacker_id.map(str::to_string);
        listen_ctx.change_value = delta;
        if by_damage {
            listen_ctx.current_attack_type = attack_type.to_string();
            listen_ctx.param_flags.push("IsHPChangeByDamage".to_string());
        }
        listen_ctx
    }


    pub fn can_consume_sp_with_boost(&self, actor_id: &str, cost: i32) -> bool {
        if cost <= 0 {
            return true;
        }
        let extra = self.entity_boost_points.get(actor_id).copied().unwrap_or(0.0).max(0.0) as i32;
        self.sp.can_consume(cost - extra)
    }

    pub fn consume_sp_with_boost(&mut self, actor_id: &str, amount: i32, reason: &str) -> bool {
        self.pay_sp_with_boost(actor_id, amount, reason).is_some()
    }

    /// Actual team and personal charges before any BP-change listener can grant points.
    pub(crate) fn pay_sp_with_boost(
        &mut self, actor_id: &str, amount: i32, reason: &str,
    ) -> Option<(i32, i32)> {
        if amount <= 0 {
            return Some((0, 0));
        }
        if !self.can_consume_sp_with_boost(actor_id, amount) {
            return None;
        }
        let mut need = amount;
        let mut used_extra = 0i32;
        if let Some(&avail_raw) = self.entity_boost_points.get(actor_id) {
            let avail_extra = avail_raw.max(0.0) as i32;
            used_extra = need.min(avail_extra);
            if used_extra > 0 {
                self.entity_boost_points
                    .insert(actor_id.to_string(), (avail_extra - used_extra).max(0) as f64);
                need -= used_extra;
            }
        }
        let ok = if need > 0 {
            self.sp.consume(need, actor_id, reason, self.current_av)
        } else {
            true
        };
        if used_extra > 0 {
            let _ = self.check_property_changes(Some(actor_id));
        }
        if ok && !self.active_bp_features.is_empty() && !actor_id.is_empty() {
            let is_valid_actor = self
                .get_entity(actor_id)
                .is_some_and(|e| !e.is_enemy && e.current_hp > 0.0);
            if is_valid_actor {
                let feats: Vec<(String, String, String)> = self
                    .active_bp_features
                    .iter()
                    .map(|(m, (o, a))| (m.clone(), o.clone(), a.clone()))
                    .collect();
                for (mod_name, owner_id, ab_name) in feats {
                    let owner_alive = self
                        .get_entity(&owner_id)
                        .is_some_and(|e| e.current_hp > 0.0 || e.is_infinite_hp);
                    if !owner_alive {
                        continue;
                    }
                    let mut add_ctx = ExecutionContext::new(owner_id, ab_name);
                    add_ctx.ability_target_ids = vec![actor_id.to_string()];
                    let _ = self.add_modifier_with_lifecycle(
                        actor_id,
                        &mod_name,
                        &mod_name,
                        None,
                        None,
                        None,
                        false,
                        None,
                        false,
        FxHashMap::default(),
        FxHashMap::default(),
        false,
        &add_ctx,
                    );
                }
            }
        }
        ok.then_some((need, used_extra))
    }


    pub(crate) fn exec_arm_set_bp_feature(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.sync_views_fast();
        let mod_name = {
            let s = str_val(
                map.get("SpecialBpFeature")
                    .and_then(Value::as_object)
                    .and_then(|o| o.get("ModifierName")),
            );
            if s.is_empty() {
                str_val(map.get("ModifierName"))
            } else {
                s
            }
        };
        if !mod_name.is_empty() {
            let feature_owner = ctx
                .modifier_owner_id
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(ctx.caster_id.as_str())
                .to_string();
            if !feature_owner.is_empty() {
                self.active_bp_features
                    .insert(mod_name.clone(), (feature_owner.clone(), ctx.ability_name.clone()));
            }
            let targets: Vec<String> = if let Some(tt_spec) = map.get("TargetType") {
                resolve_target_type(self, Some(tt_spec), ctx)
            } else if feature_owner.is_empty() {
                Vec::new()
            } else {
                vec![feature_owner]
            };
            for tid in targets {
                let mut add_ctx = ctx.clone();
                add_ctx.ability_target_ids = vec![tid.clone()];
                let _ = self.add_modifier_with_lifecycle(
                    &tid,
                    &mod_name,
                    &mod_name,
                    None,
                    None,
                    None,
                    false,
                    None,
                    false,
        FxHashMap::default(),
        FxHashMap::default(),
        false,
        &add_ctx,
                )?;
            }
        }
        Ok(())
    }

    pub(crate) fn exec_arm_modify_damage_data(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        // Legacy Property/DamageProperty + Value schema (synthetic tests)
        if let Some(field) = map
            .get("Property")
            .or_else(|| map.get("DamageProperty"))
            .and_then(Value::as_str)
        {
            let val = self.eval_dynamic_value(map.get("Value"), ctx, 0.0);
            let op = map.get("ModifyType").and_then(Value::as_str).unwrap_or("Add");
            if let Some(dd) = ctx.damage_data.as_mut() {
                let cur = dd.get(field).copied().unwrap_or(0.0);
                let nxt = match op {
                    "Set" | "Replace" => val,
                    "Multiply" => cur * val,
                    _ => cur + val,
                };
                dd.insert(field.to_string(), nxt);
            }
        } else if ctx.damage_data.is_some() {
            // Official ConfigAbility top-level key schema (1-to-1 with modifier_ops.py)
            let mut updates: Vec<(String, f64, bool)> = Vec::new();
            for (k, v) in map {
                if matches!(k.as_str(), "$type" | "TargetType") {
                    continue;
                }
                if !matches!(v, Value::Number(_) | Value::Bool(_) | Value::Object(_)) {
                    continue;
                }
                let val = self.eval_dynamic_value(Some(v), ctx, 0.0);
                let is_set = matches!(
                    k.as_str(),
                    "AttackData_ConstFinalDamage"
                        | "AttackData_ElationPointNum"
                        | "AttackData_EnableElationPointMultiplier"
                        | "Attacker_FixedCriticalChance"
                        | "AttackData_ForceCritical"
                );
                updates.push((k.clone(), val, is_set));
            }
            if let Some(dd) = ctx.damage_data.as_mut() {
                for (k, val, is_set) in updates {
                    if is_set {
                        dd.insert(k, val);
                    } else {
                        *dd.entry(k).or_insert(0.0) += val;
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn exec_arm_modify_sp(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.sync_views_fast();
        let targets = if let Some(tt_spec) = map.get("TargetType") {
            resolve_target_type(self, Some(tt_spec), ctx)
        } else {
            vec![ctx
                .modifier_owner_id
                .clone()
                .unwrap_or_else(|| ctx.caster_id.clone())]
        };
        let mfunc = map
            .get("ModifyFunction")
            .and_then(Value::as_str)
            .unwrap_or("Add");
        let val = self.eval_dynamic_value(
            if map.contains_key("ModifyValue") {
                map.get("ModifyValue")
            } else {
                map.get("Value")
            },
            ctx,
            0.0,
        );
        let ignore_block = map
            .get("IgnoreBlock")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        for tid in targets {
            if tid.is_empty() || tid == "__LEVEL__" {
                continue;
            }
            let ep_tid = match self.get_entity(&tid) {
                Some(e) if e.is_memosprite && e.max_energy <= 0.0 => {
                    match e.master_name.clone() {
                        Some(mn) => mn,
                        None => continue,
                    }
                }
                Some(_) => tid.clone(),
                None => continue,
            };
            let (uses_special, is_blocked) = self
                .get_entity(&ep_tid)
                .map(|e| (e.uses_special_sp, e.blocked_command_types.contains("ModifySP")))
                .unwrap_or((false, false));
            if !ignore_block
                && (is_blocked
                    || (uses_special && !(mfunc == "Set" && ep_tid == ctx.caster_id)))
            {
                continue;
            }
            if let Some(e) = self.get_entity_mut(&ep_tid) {
                let max_ep = e.max_energy;
                match mfunc {
                    "Set" => {
                        e.energy = if max_ep > 0.0 {
                            val.clamp(0.0, max_ep)
                        } else {
                            val.max(0.0)
                        };
                    }
                    "Sub" | "Minus" => {
                        e.energy = (e.energy - val).max(0.0);
                    }
                    _ => {
                        e.energy = if max_ep > 0.0 {
                            (e.energy + val).clamp(0.0, max_ep)
                        } else {
                            (e.energy + val).max(0.0)
                        };
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn exec_arm_modify_sp_new(
        &mut self,
        t: &str,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.sync_views_fast();
        let targets = resolve_target_type(self, map.get("TargetType"), ctx);
        let sp_base = self.active_skill_sp_base.unwrap_or(0.0);
        let is_special = t == "RPG.GameCore.ModifySpecialSP";
        let ignore_block = map
            .get("IgnoreBlock")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || is_special;
        for tid in targets {
            if tid.is_empty() || tid == "__LEVEL__" {
                continue;
            }
            let ep_tid = match self.get_entity(&tid) {
                Some(e) if e.is_memosprite && e.max_energy <= 0.0 => {
                    match e.master_name.clone() {
                        Some(mn) => mn,
                        None => continue,
                    }
                }
                Some(_) => tid.clone(),
                None => continue,
            };
            let (uses_special, is_blocked) = self
                .get_entity(&ep_tid)
                .map(|e| (e.uses_special_sp, e.blocked_command_types.contains("ModifySP")))
                .unwrap_or((false, false));
            if !ignore_block && (is_blocked || uses_special) {
                continue;
            }
            let err = self.calculate_entity_stat(&ep_tid, StatType::Err, false, None);
            let max_ep = self
                .get_entity(&ep_tid)
                .map(|e| e.max_energy)
                .unwrap_or(0.0);
            if let Some(sv) = map.get("SetValue") {
                let cur_e = self.get_entity(&ep_tid).map(|e| e.energy).unwrap_or(0.0);
                let v = self.eval_dynamic_value(Some(sv), ctx, cur_e);
                if let Some(e) = self.get_entity_mut(&ep_tid) {
                    e.energy = if max_ep > 0.0 {
                        v.clamp(0.0, max_ep)
                    } else {
                        v.max(0.0)
                    };
                }
                self.check_property_changes(Some(&ep_tid))?;
                continue;
            }
            if let Some(sr) = map.get("SetMaxSPRatio") {
                let r = self.eval_dynamic_value(Some(sr), ctx, 0.0);
                if max_ep > 0.0 {
                    if let Some(e) = self.get_entity_mut(&ep_tid) {
                        e.energy = (max_ep * r).clamp(0.0, max_ep);
                    }
                    self.check_property_changes(Some(&ep_tid))?;
                }
                continue;
            }
            let mut total_gain = 0.0;
            if let Some(v) = map.get("AddValue") {
                total_gain += self.eval_dynamic_value(Some(v), ctx, 0.0) * err;
            }
            if let Some(v) = map.get("AddMaxSPRatio") {
                total_gain += max_ep * self.eval_dynamic_value(Some(v), ctx, 0.0) * err;
            }
            if let Some(v) = map.get("AddRatio") {
                self.skill_sp_ratio_granted = true;
                self.skill_sp_explicit_modify_granted = true;
                total_gain += sp_base * self.eval_dynamic_value(Some(v), ctx, 0.0) * err;
            }
            if let Some(v) = map.get("FixedAddValue") {
                total_gain += self.eval_dynamic_value(Some(v), ctx, 0.0);
            }
            if let Some(v) = map.get("FixedAddMaxSPRatio") {
                total_gain += max_ep * self.eval_dynamic_value(Some(v), ctx, 0.0);
            }
            if let Some(v) = map.get("FixedAddRatio") {
                self.skill_sp_ratio_granted = true;
                self.skill_sp_explicit_modify_granted = true;
                total_gain += sp_base * self.eval_dynamic_value(Some(v), ctx, 0.0);
            }
            if total_gain != 0.0 {
                let mut actual_gain = 0.0;
                if let Some(e) = self.get_entity_mut(&ep_tid) {
                    let prev = e.energy;
                    e.energy = if max_ep > 0.0 {
                        (e.energy + total_gain).clamp(0.0, max_ep)
                    } else {
                        (e.energy + total_gain).max(0.0)
                    };
                    actual_gain = e.energy - prev;
                }
                self.notify_clamped_property_change(
                    &ep_tid,
                    if is_special { "CurrentSpecialSP" } else { "CurrentSP" },
                    total_gain,
                )?;
                if self
                    .modifier_engine
                    .has_event_listeners("OnSPChange", Some(&ep_tid))
                {
                    let mut sp_ctx =
                        ExecutionContext::new(ctx.caster_id.clone(), ctx.ability_name.clone());
                    sp_ctx.param_entity_id = Some(ep_tid.clone());
                    sp_ctx.change_value = actual_gain;
                    sp_ctx.change_value2 = total_gain;
                    sp_ctx.change_raw_delta = total_gain;
                    sp_ctx.change_clamped_add = (total_gain - actual_gain).max(0.0);
                    if let Some(tag_obj) = map.get("Tag").and_then(Value::as_object) {
                        let ei = tag_obj.get("EnumIndex").and_then(Value::as_i64).unwrap_or(0) as i32;
                        let ev = tag_obj.get("Value").and_then(Value::as_i64).unwrap_or(0) as i32;
                        sp_ctx.sp_change_tags.push((ei, ev));
                    }
                    self.dispatch_event("OnSPChange", Some(&ep_tid), &mut sp_ctx)?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn exec_arm_set_hp(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.sync_views_fast();
        let targets = resolve_target_type(self, map.get("TargetType"), ctx);
        let change_reason = str_val(map.get("ChangeReason"));
        if map.contains_key("ModifyRatio") {
            let ratio = self.eval_dynamic_value(map.get("ModifyRatio"), ctx, -1.0);
            if ratio >= 0.0 {
                for tid in targets {
                    let eligible = self.get_entity(&tid).is_some_and(|e| {
                        if e.is_infinite_hp && change_reason == "DirtyHPDamage" {
                            return false;
                        }
                        e.current_hp > 0.0
                            || e.vm_limbo_pending
                            || e.in_deathrattle_limbo
                            || e.in_servant_init
                    });
                    if !eligible {
                        continue;
                    }
                    let max_hp = self.calculate_entity_stat(&tid, StatType::MaxHpPercent, false, None);
                    let mut delta = 0.0;
                    if let Some(e) = self.get_entity_mut(&tid) {
                        let eff_max = if max_hp > 0.0 { max_hp } else { e.base_max_hp };
                        let old_hp = e.current_hp;
                        e.current_hp = (eff_max * ratio).clamp(0.0, eff_max);
                        e.hp_explicitly_set = true;
                        if e.current_hp > 0.0 {
                            e.vm_limbo_pending = false;
                            e.vm_phase_change_pending = false;
                        }
                        delta = e.current_hp - old_hp;
                    }
                    if delta.abs() > 1e-6 {
                        self.sync_hp_shared_subtargets(&tid);
                        let mut hp_ctx = ExecutionContext::new(tid.clone(), "");
                        hp_ctx.param_entity_id = Some(ctx.caster_id.clone());
                        hp_ctx.change_value = delta;
                        hp_ctx.change_reason = change_reason.clone();
                        self.dispatch_event("OnHPChange", Some(&tid), &mut hp_ctx)?;
                        let mut l_ctx = ExecutionContext::new(tid.clone(), "");
                        l_ctx.param_entity_id = Some(tid.clone());
                        l_ctx.change_value = delta;
                        self.dispatch_event("OnListenHPChange", None, &mut l_ctx)?;
                    }
                }
            }
        } else {
            let val = self.eval_dynamic_value(
                map.get("ModifyValue").or_else(|| map.get("Value")),
                ctx,
                -1.0,
            );
            if val >= 0.0 {
                for tid in targets {
                    let eligible = self.get_entity(&tid).is_some_and(|e| {
                        if e.is_infinite_hp && change_reason == "DirtyHPDamage" {
                            return false;
                        }
                        e.current_hp > 0.0 || e.in_servant_init
                    });
                    if !eligible {
                        continue;
                    }
                    let max_hp = self.calculate_entity_stat(&tid, StatType::MaxHpPercent, false, None);
                    let mut delta = 0.0;
                    if let Some(e) = self.get_entity_mut(&tid) {
                        let eff_max = if max_hp > 0.0 { max_hp } else { e.base_max_hp.max(val) };
                        let old_hp = e.current_hp;
                        e.current_hp = val.clamp(0.0, eff_max);
                        e.hp_explicitly_set = true;
                        delta = e.current_hp - old_hp;
                    }
                    if delta.abs() > 1e-6 {
                        self.sync_hp_shared_subtargets(&tid);
                        let mut hp_ctx = ExecutionContext::new(tid.clone(), "");
                        hp_ctx.param_entity_id = Some(ctx.caster_id.clone());
                        hp_ctx.change_value = delta;
                        hp_ctx.change_reason = change_reason.clone();
                        self.dispatch_event("OnHPChange", Some(&tid), &mut hp_ctx)?;
                        let mut l_ctx = ExecutionContext::new(tid.clone(), "");
                        l_ctx.param_entity_id = Some(tid.clone());
                        l_ctx.change_value = delta;
                        self.dispatch_event("OnListenHPChange", None, &mut l_ctx)?;
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn exec_arm_lose_hp(
        &mut self,
        t: &str,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.sync_views_fast();
        let targets = resolve_target_type(self, map.get("TargetType"), ctx);
        let can_kill = map.get("CanKill").and_then(Value::as_bool).unwrap_or(false);
        let consume_shield = map
            .get("ConsumeShield")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let ratio_type = map
            .get("RatioType")
            .and_then(Value::as_str)
            .unwrap_or("CurrentHP");
        let has_dmg_val = map.contains_key("DamageValue") && !map.contains_key("Ratio");
        let has_ratio = map.contains_key("Ratio") || t == "RPG.GameCore.LoseHPByRatio";
        let ratio_or_val = self.eval_dynamic_value(
            if has_dmg_val {
                map.get("DamageValue")
            } else {
                map.get("Ratio")
                    .or_else(|| map.get("LoseHPValue"))
                    .or_else(|| map.get("Value"))
            },
            ctx,
            0.0,
        );
        let explicit_floor = map
            .get("Floor")
            .map(|v| self.eval_dynamic_value(Some(v), ctx, 1.0));
        let dyn_set = str_val(map.get("DynamicFloatSet"));
        for tid in targets {
            let max_hp = self.calculate_entity_stat(&tid, StatType::MaxHpPercent, false, None);
            let Some((cur_hp, is_enemy, is_inf, neg_enabled)) = self.get_entity(&tid).map(|e| {
                (
                    e.current_hp,
                    e.is_enemy,
                    e.is_infinite_hp || e.vm_phase_change_pending,
                    e.negative_hp_enabled,
                )
            }) else {
                continue;
            };
            if is_inf || cur_hp <= 0.0 {
                continue;
            }
            let raw_loss = if has_dmg_val || !has_ratio {
                ratio_or_val
            } else {
                let base = if ratio_type == "CurrentHP" {
                    cur_hp
                } else {
                    max_hp
                };
                base * ratio_or_val.min(1.0)
            };
            if raw_loss <= 0.0 {
                continue;
            }
            let _ = can_kill;
            let eff_floor = if let Some(fl) = explicit_floor {
                fl
            } else if is_enemy {
                0.0
            } else if neg_enabled {
                1.0
            } else if has_ratio
                && !has_dmg_val
                && ratio_type == "CurrentHP"
                && ratio_or_val >= 1.0 - 1e-6
            {
                0.0
            } else {
                1.0
            };
            let mut rem = raw_loss;
            let mut actual_loss = 0.0;
            let mut lock_hp_reached = false;
            let mut should_fire_mortal = false;
            let phase_floor = if self.hp_shared_no_sub_die.contains(&tid) {
                eff_floor.max(0.001)
            } else {
                eff_floor
            };
            let mut limbo_triggered = false;
            if consume_shield && rem > 0.0 {
                if is_enemy {
                    rem = self.intercept_single_block_damage(&tid, rem, false)?.0;
                }
                if rem > 0.0 {
                    rem = self.intercept_team_block_damage(&tid, rem)?;
                }
                if rem > 0.0 {
                    rem = self.absorb_entity_shield(&tid, rem, false)?.1;
                }
            }
            let killer = if ctx.caster_id == "__LEVEL__" || ctx.caster_id == tid {
                ctx.param_entity_id
                    .clone()
                    .unwrap_or_else(|| ctx.caster_id.clone())
            } else {
                ctx.caster_id.clone()
            };
            if let Some(main_id) = self.active_hp_shared_main(&tid) {
                if rem > 0.0 {
                    actual_loss = self.apply_shared_loss_ex(
                        &main_id,
                        rem,
                        &killer,
                        "",
                        eff_floor > 0.0,
                        false,
                        ctx.modifier_uid,
                    )?;
                }
                if actual_loss > 0.0 {
                    if self.diag.trace_enabled && is_enemy && actual_loss > 1000.0 {
                        self.diag.delay_diag.push((
                            self.current_av,
                            tid.clone(),
                            raw_loss,
                            actual_loss,
                            format!(
                                "lose_hp(ab={},src={},amt={actual_loss:.1})",
                                ctx.ability_name, ctx.caster_id
                            ),
                            self.current_turn_entity.clone().unwrap_or_default(),
                            Vec::new(),
                        ));
                    }
                    if !dyn_set.is_empty() && max_hp > 0.0 {
                        let key_hash = dotnet_hash(&dyn_set);
                        let value = actual_loss / max_hp;
                        let caster_id = ctx.caster_id.clone();
                        let previous = self
                            .entity_dynamics
                            .insert((caster_id.clone(), key_hash), value);
                        self.trace_direct_entity_dynamic_write(
                            "world.combat.lose_hp_direct_entity",
                            &caster_id,
                            key_hash,
                            previous,
                            value,
                        );
                    }
                }
                continue;
            }
            if let Some(e) = self.get_entity_mut(&tid) {
                let locked_floor = e.min_locked_hp_floor();
                let hp_floor = phase_floor.max(locked_floor);
                if hp_floor <= 0.0
                    && e.is_enemy
                    && !e.is_infinite_hp
                    && rem > 0.0
                    && e.current_hp > 0.0
                    && e.current_hp - rem <= 0.0
                {
                    should_fire_mortal = true;
                }
            }
            if should_fire_mortal {
                let mut mortal_ctx = ExecutionContext::new(&tid, "");
                mortal_ctx.param_entity_id = Some(ctx.caster_id.clone());
                mortal_ctx.change_value = rem;
                self.dispatch_event("OnBeforeMortallyWonded", Some(&tid), &mut mortal_ctx)?;
            }
            if let Some(e) = self.get_entity_mut(&tid) {
                let locked_floor = e.min_locked_hp_floor();
                let before_hp = e.current_hp;
                if locked_floor > 0.0
                    && before_hp >= locked_floor - 1e-6
                    && before_hp - rem < locked_floor
                {
                    lock_hp_reached = true;
                }
                let hp_floor = phase_floor.max(locked_floor);
                if hp_floor <= 0.0
                    && e.is_enemy
                    && !e.is_infinite_hp
                    && rem > 0.0
                    && before_hp > 0.0
                    && before_hp - rem <= 0.0
                    && e.monster_phase.max(1) < e.max_phase.max(1)
                {
                    e.vm_limbo_pending = true;
                    limbo_triggered = true;
                }
                actual_loss = (e.current_hp - hp_floor).min(rem).max(0.0);
                if actual_loss > 0.0 {
                    e.current_hp -= actual_loss;
                }
            }
            if lock_hp_reached {
                let mut lock_ctx = ExecutionContext::new(&tid, "");
                lock_ctx.param_entity_id = Some(tid.clone());
                self.dispatch_event("OnLockHPThresholdReached", Some(&tid), &mut lock_ctx)?;
            }
            if actual_loss > 0.0 {
                if self.diag.trace_enabled && is_enemy && actual_loss > 1000.0 {
                    self.diag.delay_diag.push((
                        self.current_av,
                        tid.clone(),
                        raw_loss,
                        actual_loss,
                        format!("lose_hp(ab={},src={},amt={actual_loss:.1})", ctx.ability_name, ctx.caster_id),
                        self.current_turn_entity.clone().unwrap_or_default(),
                        Vec::new(),
                    ));
                }
                if !dyn_set.is_empty() && max_hp > 0.0 {
                    let key_hash = dotnet_hash(&dyn_set);
                    let value = actual_loss / max_hp;
                    let caster_id = ctx.caster_id.clone();
                    let previous = self
                        .entity_dynamics
                        .insert((caster_id.clone(), key_hash), value);
                    self.trace_direct_entity_dynamic_write(
                        "world.combat.lose_hp_direct_entity",
                        &caster_id,
                        key_hash,
                        previous,
                        value,
                    );
                }
                let killer = if ctx.caster_id == "__LEVEL__" || ctx.caster_id == tid {
                    ctx.param_entity_id.as_deref().unwrap_or(&ctx.caster_id)
                } else {
                    &ctx.caster_id
                };
                self.sync_damaged_parts(&tid, killer)?;
                self.emit_hp_change_ex(&tid, -actual_loss, None, "", false, ctx.modifier_uid)?;
                let became_dead = is_enemy
                    && !is_inf
                    && self
                        .get_entity(&tid)
                        .is_some_and(|e| e.current_hp <= 0.0 && !e.vm_limbo_pending);
                if became_dead {
                    self.enter_hit_limbo(&tid, killer)?;
                }
            }
            if limbo_triggered {
                let eff_killer = if ctx.caster_id == "__LEVEL__" || ctx.caster_id == tid {
                    ctx.param_entity_id
                        .clone()
                        .unwrap_or_else(|| ctx.caster_id.clone())
                } else {
                    ctx.caster_id.clone()
                };
                self.trigger_or_defer_limbo(&tid, &eff_killer)?;
            }
        }
        self.settle_out_of_attack_deaths()?;
        Ok(())
    }

    pub(crate) fn exec_arm_reinit_property(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.sync_views_fast();
        let mut targets = resolve_target_type(self, map.get("TargetType"), ctx);
        if targets.is_empty() {
            targets.push(
                ctx.modifier_owner_id
                    .clone()
                    .unwrap_or_else(|| ctx.caster_id.clone()),
            );
        }
        let prop = map.get("Property").and_then(Value::as_str).unwrap_or("");
        let val = self.eval_dynamic_value(map.get("InitValue"), ctx, 0.0);
        let has_min = map.contains_key("MinValue");
        let has_max = map.contains_key("MaxValue");
        let min_v = if has_min {
            Some(self.eval_dynamic_value(map.get("MinValue"), ctx, 0.0))
        } else {
            None
        };
        let max_v = if has_max {
            Some(self.eval_dynamic_value(map.get("MaxValue"), ctx, 0.0))
        } else {
            None
        };
        for tid in targets {
            if !prop.is_empty() && (has_min || has_max) {
                let is_zero = min_v.is_some_and(|v| v.abs() < 1e-12)
                    && max_v.is_some_and(|v| v.abs() < 1e-12);
                self.modifier_engine
                    .set_reinit_zero_prop(&tid, prop, is_zero);
            }
            if prop == "BaseHP" && val > 0.0 {
                if let Some(e) = self.get_entity_mut(&tid) {
                    e.base_max_hp = val;
                    e.base_white_hp = val;
                    if e.current_hp > val {
                        e.current_hp = val;
                    }
                }
                self.sync_views_fast();
            } else if prop == "BaseSpeed" && val > 0.0 {
                if let Some(e) = self.get_entity_mut(&tid) {
                    e.base_speed = val;
                    e.base_white_speed = val;
                    e.initial_override_base_speed = val;
                }
                self.sync_views_fast();
            } else if prop == "ElationEchoPoint" && has_max {
                let mv = max_v.unwrap_or(0.0).max(0.0);
                if let Some(e) = self.get_entity_mut(&tid) {
                    e.elation_echo_point_max = Some(mv);
                }
            }
        }
        if !prop.is_empty() && (has_min || has_max) {
            self.sync_views_fast();
        }
        Ok(())
    }

    pub(crate) fn exec_arm_force_kill(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.sync_views_fast();
        let targets = resolve_target_type(self, map.get("TargetType"), ctx);
        if self.strict_unknown_tasks && map.get("AllowRevive").and_then(Value::as_bool) == Some(true)
            && targets.iter().any(|id| self.get_entity(id).is_some_and(crate::vm::death::is_challenge_avatar))
        {
            return Err(format!("{} ForceKill.AllowRevive=true: unverified avatar death handling for {targets:?}", ctx.ability_name));
        }
        let mute_death = map
            .get("MuteAllTriggerDeath")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mute_hp_change = map
            .get("MuteHpChange")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        for tid in targets {
            let Some((
                is_enemy,
                is_memosprite,
                is_battle_event,
                is_countdown,
                master_name,
                prev_hp,
                in_limbo_now,
                pending_dr_now,
            )) = self.get_entity(&tid).map(|e| {
                (
                    e.is_enemy,
                    e.is_memosprite,
                    e.is_battle_event,
                    e.is_countdown,
                    e.master_name.clone(),
                    e.current_hp,
                    e.in_deathrattle_limbo,
                    e.pending_deathrattle_actions,
                )
            })
            else {
                continue;
            };
            if is_enemy
                && in_limbo_now
                && pending_dr_now > 0
                && self.modifier_engine.has_behavior_flag(&tid, "Deathrattle", None)
            {
                if let Some(e) = self.get_entity_mut(&tid) {
                    e.die_immediately_after_deathrattle = true;
                }
                continue;
            }
            if is_enemy
                && !in_limbo_now
                && prev_hp > 0.0
                && !mute_death
                && self.modifier_engine.has_behavior_flag(&tid, "Deathrattle", None)
            {
                if let Some(e) = self.get_entity_mut(&tid) {
                    e.current_hp = 0.0;
                }
                self.enter_hit_limbo(&tid, &ctx.caster_id)?;
                continue;
            }
            if is_memosprite {
                let mut dr_ctx = ExecutionContext::new(&tid, "");
                dr_ctx.param_entity_id = Some(tid.clone());
                self.dispatch_event("OnDeathrattle", Some(&tid), &mut dr_ctx)?;
                if let Some(mname) = master_name.as_deref() {
                    let mut tdr_ctx = ExecutionContext::new(mname, "");
                    tdr_ctx.param_entity_id = Some(tid.clone());
                    self.dispatch_event("OnTriggerDeathrattle", Some(mname), &mut tdr_ctx)?;
                }
                if !mute_death {
                    let mut has_enemy_td =
                        self.has_enemy_cast_trigger_death_modifier(&tid);
                    if !has_enemy_td {
                        if let Some(mname) = master_name.as_deref() {
                            has_enemy_td =
                                self.has_enemy_cast_trigger_death_modifier(mname);
                        }
                    }
                    if has_enemy_td {
                        let mut td_ctx = ExecutionContext::new(&tid, "");
                        td_ctx.param_entity_id = Some(tid.clone());
                        self.dispatch_event("OnTriggerDeath", Some(&tid), &mut td_ctx)?;
                    }
                }
            }
            let was_revivable = self.get_entity(&tid).is_some_and(|e| e.in_revivable_limbo);
            if !mute_death && (prev_hp > 0.0 || is_memosprite || was_revivable) {
                let mut obd_ctx = ExecutionContext::new(&tid, "");
                obd_ctx.param_entity_id = Some(ctx.caster_id.clone());
                self.dispatch_event("OnBeforeDying", Some(&tid), &mut obd_ctx)?;
            }
            let (was_limbo, was_deferred_die, deferred_killer, was_deferred_insert_killer) =
                if let Some(e) = self.get_entity_mut(&tid) {
                    let wl = e.in_deathrattle_limbo || e.in_attack_limbo || e.vm_limbo_pending;
                    let wd = e.deferred_listen_die;
                    let dk = std::mem::take(&mut e.deferred_listen_die_killer);
                    let dik = std::mem::take(&mut e.deferred_insert_death_killer);
                    e.current_hp = 0.0;
                    e.in_attack_limbo = false;
                    e.in_revivable_limbo = false;
                    e.in_deathrattle_limbo = false;
                    e.vm_limbo_pending = false;
                    e.vm_phase_change_pending = false;
                    e.deferred_listen_die = false;
                    e.die_immediately_after_deathrattle = false;
                    e.pending_deathrattle_actions = 0;
                    e.locked_hp_thresholds.clear();
                    (wl, wd, dk, dik)
                } else {
                    (false, false, String::new(), String::new())
                };
            if !mute_hp_change && !is_enemy && prev_hp > 0.0 {
                self.emit_hp_change(&tid, -prev_hp, None, "ForceKill", false)?;
            }
            self.ready_queue.retain(|n| n != &tid);
            self.natural_due_names.remove(&tid);
            self.pending_dying_entities.retain(|(n, _)| n != &tid);
            self.pending_limbo_after_dying.retain(|(n, _)| n != &tid);
            self.pending_skip_dead_enemies.retain(|(n, _)| n != &tid);
            if is_enemy
                && !mute_death
                && (prev_hp > 0.0
                    || was_deferred_die
                    || was_limbo
                    || !was_deferred_insert_killer.is_empty())
            {
                let eff_killer = if !deferred_killer.is_empty() {
                    deferred_killer
                } else if !was_deferred_insert_killer.is_empty() {
                    was_deferred_insert_killer
                } else {
                    ctx.caster_id.clone()
                };
                self.dispatch_listen_die_once(&tid, &eff_killer)?;
            }
            if is_enemy {
                if let Some(e) = self.get_entity_mut(&tid) {
                    e.removed_from_battle = true;
                }
            }
            if is_battle_event {
                self.sync_views_fast();
                let mut be_die_ctx = ExecutionContext::new(&tid, "");
                be_die_ctx.param_entity_id = Some(tid.clone());
                self.dispatch_event("OnListenBattleEventDie", None, &mut be_die_ctx)?;
            }
            self.destroy_all_modifiers_with_lifecycle(&tid)?;
            if is_battle_event || is_countdown || is_memosprite {
                if self.current_turn_entity.as_deref() == Some(tid.as_str()) {
                    self.current_turn_entity = None;
                }
            }
            if !is_enemy && !mute_death && (prev_hp > 0.0 || is_memosprite || was_revivable) {
                let mut die_ctx = ExecutionContext::new(&tid, "");
                die_ctx.param_entity_id = Some(tid.clone());
                die_ctx.param_entity2_id = Some(ctx.caster_id.clone());
                self.dispatch_event("OnListenCharacterDie", None, &mut die_ctx)?;
            }
            if is_battle_event || is_countdown {
                if let Some(be_list) = self.named_targets_map.get_mut("BattleEventEntityList") {
                    be_list.retain(|n| n != &tid);
                }
                self.entities.retain(|e| e.name != tid);
                self.mark_entities_dirty();
            }
        }
        Ok(())
    }

    pub(crate) fn exec_arm_trigger_break(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.sync_views_fast();
        let targets = resolve_target_type(self, map.get("TargetType"), ctx);
        let atk_id = ctx.caster_id.clone();
        let atk_elem = self
            .get_entity(&atk_id)
            .map(|e| e.element.clone())
            .filter(|s| !s.is_empty());
        for tid in targets {
            let Some((alive, is_broken, max_t, cur_t, first_weak)) = self
                .get_entity(&tid)
                .map(|e| {
                    (
                        e.current_hp > 0.0 || e.is_infinite_hp,
                        e.is_broken,
                        e.max_toughness,
                        e.current_toughness,
                        e.weaknesses.first().cloned(),
                    )
                })
            else {
                continue;
            };
            if !alive || is_broken || max_t <= 0.0 || cur_t <= 0.0 {
                continue;
            }
            let el = first_weak
                .or_else(|| atk_elem.clone())
                .unwrap_or_else(|| "Fire".to_string());
            self.apply_toughness_reduction(
                &atk_id,
                &tid,
                &el,
                cur_t,
                &ctx.ability_name,
                None,
            )?;
        }
        Ok(())
    }

    pub(crate) fn exec_arm_set_stance_count(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.sync_views_fast();
        let mut targets = if map.get("TargetType").is_some() {
            resolve_target_type(self, map.get("TargetType"), ctx)
        } else {
            Vec::new()
        };
        if targets.is_empty() {
            let fb = ctx
                .modifier_owner_id
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(&ctx.caster_id)
                .to_string();
            if !fb.is_empty() {
                targets.push(fb);
            }
        }
        let cnt_spec = map
            .get("StanceCount")
            .or_else(|| map.get("Count"))
            .or_else(|| map.get("Value"));
        let explicit_cnt = cnt_spec
            .map(|v| (self.eval_dynamic_num(v, ctx, 1.0).round() as i32).max(0));
        for tid in targets {
            if tid.is_empty() || tid == "__LEVEL__" {
                continue;
            }
            if let Some(e) = self.get_entity_mut(&tid) {
                if let Some(cnt) = explicit_cnt {
                    e.current_stance_count = cnt;
                    if cnt > 0 {
                        e.max_stance_count = e.max_stance_count.max(1).max(cnt);
                    }
                } else {
                    e.current_stance_count = e.max_stance_count.max(1);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn exec_arm_trigger_stance_count_down(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        // 1-to-1 with Python stage_ops.py::_op_trigger_stance_count_down + enemy_port.py::break_entity_toughness_and_deduct_hp
        self.sync_views_fast();
        let targets = resolve_target_type(self, map.get("TargetType"), ctx);
        for tid in targets {
            let Some((cur_hp, is_inf, max_t, tgt_lvl, q_res)) = self.get_entity(&tid).map(|e| {
                (
                    e.current_hp,
                    e.is_infinite_hp || e.vm_phase_change_pending,
                    e.max_toughness,
                    e.level.max(1),
                    e.damage_res.get("Quantum").copied().unwrap_or(0.0),
                )
            }) else {
                continue;
            };
            if cur_hp <= 0.0 {
                continue;
            }
            let (break_dmg, b_base, b_def_shred, b_vuln) = if max_t > 0.0 {
                let base_break = crate::damage::avatar_break_base_damage(tgt_lvl);
                let def_shred = self.calculate_entity_stat(&tid, StatType::DefShred, false, None);
                let def_mult = defense_multiplier(
                    tgt_lvl,
                    tgt_lvl,
                    self.defense_before_shred(&tid),
                    def_shred,
                );
                let res_mult = (1.0 - q_res).max(0.0);
                let vuln_mult =
                    1.0 + self.calculate_entity_stat(&tid, StatType::Vulnerability, false, None);
                (
                    base_break * 0.5 * (0.5 + max_t / 120.0) * def_mult * res_mult * vuln_mult * 0.9,
                    base_break,
                    def_shred,
                    vuln_mult,
                )
            } else {
                (0.0, 0.0, 0.0, 1.0)
            };
            if let Some(e) = self.get_entity_mut(&tid) {
                e.current_toughness = 0.0;
                e.is_broken = true;
                if e.distance_remaining < 1e9 {
                    e.distance_remaining += 2500.0;
                }
            }
            let attacker_id = if ctx.caster_id == "__LEVEL__" || ctx.caster_id == tid {
                ctx.param_entity_id
                    .clone()
                    .unwrap_or_else(|| ctx.caster_id.clone())
            } else {
                ctx.caster_id.clone()
            };
            if !is_inf && break_dmg > 0.0 {
                let (_shd_abs, break_rem) = self.absorb_entity_shield(&tid, break_dmg, true)?;
                if break_rem > 0.0 {
                    if let Some(main_id) = self.active_hp_shared_main(&tid) {
                        self.apply_shared_loss(
                            &main_id,
                            break_rem,
                            &attacker_id,
                            "ElementDamage",
                            false,
                        )?;
                    } else {
                        let mut lock_hp_reached = false;
                        let mut limbo_triggered = false;
                        let mut should_fire_mortal = false;
                        let phase_floor = if self.hp_shared_no_sub_die.contains(&tid) {
                            0.001
                        } else {
                            0.0
                        };
                        let mut rem = break_rem;
                        if let Some(te) = self.get_entity_mut(&tid) {
                            let locked_floor = te.min_locked_hp_floor();
                            let old_hp = te.current_hp;
                            if locked_floor > 0.0
                                && old_hp >= locked_floor - 1e-6
                                && old_hp - rem < locked_floor - 1e-6
                            {
                                lock_hp_reached = true;
                                rem = (old_hp - locked_floor).max(0.0);
                            }
                            if phase_floor <= 0.0
                                && locked_floor <= 0.0
                                && te.is_enemy
                                && !te.is_infinite_hp
                                && rem > 0.0
                                && old_hp > 0.0
                                && old_hp - rem <= 0.0
                            {
                                if te.monster_phase.max(1) < te.max_phase.max(1) {
                                    te.vm_limbo_pending = true;
                                    limbo_triggered = true;
                                } else {
                                    should_fire_mortal = true;
                                }
                            }
                        }
                        if should_fire_mortal {
                            let mut mortal_ctx = ExecutionContext::new(&tid, "");
                            mortal_ctx.param_entity_id = Some(attacker_id.clone());
                            mortal_ctx.change_value = rem;
                            mortal_ctx
                                .param_flags
                                .push("IsHPChangeByDamage".to_string());
                            self.dispatch_event(
                                "OnBeforeMortallyWonded",
                                Some(&tid),
                                &mut mortal_ctx,
                            )?;
                        }
                        let mut actual_loss = 0.0;
                        let mut killed = false;
                        if let Some(te) = self.get_entity_mut(&tid) {
                            if !te.is_infinite_hp && !te.vm_phase_change_pending {
                                let was_alive = te.current_hp > 0.0;
                                let locked_floor = te.min_locked_hp_floor();
                                let hp_floor = locked_floor.max(phase_floor);
                                let old_hp = te.current_hp;
                                if locked_floor > 0.0
                                    && old_hp >= locked_floor - 1e-6
                                    && old_hp - rem < locked_floor - 1e-6
                                {
                                    lock_hp_reached = true;
                                }
                                actual_loss = (old_hp - hp_floor).min(rem).max(0.0);
                                if actual_loss > 0.0 {
                                    te.current_hp -= actual_loss;
                                }
                                if was_alive
                                    && te.current_hp <= 0.0
                                    && !te.is_infinite_hp
                                    && !te.vm_limbo_pending
                                {
                                    killed = true;
                                }
                            }
                        }
                        if lock_hp_reached {
                            let mut lock_ctx = ExecutionContext::new(&tid, "");
                            lock_ctx.param_entity_id = Some(tid.clone());
                            self.dispatch_event(
                                "OnLockHPThresholdReached",
                                Some(&tid),
                                &mut lock_ctx,
                            )?;
                        }
                        if actual_loss > 0.0 {
                            self.sync_damaged_parts(&tid, &attacker_id)?;
                            self.emit_hp_change(
                                &tid,
                                -actual_loss,
                                Some(&attacker_id),
                                "ElementDamage",
                                true,
                            )?;
                        }
                        if killed {
                            self.enter_hit_limbo(&tid, &attacker_id)?;
                        }
                        if limbo_triggered {
                            self.trigger_or_defer_limbo(&tid, &attacker_id)?;
                        }
                    }
                }
            }
            if self.diag.trace_enabled {
                let after_hp = self.get_entity(&tid).map(|e| e.current_hp).unwrap_or(0.0);
                self.diag.delay_diag.push((
                    self.current_av,
                    tid.clone(),
                    cur_hp,
                    after_hp,
                    format!("stance_cd(lvl={tgt_lvl},base={b_base:.1},ds={b_def_shred:.3},qr={q_res:.3},vm={b_vuln:.3},brk_dmg={break_dmg:.1})"),
                    self.current_turn_entity.clone().unwrap_or_default(),
                    Vec::new(),
                ));
            }
        }
        self.settle_out_of_attack_deaths()?;
        Ok(())
    }

    fn settle_out_of_attack_deaths(&mut self) -> Result<(), String> {
        if self.attack_scope_depth > 0
            || self.in_after_attack
            || self.merged_attack_scope_active
            || self.pending_after_attack.is_some()
        {
            return Ok(());
        }
        if self.in_make_limbo_die {
            self.limbo_die_rerun_requested = true;
            return Ok(());
        }
        while !self.pending_dying_entities.is_empty() || !self.pending_limbo_after_dying.is_empty()
        {
            self.in_make_limbo_die = true;
            self.limbo_die_rerun_requested = false;
            let res = self.settle_attack_boundary();
            self.in_make_limbo_die = false;
            res?;
            if self.attack_scope_depth > 0
                || self.in_after_attack
                || self.merged_attack_scope_active
                || self.pending_after_attack.is_some()
            {
                break;
            }
            if !self.limbo_die_rerun_requested
                && self.pending_dying_entities.is_empty()
                && self.pending_limbo_after_dying.is_empty()
            {
                break;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    impl BattleWorld {
        fn run_damage(
            &mut self,
            map: &serde_json::Map<String, Value>,
            ctx: &mut ExecutionContext,
            can_suspend: bool,
        ) -> Result<Option<Box<DamageFrame>>, String> {
            match self.run_damage_task(map, ctx, can_suspend) {
                Ok(()) => Ok(None),
                Err(stop) => stop.into_crit_for_test(ctx).map(Some),
            }
        }
    }

    #[test]
    fn single_block_intercepts_only_the_first_live_positive_shield() {
        let mut world = BattleWorld::new();
        world.add_entity(Entity::new(EntityId(1), "actor", 100., 1000., false));
        for (name, value) in [("empty", 0.), ("first", 7.), ("second", 10.)] {
            world.bundle_mut().load_global_modifier_value(
                name,
                &json!({"BehaviorFlagList":["SingleBlock"]}),
            );
            let uid = world.grant_modifier_simple("actor", "actor", name).unwrap().unwrap();
            world.modifier_engine.get_modifier_mut(uid).unwrap().single_block_cur = value;
        }
        assert_eq!(world.intercept_single_block_damage("actor", 9., true).unwrap(), (0., Some(2.)));
        assert_eq!(world.get_entity("actor").unwrap().current_hp, 998.);
        assert!(!world.modifier_engine.has_modifier("actor", "first", None));
        let second = world.modifier_engine.owner_modifier_uids_slice("actor", Some("second"))[0];
        assert_eq!(world.modifier_engine.get_modifier(second).unwrap().single_block_cur, 10.);
    }

    #[test]
    fn hit_hooks_see_listeners_added_earlier_in_the_same_hit() {
        let mut world = BattleWorld::new();
        world.add_entity(Entity::new(EntityId(1), "actor", 100., 1000., false));
        world.add_entity(Entity::new(EntityId(2), "target", 100., 2000., true));
        world.bundle_mut().load_global_modifier_value(
            "install",
            &json!({"_CallbackList":[{"Event":"OnBeforeHitAll", "CallbackConfig":[{
                "$type":"RPG.GameCore.AddModifier", "ModifierName":"watch",
                "TargetType":{"Alias":"ParamEntity"}
            }]}]}),
        );
        let record_hp = |alias: &str, key: i32| json!({
            "$type":"RPG.GameCore.SetDynamicValueByProperty", "DynamicKey":{"Hash":key},
            "ReadTargetType":{"Alias":alias}, "Property":"CurrentHP"
        });
        world.bundle_mut().load_global_modifier_value(
            "watch",
            &json!({"_CallbackList":[
                {"Event":"OnListenBeforeHitAll", "CallbackConfig":[record_hp("ParamEntity2", 1)]},
                {"Event":"OnBeforeBeingHitAll", "CallbackConfig":[record_hp("ParamEntity", 2)]}
            ]}),
        );
        world.grant_modifier_simple("actor", "actor", "install").unwrap().unwrap();
        let mut ctx = ExecutionContext::new("actor", "hit");
        ctx.param_entity_id = Some("parent".into());
        ctx.param_entity2_id = Some("outer".into());
        ctx.ability_target_ids.push("target".into());
        let hit = json!({"TargetType":{"Alias":"AbilityTargetEntity"},
            "AttackProperty":{"DamagePercentage":1.0}});
        world.run_damage(hit.as_object().unwrap(), &mut ctx, false).unwrap();
        assert_eq!(world.entity_dynamics.get_str("actor", 1), Some(2000.));
        assert_eq!(world.entity_dynamics.get_str("actor", 2), Some(1000.));
        assert_eq!(ctx.param_entity_id.as_deref(), Some("parent"));
        assert_eq!(ctx.param_entity2_id.as_deref(), Some("outer"));
    }

    #[test]
    fn zero_crit_audit_only_counts_eligible_hits_and_never_draws() {
        let mut world = BattleWorld::new();
        world.set_free_run_rng_seed(Some(71));
        let ctx = ExecutionContext::new("actor", "hit");
        let input = DamageInput { crit_rate: 0., ..Default::default() };
        let roll = |w: &BattleWorld, hit| w.roll_damage(hit, &ctx, "actor", "target", true);
        assert!(!roll(&world, input).unwrap().unwrap().is_crit);
        assert!(world.first_zero_crit().is_none());
        world.audit_deterministic_crits().unwrap();
        world.pause_crits(true).unwrap();
        for hit in [
            DamageInput { attacker_is_enemy: true, ..input },
            DamageInput { is_true_damage: true, ..input },
            DamageInput { force_crit: Some(false), ..input },
            DamageInput { force_crit: Some(true), ..input },
            DamageInput { crit_rate: 1., ..input },
            DamageInput { crit_rate: 1.1, ..input },
        ] {
            assert_eq!(roll(&world, hit).unwrap(), Some(calculate_damage(&hit)));
        }
        let invalid = world.clone();
        assert!(roll(&invalid, DamageInput { crit_rate: f64::NEG_INFINITY, ..input }).is_err());
        assert!(invalid.first_zero_crit().is_none());
        let branch = world.clone();
        assert!(!roll(&branch, input).unwrap().unwrap().is_crit);
        assert!(world.first_zero_crit().is_none());
        let zero = branch.first_zero_crit().unwrap();
        assert_eq!((zero.cursor, zero.rate, zero.id.occurrence), (0, 0., 0));
        assert_eq!(zero.id.target.as_deref(), Some("target"));
        assert!(branch.pending_random().is_none());
        assert!(roll(&branch, DamageInput { crit_rate: 0.5, ..input }).unwrap().is_none());
        let point = branch.pending_random().unwrap();
        assert_eq!((point.id, point.cursor), (zero.id, 0));
        assert_eq!(branch.random_cursor(), 0);
    }

    #[test]
    fn expected_crit_preserves_real_triggers_and_single_hit_thresholds() {
        let mut world = BattleWorld::new();
        world.set_free_run_rng_seed(Some(71));
        let mut actor = Entity::new(EntityId(1), "actor", 100., 1000., false);
        actor.base_crit_rate = 0.75;
        actor.base_crit_dmg = 1.;
        world.add_entity(actor);
        world.add_entity(Entity::new(EntityId(2), "target", 100., 5000., true));
        let mut ctx = ExecutionContext::new("actor", "hit");
        ctx.ability_target_ids.push("target".into());
        let task = json!({"TargetType":{"Alias":"AbilityTargetEntity"},
            "AttackProperty":{"DamagePercentage":1.0}});
        let map = task.as_object().unwrap();
        let mut native = world.clone();
        native.require_natural_rng().unwrap();
        assert!(native.expect_ordinary_crits().is_err());
        world.expect_ordinary_crits().unwrap();
        world.finish_random_controls().unwrap();
        assert!(world.require_natural_rng().is_err());
        world.pause_crits(true).unwrap();
        let mut ordinary = world.clone();
        assert!(ordinary.run_damage(map, &mut ctx.clone(), true).unwrap().is_none());
        let mean = ordinary.damage_log[0].breakdown;
        assert_eq!(mean.expected_crit_rate, Some(0.75));
        assert_eq!(mean.crit_mult, 1.75);
        assert!(!mean.is_crit);
        assert_eq!(ordinary.random_cursor(), 0);
        let loss = 5000. - ordinary.get_entity("target").unwrap().current_hp;
        assert!((loss - mean.final_damage).abs() < 1e-8);

        for (floor, phases) in [(0., 1), (0., 2), (100., 1)] {
            let mut gate = world.clone();
            let target = gate.get_entity_mut("target").unwrap();
            target.current_hp = mean.final_damage + floor;
            target.max_phase = phases;
            target.locked_hp_thresholds.insert("phase".into(), floor);
            let mut pending = ctx.clone();
            let frame = gate.run_damage(map, &mut pending, true).unwrap().unwrap();
            let point = gate.pending_random().unwrap();
            assert_eq!(point.candidates[0].probability, 0.75);
            for choice in ["true", "false"] {
                let mut branch = gate.clone();
                let index = branch.resolve_random(&point.id, Some(choice)).unwrap();
                branch.resume_damage(frame.clone(), &mut pending.clone(), index == 0).map_err(Stop::error).unwrap();
                let target = branch.get_entity("target").unwrap();
                assert_eq!(target.current_hp == floor, choice == "true");
                assert_eq!(target.vm_limbo_pending, choice == "true" && phases > 1);
            }
        }

        let pred = json!({"$type":"RPG.GameCore.ByIsDamageCritical", "Inverse":true});
        world.bundle_mut().load_global_modifier_value("watch", &json!({"_CallbackList":[{
            "Event":"OnAfterHit", "CallbackConfig":[{
                "$type":"RPG.GameCore.PredicateTaskList", "Predicate":pred,
                "SuccessTaskList":[{"$type":"RPG.GameCore.ModifyTeamBoostPoint", "AddValue":1}]
            }]
        }]}));
        world.grant_modifier_simple("actor", "actor", "watch").unwrap().unwrap();
        let frame = world.run_damage(map, &mut ctx, true).unwrap().unwrap();
        let point = world.pending_random().unwrap();
        for (choice, crit) in [("true", true), ("false", false)] {
            let mut branch = world.clone();
            let index = branch.resolve_random(&point.id, Some(choice)).unwrap();
            branch.resume_damage(frame.clone(), &mut ctx.clone(), index == 0).map_err(Stop::error).unwrap();
            assert_eq!(branch.sp.current_sp, world.sp.current_sp + i32::from(!crit));
            let hit = branch.damage_log[0].breakdown;
            assert_eq!(hit.is_crit, crit);
            assert_eq!(hit.expected_crit_rate, None);
            assert_eq!(hit.crit_mult, if crit { 2. } else { 1. });
        }

        // A late listener must not interpret a mean as a negative result, even inverted.
        ctx.damage_data = Some([("ExpectedCritRate".into(), 0.75)].into_iter().collect());
        let compiled = crate::vm::ir::CompiledPredNode::from_json(Some(&pred));
        let result = crate::vm::predicates::eval_compiled_pred_node(&ordinary, &compiled, &ctx);
        assert!(result.is_err());
        assert!(ordinary.random_error().unwrap().contains("requires native replay"));
    }

    #[test]
    fn crit_frame_keeps_final_hit_and_restores_outer_damage_scope_even_on_error() {
        let mut world = BattleWorld::new();
        world.set_free_run_rng_seed(Some(71));
        let mut actor = Entity::new(EntityId(1), "actor", 100.0, 1000.0, false);
        actor.base_atk = 100.0;
        actor.base_crit_rate = 0.1;
        actor.max_energy = 100.0;
        world.add_entity(actor);
        let mut target = Entity::new(EntityId(2), "target", 100.0, 5000.0, true);
        target.max_toughness = 90.0;
        target.current_toughness = 90.0;
        target.weaknesses.push("Quantum".into());
        world.add_entity(target);
        world.bundle_mut().load_global_modifier_value(
            "bonus",
            &json!({"_CallbackList":[{
                "Event":"OnBeforeHit", "CallbackConfig":[{
                    "$type":"RPG.GameCore.ModifyDamageData", "Attacker_FixedCriticalChance":0.375
                }]
            }]}),
        );
        world
            .grant_modifier_simple("actor", "actor", "bonus")
            .unwrap()
            .unwrap();
        world.active_skill_sp_base = Some(20.0);
        world.apc_defer_depth = 2;
        world.modifier_engine.active_hit_order_cutoff = Some(u64::MAX);
        let mut ctx = ExecutionContext::new("actor", "hit");
        ctx.param_entity_id = Some("parent".into());
        ctx.param_entity_stack.push(None);
        ctx.current_damage_defender = Some("parent".into());
        ctx.damage_tags.push("nested".into());
        ctx.attack_target_ids.push("parent".into());
        ctx.ability_target_ids.push("target".into());
        let task = json!({"TargetType":{"Alias":"AbilityTargetEntity"},
            "AttackProperty":{"DamageType":"Quantum","DamagePercentage":1.0,"StanceValue":15.0,"SPHitRatio":1.0}});
        let map = task.as_object().unwrap();
        let restored = |w: &BattleWorld, c: &ExecutionContext| {
            assert_eq!(w.apc_defer_depth, 2);
            assert_eq!(w.modifier_engine.active_hit_order_cutoff, Some(u64::MAX));
            assert!(w.hit_damage_split_stack.is_empty());
            assert_eq!(c.attack_target_ids, ["parent"]);
            assert_eq!(c.param_entity_id.as_deref(), Some("parent"));
            assert_eq!(c.param_entity_stack, [None]);
            assert_eq!(c.current_damage_defender.as_deref(), Some("parent"));
            assert_eq!(c.damage_tags, ["nested"]);
            assert!(c.damage_data.is_none());
        };
        let mut direct = world.clone();
        assert!(direct
            .run_damage(map, &mut ctx.clone(), false)
            .unwrap()
            .is_none());
        world.pause_crits(true).unwrap();
        let mut unsupported = world.clone();
        assert!(unsupported
            .run_damage(map, &mut ctx, false)
            .unwrap_err()
            .contains("unsupported random continuation"));
        restored(&unsupported, &ctx);
        assert_eq!(unsupported.random_cursor(), 0);
        let frame = world.run_damage(map, &mut ctx, true).unwrap().unwrap();
        let point = world.pending_random().unwrap();
        assert_eq!(point.candidates[0].probability, 0.375);
        let DamageStage::PrimaryCrit(hit) = &frame.stage else { panic!("expected a primary crit") };
        assert_eq!(hit.input.crit_rate, 0.375);
        assert_eq!(world.apc_defer_depth, 3);
        assert_eq!(ctx.current_damage_defender.as_deref(), Some("target"));
        assert!(world.damage_log.is_empty());
        assert_eq!(world.get_entity("target").unwrap().current_toughness, 90.0);
        assert_eq!(world.get_entity("actor").unwrap().energy, 0.0);
        let selected = world.resolve_random(&point.id, None).unwrap();
        world.resume_damage(frame, &mut ctx, selected == 0).map_err(Stop::error).unwrap();
        restored(&world, &ctx);
        assert_eq!(world.random_events(), direct.random_events());
        assert_eq!(
            world.damage_log[0].breakdown,
            direct.damage_log[0].breakdown
        );
        assert_eq!(world.get_entity("target").unwrap().current_toughness, 75.0);
        assert_eq!(world.get_entity("actor").unwrap().energy, 20.0);
        assert_eq!(world.task_count, direct.task_count);
    }

    fn split_world(rate: f64) -> (BattleWorld, ExecutionContext) {
        let mut world = BattleWorld::new();
        world.strict_unknown_tasks = true;
        world.set_free_run_rng_seed(Some(71));
        let mut hero = Entity::new(EntityId(1), "hero", 100., 1_000., false);
        hero.base_atk = 100.;
        hero.base_crit_rate = rate;
        hero.base_crit_dmg = 1.;
        hero.max_energy = 100.;
        world.add_entity(hero);
        world.active_skill_sp_base = Some(20.);
        for (id, name) in [(2, "body"), (3, "a"), (4, "b")] {
            world.add_entity(Entity::new(EntityId(id), name, 100., 5_000., true));
        }
        world.bundle_mut().load_ability_value("cast", &json!({
            "Modifiers":{"share":{"_CallbackList":[{"Event":"OnBeforeBeingHitAll", "CallbackConfig":[{
                "$type":"RPG.GameCore.HitDamageSplit", "SplitTarget":{"Alias":"AllDarkTeam"},
                "SelfSplitRatio":0.5, "TargetSplitRatio":0.25
            }]}]}},
            "OnStart":[{"$type":"RPG.GameCore.DamageByAttackProperty", "TargetType":{"Alias":"AbilityTargetEntity"},
                "AttackProperty":{"DamageType":"Fire", "DamagePercentage":1.0, "SPHitRatio":1.0}},
                {"$type":"RPG.GameCore.ModifyTeamBoostPoint", "AddValue":1}]
        }));
        world.grant_modifier_simple("body", "body", "share").unwrap().unwrap();
        let mut ctx = ExecutionContext::new("hero", "cast");
        ctx.ability_target_ids.push("body".into());
        (world, ctx)
    }

    fn assert_split_finished(world: &BattleWorld, direct: &BattleWorld) {
        assert_eq!(world.random_events(), direct.random_events());
        assert_eq!(world.task_count, direct.task_count);
        assert_eq!(world.sp.current_sp, direct.sp.current_sp);
        assert_eq!(world.damage_log.len(), direct.damage_log.len());
        for (actual, expected) in world.damage_log.iter().zip(direct.damage_log.iter()) {
            assert_eq!(actual.target_id, expected.target_id);
            assert_eq!(actual.breakdown, expected.breakdown);
            assert_eq!(actual.ability_name, expected.ability_name);
        }
        for name in ["hero", "body", "a", "b"] {
            let unit = world.get_entity(name).unwrap();
            let expected = direct.get_entity(name).unwrap();
            assert_eq!(unit.current_hp, expected.current_hp);
            assert_eq!(unit.shield, expected.shield);
            assert_eq!(unit.energy, expected.energy);
        }
        assert_eq!(world.get_entity("hero").unwrap().energy, 20.);
        assert!(world.pending_random().is_none());
        assert!(world.first_task_error().is_none());
        assert!(world.pending_after_attack.is_none());
        assert!(world.pending_dying_entities.is_empty());
        assert!(world.hit_damage_split_stack.is_empty());
        assert!(world.active_listener_events.is_empty());
        assert!(world.modifier_engine.active_hit_order_cutoff.is_none());
        assert!(world.task_path.is_empty());
        assert_eq!((world.task_depth, world.attack_scope_depth, world.apc_defer_depth), (0, 0, 0));
    }

    #[test]
    fn split_crits_resume_the_exact_target_without_replaying_the_hit_or_energy() {
        use crate::vm::random::{RandomKind, RandomSource};
        let (mut world, ctx) = split_world(0.25);
        world.get_entity_mut("a").unwrap().shield = 3.;
        world.get_entity_mut("a").unwrap().current_hp = 10.;
        let mut direct = world.clone();
        direct.execute_ability("cast", ctx.clone(), "OnStart").unwrap();
        world.pause_crits(true).unwrap();
        world.audit_deterministic_crits().unwrap();
        let mut paused = world.execute_resumable_ability("cast", ctx, "OnStart").unwrap();
        let initial_sp = world.sp.current_sp;
        for (cursor, name) in ["body", "a", "b"].into_iter().enumerate() {
            let point = world.pending_random().unwrap();
            assert_eq!(point.id.kind, RandomKind::Crit);
            assert_eq!(point.id.target.as_deref(), Some(name));
            assert_eq!(point.id.ability, "cast");
            assert_eq!(point.candidates[0].probability, 0.25);
            assert_eq!(point.cursor, cursor as u64);
            assert_eq!(world.random_cursor(), point.cursor);
            assert_eq!(world.damage_log.len(), cursor);
            assert_eq!(world.sp.current_sp, initial_sp);
            assert_eq!(world.get_entity("hero").unwrap().energy, 0.);
            if name == "a" {
                let mut wrong = point.id.clone();
                wrong.target = Some("b".into());
                let count = world.task_count;
                assert!(world.resume_ability(&mut paused, &wrong, None).is_err());
                assert!(world.resume_ability(&mut paused, &point.id, Some("2")).is_err());
                assert_eq!(world.pending_random(), Some(point.clone()));
                assert_eq!(world.task_count, count);
                assert_eq!(world.random_cursor(), 1);
                for (choice, crit) in [("true", true), ("false", false)] {
                    let mut branch = world.clone();
                    let mut fork = paused.clone();
                    branch.resume_ability(&mut fork, &point.id, Some(choice)).unwrap();
                    let next = branch.pending_random().unwrap();
                    assert_eq!(next.id.target.as_deref(), Some("b"));
                    assert_eq!(branch.damage_log.len(), 2);
                    assert_eq!(branch.damage_log[1].breakdown.is_crit, crit);
                    assert_eq!(branch.random_events()[1].source, RandomSource::Forced);
                    assert_eq!(branch.get_entity("a").unwrap().shield, 0.);
                    assert_eq!(branch.pending_dying_entities.len(), usize::from(crit));
                    assert!(branch.first_zero_crit().is_none());
                    branch.resume_ability(&mut fork, &next.id, Some("true")).unwrap();
                    assert!(fork.is_none());
                    assert_eq!(branch.get_entity("hero").unwrap().energy, 20.);
                    assert_eq!(branch.sp.current_sp, initial_sp + 1);
                    assert!(branch.pending_dying_entities.is_empty());
                    assert!(branch.damage_log[2].breakdown.is_crit);
                }
                assert_eq!(world.get_entity("a").unwrap().shield, 3.);
                assert_eq!(world.get_entity("a").unwrap().current_hp, 10.);
                assert!(world.pending_dying_entities.is_empty());
            }
            world.resume_ability(&mut paused, &point.id, None).unwrap();
        }
        assert!(paused.is_none());
        assert_split_finished(&world, &direct);
    }

    #[test]
    fn split_critical_modes_preserve_zero_certain_mean_and_lethal_branch() {
        for rate in [0., 1., 0.25] {
            let (mut world, ctx) = split_world(rate);
            if rate == 0.25 {
                world.expect_ordinary_crits().unwrap();
            } else {
                world.audit_deterministic_crits().unwrap();
            }
            world.pause_crits(true).unwrap();
            let paused = world.execute_resumable_ability("cast", ctx, "OnStart").unwrap();
            assert!(paused.is_none());
            assert_eq!(world.random_cursor(), 0);
            assert_eq!(world.damage_log.len(), 3);
            assert_eq!(world.first_zero_crit().is_some(), rate == 0.);
            for hit in world.damage_log.iter() {
                assert_eq!(hit.breakdown.is_crit, rate == 1.);
                assert_eq!(hit.breakdown.expected_crit_rate, (rate == 0.25).then_some(rate));
            }
        }
        let (mut world, ctx) = split_world(0.25);
        world.get_entity_mut("a").unwrap().current_hp = 12.;
        world.expect_ordinary_crits().unwrap();
        world.pause_crits(true).unwrap();
        let mut paused = world.execute_resumable_ability("cast", ctx, "OnStart").unwrap();
        let point = world.pending_random().unwrap();
        assert_eq!(point.id.target.as_deref(), Some("a"));
        assert_eq!(point.cursor, 0);
        world.resume_ability(&mut paused, &point.id, Some("true")).unwrap();
        assert!(paused.is_none());
        assert_eq!(world.random_cursor(), 1);
        assert_eq!(world.damage_log[0].breakdown.expected_crit_rate, Some(0.25));
        assert_eq!(world.damage_log[1].breakdown.expected_crit_rate, None);
        assert!(world.damage_log[1].breakdown.is_crit);
        assert_eq!(world.damage_log[2].breakdown.expected_crit_rate, Some(0.25));
        assert_eq!(world.get_entity("a").unwrap().current_hp, 0.);
    }

    fn split_coin() -> Value {
        json!({"$type":"RPG.GameCore.RandomConfig", "OddsList":[1,1], "TaskList":[[],[]]})
    }

    #[test]
    fn split_listeners_resume_in_their_own_context_before_attack_settlement() {
        use crate::vm::random::RandomKind::{Crit, RandomConfig};
        let (mut world, ctx) = split_world(0.25);
        world.bundle_mut().load_global_modifier_value("watch", &json!({"_CallbackList":[
            {"Event":"OnAttackerPrepareAttackData", "CallbackConfig":[split_coin()]},
            {"Event":"OnBeforeAttack", "CallbackConfig":[split_coin()]},
            {"Event":"OnListenBeforeAttack", "CallbackConfig":[split_coin()]},
            {"Event":"OnAttackerPrepareDamageData", "CallbackConfig":[split_coin()]},
            {"Event":"OnBeforeHit", "CallbackConfig":[split_coin()]},
            {"Event":"OnAfterHit", "CallbackConfig":[split_coin()]},
            {"Event":"OnSPChange", "CallbackConfig":[split_coin()]},
            {"Event":"OnListenAfterHitAll", "CallbackConfig":[split_coin()]},
            {"Event":"OnAfterAttack", "CallbackConfig":[split_coin()]}
        ]}));
        world.grant_modifier_simple("hero", "hero", "watch").unwrap().unwrap();
        world.bundle_mut().load_global_modifier_value("secondary", &json!({"_CallbackList":[
            {"Event":"OnBeforeBeingHitAll", "CallbackConfig":[
                {"$type":"RPG.GameCore.ModifyDamageData", "Attacker_BaseDamageMultiRatio":2.0},
                split_coin(),
                {"$type":"RPG.GameCore.ModifyDamageData", "Attacker_CriticalDamage":1.0}
            ]}
        ]}));
        world.grant_modifier_simple("a", "a", "secondary").unwrap().unwrap();
        let mut direct = world.clone();
        direct.execute_ability("cast", ctx.clone(), "OnStart").unwrap();
        world.pause_crits(true).unwrap();
        world.pause_random_configs(true).unwrap();
        let mut paused = world.execute_resumable_ability("cast", ctx, "OnStart").unwrap();
        for (cursor, expected) in [RandomConfig, RandomConfig, RandomConfig, RandomConfig,
            RandomConfig, Crit, RandomConfig, RandomConfig, Crit, Crit,
            RandomConfig, RandomConfig, RandomConfig, RandomConfig].into_iter().enumerate() {
            let point = world.pending_random().unwrap();
            assert_eq!((point.cursor, point.id.kind), (cursor as u64, expected));
            if cursor == 8 {
                let mut fork = world.clone();
                let mut saved = paused.clone();
                fork.resume_ability(&mut saved, &point.id, Some("true")).unwrap();
                assert_eq!(fork.damage_log[1].breakdown.base_dmg, 50.);
                assert_eq!(fork.damage_log[1].breakdown.crit_mult, 3.);
            }
            world.resume_ability(&mut paused, &point.id, None).unwrap();
        }
        assert!(paused.is_none());
        assert_split_finished(&world, &direct);
    }

    #[test]
    fn split_listener_error_leaves_no_tail_or_open_scope() {
        for target in ["body", "a"] {
            let (mut world, ctx) = split_world(1.);
            let mut draw = split_coin();
            draw["TaskList"][0] = json!({"$type":"RPG.GameCore.MissingSplitTask"});
            world.bundle_mut().load_global_modifier_value("bad", &json!({"_CallbackList":[
                {"Event":"OnBeforeBeingHitAll", "CallbackConfig":[draw]}
            ]}));
            world.grant_modifier_simple(target, target, "bad").unwrap().unwrap();
            world.pause_random_configs(true).unwrap();
            let mut paused = world.execute_resumable_ability("cast", ctx, "OnStart").unwrap();
            let point = world.pending_random().unwrap();
            let error = world.resume_ability(&mut paused, &point.id, Some("0")).unwrap_err();
            assert!(error.contains("MissingSplitTask"), "{error}");
            assert!(paused.is_none());
            assert!(world.pending_random().is_none());
            assert_eq!(world.random_cursor(), 1);
            assert_eq!(world.damage_log.len(), usize::from(target == "a"));
            assert_eq!(world.get_entity("hero").unwrap().energy, 0.);
            assert!(world.hit_damage_split_stack.is_empty());
            assert!(world.active_listener_events.is_empty());
            assert!(world.modifier_engine.active_hit_order_cutoff.is_none());
            assert!(world.task_path.is_empty());
            assert_eq!((world.task_depth, world.attack_scope_depth, world.apc_defer_depth), (0, 0, 0));
        }
    }

    #[test]
    fn split_nested_damage_and_multiple_groups_finish_the_original_callback_once() {
        let (mut world, mut ctx) = split_world(0.25);
        ctx.ability_target_ids.push("b".into());
        world.grant_modifier_simple("b", "b", "share").unwrap().unwrap();
        world.bundle_mut().load_global_modifier_value("nested", &json!({"_CallbackList":[{
            "Event":"OnBeforeBeingHitAll", "CallbackConfig":[
                {"$type":"RPG.GameCore.DamageByAttackProperty", "TargetType":{"Alias":"Caster"},
                 "AttackProperty":{"AttackType":"Pursued", "DamagePercentage":0.125}},
                split_coin(),
                {"$type":"RPG.GameCore.ModifyDamageData", "Attacker_BaseDamageMultiRatio":2.0}
            ]
        }]}));
        world.grant_modifier_simple("a", "hero", "nested").unwrap().unwrap();
        let mut direct = world.clone();
        direct.execute_ability("cast", ctx.clone(), "OnStart").unwrap();
        world.pause_crits(true).unwrap();
        world.pause_random_configs(true).unwrap();
        let mut paused = world.execute_resumable_ability("cast", ctx, "OnStart").unwrap();
        for (cursor, expected) in direct.random_events().into_iter().enumerate() {
            let point = world.pending_random().unwrap();
            assert_eq!(point.id, expected.id);
            assert_eq!(point.cursor, cursor as u64);
            assert_eq!(point.candidates, expected.candidates);
            world.resume_ability(&mut paused, &point.id, None).unwrap();
        }
        assert!(paused.is_none());
        assert_eq!(world.random_cursor(), 10);
        assert_eq!(world.damage_log.iter().map(|h| h.target_id.as_str()).collect::<Vec<_>>(),
            ["body", "b", "hero", "a", "b", "body", "hero", "a"]);
        assert_eq!(world.damage_log[3].breakdown.base_dmg, 50.);
        assert_eq!(world.damage_log[7].breakdown.base_dmg, 50.);
        assert_split_finished(&world, &direct);
    }

    #[test]
    fn split_shield_mortal_hp_and_shared_listeners_resume_after_each_mutation() {
        for shared in [false, true] {
            let (mut world, ctx) = split_world(1.0);
            let target = if shared { "body" } else { "a" };
            if shared {
                world.hp_shared_groups.insert("a".into(), "body".into());
                world.get_entity_mut("body").unwrap().locked_hp_thresholds.insert("lock".into(), 4950.);
            } else {
                world.get_entity_mut("a").unwrap().current_hp = 10.;
            }
            world.bundle_mut().load_global_modifier_value("shield", &json!({}));
            let shield = world.grant_modifier_simple("a", "a", "shield").unwrap().unwrap();
            world.modifier_engine.get_modifier_mut(shield).unwrap().shield_value = 3.;
            world.sync_entity_shield("a");
            world.bundle_mut().load_global_modifier_value("watch", &json!({"_CallbackList":[
                {"Event":"OnBeforeMortallyWonded", "CallbackConfig":[split_coin()]},
                {"Event":"OnLockHPThresholdReached", "CallbackConfig":[split_coin()]},
                {"Event":"OnListenShieldChange", "CallbackConfig":[split_coin()]},
                {"Event":"OnHPChange", "CallbackConfig":[split_coin()]},
                {"Event":"OnListenHPChange", "CallbackConfig":[split_coin()]}
            ]}));
            world.grant_modifier_simple(target, target, "watch").unwrap().unwrap();
            let mut direct = world.clone();
            direct.execute_ability("cast", ctx.clone(), "OnStart").unwrap();
            world.pause_random_configs(true).unwrap();
            let mut paused = world.execute_resumable_ability("cast", ctx, "OnStart").unwrap();
            let mut saw_shield = false;
            for event in direct.random_events() {
                let point = world.pending_random().unwrap();
                assert_eq!(point.id, event.id);
                assert_eq!(point.cursor, event.cursor);
                if world.get_entity("a").unwrap().shield == 0. && world.modifier_engine.get_modifier(shield).is_some() {
                    assert!(!saw_shield);
                    saw_shield = true;
                    assert_eq!(world.damage_log.len(), 1);
                    assert_eq!(world.get_entity("hero").unwrap().energy, 0.);
                }
                world.resume_ability(&mut paused, &point.id, None).unwrap();
            }
            assert!(saw_shield);
            assert!(paused.is_none());
            assert_eq!(world.random_cursor(), if shared { 8 } else { 6 });
            assert!(!world.modifier_engine.has_modifier("a", "shield", None));
            assert_eq!(world.get_entity(target).unwrap().current_hp, if shared { 4950. } else { 0. });
            assert_split_finished(&world, &direct);
        }
    }

    #[test]
    fn split_block_change_listeners_keep_the_unpaid_suffix() {
        let (mut world, ctx) = split_world(1.);
        world.bundle_mut().load_global_modifier_value("single", &json!({
            "BehaviorFlagList":["SingleBlock"], "_CallbackList":[
                {"Event":"OnSingleBlockChange", "CallbackConfig":[split_coin()]}
            ]
        }));
        let single = world.grant_modifier_simple("body", "body", "single").unwrap().unwrap();
        world.modifier_engine.get_modifier_mut(single).unwrap().single_block_cur = 3.;
        for (i, owner) in ["body", "a"].into_iter().enumerate() {
            let name = format!("team{i}");
            world.bundle_mut().load_global_modifier_value(&name, &json!({
                "BehaviorFlagList":["TeamBlock"], "_CallbackList":[
                    {"Event":"OnModifierTeamBlockChange", "CallbackConfig":[split_coin()]}
                ]
            }));
            let uid = world.grant_modifier_simple(owner, owner, &name).unwrap().unwrap();
            let block = world.modifier_engine.get_modifier_mut(uid).unwrap();
            block.team_block_cur = 500.;
            block.team_block_rate = 0.25;
        }
        let mut direct = world.clone();
        direct.execute_ability("cast", ctx.clone(), "OnStart").unwrap();
        world.pause_random_configs(true).unwrap();
        let mut paused = world.execute_resumable_ability("cast", ctx, "OnStart").unwrap();
        for (cursor, logged) in [0, 1, 1, 2, 2].into_iter().enumerate() {
            let point = world.pending_random().unwrap();
            assert_eq!(point.cursor, cursor as u64);
            assert_eq!(world.damage_log.len(), logged);
            world.resume_ability(&mut paused, &point.id, None).unwrap();
        }
        assert!(paused.is_none());
        for uid in &world.modifier_engine.team_block_uids {
            let value = world.modifier_engine.get_modifier(*uid).unwrap().team_block_cur;
            assert_eq!(value, direct.modifier_engine.get_modifier(*uid).unwrap().team_block_cur);
        }
        assert_split_finished(&world, &direct);
    }

    #[test]
    fn trigger_stance_countdown_propagates_hp_share_and_kills_hidden_controller() {
        let mut world = BattleWorld::new();
        world.add_entity(Entity::new(EntityId(1), "hero", 100.0, 1000.0, false));
        let mut ctrl = Entity::new(EntityId(2), "controller", 100.0, 1000.0, true);
        ctrl.is_unselectable = true;
        ctrl.not_in_formation = true;
        world.add_entity(ctrl);
        for (id, name) in [(3, "p1"), (4, "p2"), (5, "p3")] {
            let mut p = Entity::new(EntityId(id), name, 100.0, 1000.0, true);
            p.level = 80;
            p.max_toughness = 120.0;
            p.current_toughness = 120.0;
            world.add_entity(p);
            world
                .hp_shared_groups
                .insert(name.into(), "controller".into());
        }
        world.bundle_mut().load_global_modifier_value(
            "watch_die",
            &json!({
                "_CallbackList": [{
                    "Event": "OnListenCharacterDie",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                        "TargetType": { "Alias": "ModifierOwnerEntity" },
                        "DynamicKey": { "Value": "DieCount" },
                        "AddValue": 1
                    }]
                }]
            }),
        );
        world
            .grant_modifier_simple("hero", "hero", "watch_die")
            .unwrap();

        // Non-lethal TriggerStanceCountDown on p1 reduces controller & syncs all 3 puppets.
        world.get_entity_mut("controller").unwrap().base_max_hp = 50_000.0;
        world.get_entity_mut("controller").unwrap().current_hp = 50_000.0;
        for name in ["p1", "p2", "p3"] {
            let e = world.get_entity_mut(name).unwrap();
            e.base_max_hp = 50_000.0;
            e.current_hp = 50_000.0;
        }
        let mut ctx = ExecutionContext::new("p1", "");
        ctx.param_entity_id = Some("hero".into());
        let single_cd = json!({
            "$type": "RPG.GameCore.TriggerStanceCountDown",
            "TargetType": { "Alias": "Caster" }
        });
        world.execute_task(&single_cd, &mut ctx).unwrap();
        let ctrl_hp = world.get_entity("controller").unwrap().current_hp;
        assert!(ctrl_hp < 50_000.0 && ctrl_hp > 0.0);
        for name in ["p1", "p2", "p3"] {
            assert!((world.get_entity(name).unwrap().current_hp - ctrl_hp).abs() < 1e-6);
        }

        // Lethal TriggerStanceCountDown on AllDarkTeam kills controller AND all 3 puppets together.
        world.get_entity_mut("controller").unwrap().current_hp = 200.0;
        for name in ["p1", "p2", "p3"] {
            world.get_entity_mut(name).unwrap().current_hp = 200.0;
        }
        let all_cd = json!({
            "$type": "RPG.GameCore.TriggerStanceCountDown",
            "TargetType": { "Alias": "AllDarkTeam" }
        });
        world.execute_task(&all_cd, &mut ctx).unwrap();
        for name in ["controller", "p1", "p2", "p3"] {
            let e = world.get_entity(name).unwrap();
            assert_eq!(e.current_hp, 0.0, "{name} should be at 0 HP");
            assert!(
                e.listen_die_dispatched,
                "{name} must dispatch OnListenCharacterDie"
            );
        }
        assert!(world.pending_dying_entities.is_empty());
        assert_eq!(
            world
                .entity_dynamics
                .get_str("hero", dotnet_hash("DieCount")),
            Some(4.0)
        );
    }

    #[test]
    fn trigger_stance_countdown_respects_locked_hp_and_multi_phase_limbo() {
        let mut world = BattleWorld::new();
        world.add_entity(Entity::new(EntityId(1), "hero", 100.0, 1000.0, false));
        let mut locked = Entity::new(EntityId(2), "locked_boss", 100.0, 1000.0, true);
        locked.level = 80;
        locked.max_toughness = 120.0;
        locked.current_toughness = 120.0;
        locked.locked_hp_thresholds.insert("lock".into(), 50.0);
        world.add_entity(locked);

        world.bundle_mut().load_global_modifier_value(
            "watch_lock",
            &json!({
                "_CallbackList": [{
                    "Event": "OnLockHPThresholdReached",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.SetDynamicValue",
                        "TargetType": { "Alias": "ModifierOwnerEntity" },
                        "DynamicKey": { "Value": "LockHit" },
                        "Value": 1
                    }]
                }]
            }),
        );
        world
            .grant_modifier_simple("locked_boss", "locked_boss", "watch_lock")
            .unwrap();

        let cd = json!({
            "$type": "RPG.GameCore.TriggerStanceCountDown",
            "TargetType": { "Alias": "Caster" }
        });
        let mut ctx = ExecutionContext::new("locked_boss", "");
        ctx.param_entity_id = Some("hero".into());
        world.execute_task(&cd, &mut ctx).unwrap();
        assert_eq!(world.get_entity("locked_boss").unwrap().current_hp, 50.0);
        assert!(
            !world
                .get_entity("locked_boss")
                .unwrap()
                .listen_die_dispatched
        );
        assert_eq!(
            world
                .entity_dynamics
                .get_str("locked_boss", dotnet_hash("LockHit")),
            Some(1.0)
        );

        // Multi-phase enemy enters PhaseLimbo (OnLimboWaitHeal) instead of dying on Phase 1.
        let mut phased = Entity::new(EntityId(3), "phased_boss", 100.0, 500.0, true);
        phased.level = 80;
        phased.max_toughness = 120.0;
        phased.current_toughness = 120.0;
        phased.monster_phase = 1;
        phased.max_phase = 2;
        world.add_entity(phased);
        world.bundle_mut().load_global_modifier_value(
            "watch_limbo",
            &json!({
                "_CallbackList": [{
                    "Event": "OnLimboWaitHeal",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.SetDynamicValue",
                        "TargetType": { "Alias": "ModifierOwnerEntity" },
                        "DynamicKey": { "Value": "LimboHit" },
                        "Value": 1
                    }]
                }]
            }),
        );
        world
            .grant_modifier_simple("phased_boss", "phased_boss", "watch_limbo")
            .unwrap();
        let mut pctx = ExecutionContext::new("phased_boss", "");
        pctx.param_entity_id = Some("hero".into());
        world.execute_task(&cd, &mut pctx).unwrap();
        let pb = world.get_entity("phased_boss").unwrap();
        assert_eq!(pb.current_hp, 0.0);
        assert!(pb.vm_limbo_pending);
        assert!(!pb.listen_die_dispatched);
        assert_eq!(
            world
                .entity_dynamics
                .get_str("phased_boss", dotnet_hash("LimboHit")),
            Some(1.0)
        );
    }

    #[test]
    fn trigger_stance_countdown_out_of_attack_settles_sam_turn_end_death() {
        // Out of attack scope (OnListenTurnEnd): settles immediately.
        let mut world = BattleWorld::new();
        world.add_entity(Entity::new(EntityId(1), "hero", 100.0, 1000.0, false));
        let mut sam = Entity::new(EntityId(2), "sam", 100.0, 1000.0, true);
        sam.level = 80;
        sam.max_toughness = 120.0;
        sam.current_toughness = 120.0;
        sam.current_hp = 1.0;
        world.add_entity(sam);
        world
            .bundle_mut()
            .load_ability_json(
                "SamStateAb",
                &json!({
                    "Name": "SamStateAb",
                    "Modifiers": {
                        "MSamCombustion": {
                            "BehaviorFlagList": []
                        }
                    }
                })
                .to_string(),
            )
            .unwrap();
        world
            .grant_modifier_simple("sam", "sam", "MSamCombustion")
            .unwrap();

        let cd = json!({
            "$type": "RPG.GameCore.TriggerStanceCountDown",
            "TargetType": { "Alias": "ModifierOwnerEntity" }
        });
        let mut ctx = ExecutionContext::new("sam", "");
        ctx.modifier_owner_id = Some("sam".into());
        ctx.param_entity_id = Some("hero".into());

        // Inside an attack scope: queues death until settle_attack_boundary().
        let mut in_atk = world.clone();
        in_atk.attack_scope_depth = 1;
        in_atk.execute_task(&cd, &mut ctx.clone()).unwrap();
        assert_eq!(in_atk.pending_dying_entities.len(), 1);
        assert!(!in_atk.get_entity("sam").unwrap().listen_die_dispatched);
        assert!(!in_atk
            .modifier_engine
            .get_owner_modifier_uids("sam", None)
            .is_empty());
        in_atk.attack_scope_depth = 0;
        in_atk.settle_attack_boundary().unwrap();
        assert!(in_atk.pending_dying_entities.is_empty());
        assert!(in_atk.get_entity("sam").unwrap().listen_die_dispatched);
        assert!(in_atk
            .modifier_engine
            .get_owner_modifier_uids("sam", None)
            .is_empty());

        // Outside an attack scope (attack_scope_depth == 0): settles immediately
        // including modifier lifecycle cleanup.
        world.execute_task(&cd, &mut ctx).unwrap();
        let sam_after = world.get_entity("sam").unwrap();
        assert_eq!(sam_after.current_hp, 0.0);
        assert!(sam_after.listen_die_dispatched);
        assert!(world.pending_dying_entities.is_empty());
        assert!(world
            .modifier_engine
            .get_owner_modifier_uids("sam", None)
            .is_empty());
    }

    #[test]
    fn hp_shared_active_main_in_phase_limbo_blocks_sub_part_bypass_across_aoe() {
        let mut world = BattleWorld::new();
        world.crit_mode = CritMode::Never;
        let mut hero = Entity::new(EntityId(1), "hero", 100.0, 1000.0, false);
        hero.base_atk = 5000.0;
        world.add_entity(hero);

        let mut ctrl = Entity::new(EntityId(2), "ctrl", 100.0, 1000.0, true);
        ctrl.monster_phase = 1;
        ctrl.max_phase = 2;
        ctrl.current_hp = 100.0;
        ctrl.is_unselectable = true;
        ctrl.not_in_formation = true;
        world.add_entity(ctrl);

        for (id, name) in [(3, "p1"), (4, "p2")] {
            let mut p = Entity::new(EntityId(id), name, 100.0, 1000.0, true);
            p.current_hp = 100.0;
            p.level = 80;
            p.max_toughness = 120.0;
            p.current_toughness = 120.0;
            world.add_entity(p);
            world.hp_shared_groups.insert(name.into(), "ctrl".into());
        }

        // AoE DamageByAttackProperty hits p1 then p2 in one attack:
        // p1 brings ctrl to 0.0 (vm_limbo_pending = true, clamping p1 & p2 to 1.0);
        // p2 must NOT bypass hp_shared_groups and die!
        let mut atk_world = world.clone();
        atk_world.attack_scope_depth = 1;
        let mut ctx = ExecutionContext::new("hero", "aoe");
        let aoe = json!({
            "$type": "RPG.GameCore.DamageByAttackProperty",
            "TargetType": { "Alias": "AllEnemy" },
            "AttackProperty": { "DamagePercentage": 1.0, "DamageType": "Fire" }
        });
        atk_world.execute_task(&aoe, &mut ctx).unwrap();
        assert!(atk_world.get_entity("ctrl").unwrap().vm_limbo_pending);
        assert_eq!(atk_world.get_entity("ctrl").unwrap().current_hp, 0.0);
        assert_eq!(atk_world.get_entity("p1").unwrap().current_hp, 1.0);
        assert_eq!(atk_world.get_entity("p2").unwrap().current_hp, 1.0);
        assert!(atk_world.pending_dying_entities.is_empty());

        // Same check for ByBaseDamage fastpath (`combat.rs` by_base_fastpath) when ctrl is
        // already in vm_limbo_pending at 0.0 HP: sub-parts must still route through ctrl.
        let by_base = json!({
            "$type": "RPG.GameCore.DamageByAttackProperty",
            "TargetType": { "Alias": "AllEnemy" },
            "OverrideAttacker": { "Alias": "LevelEntity" },
            "AttackProperty": {
                "FinalFormulaType": "ByBaseDamage",
                "IsTrueDamage": true,
                "DamageValue": { "FixedValue": { "Value": 5000.0 } }
            }
        });
        atk_world.execute_task(&by_base, &mut ctx).unwrap();
        assert_eq!(atk_world.get_entity("p1").unwrap().current_hp, 1.0);
        assert_eq!(atk_world.get_entity("p2").unwrap().current_hp, 1.0);
        assert!(atk_world.pending_dying_entities.is_empty());
    }

    #[test]
    fn lose_hp_propagates_sub_to_main_and_settles_out_of_attack_death() {
        let mut world = BattleWorld::new();
        world.add_entity(Entity::new(EntityId(1), "hero", 100.0, 1000.0, false));
        let mut ctrl = Entity::new(EntityId(2), "ctrl", 100.0, 1000.0, true);
        ctrl.is_unselectable = true;
        ctrl.not_in_formation = true;
        ctrl.locked_hp_thresholds.insert("lock".into(), 200.0);
        world.add_entity(ctrl);
        for (id, name) in [(3, "p1"), (4, "p2")] {
            world.add_entity(Entity::new(EntityId(id), name, 100.0, 1000.0, true));
            world.hp_shared_groups.insert(name.into(), "ctrl".into());
        }

        let lose = json!({
            "$type": "RPG.GameCore.LoseHP",
            "TargetType": { "Alias": "ParamEntity" },
            "DamageValue": { "FixedValue": { "Value": 5000.0 } }
        });
        let mut ctx = ExecutionContext::new("hero", "test_lose");
        ctx.param_entity_id = Some("p1".into());

        // Locked main keeps both controller and all sub-parts synced at 200.0.
        world.execute_task(&lose, &mut ctx).unwrap();
        assert_eq!(world.get_entity("ctrl").unwrap().current_hp, 200.0);
        assert_eq!(world.get_entity("p1").unwrap().current_hp, 200.0);
        assert_eq!(world.get_entity("p2").unwrap().current_hp, 200.0);

        // Removing lock -> lethal LoseHP on p1 kills ctrl + p1 + p2 and settles OnListenCharacterDie.
        world
            .get_entity_mut("ctrl")
            .unwrap()
            .locked_hp_thresholds
            .clear();
        world.execute_task(&lose, &mut ctx).unwrap();
        for name in ["ctrl", "p1", "p2"] {
            let e = world.get_entity(name).unwrap();
            assert_eq!(e.current_hp, 0.0, "{name} should be at 0 HP");
            assert!(
                e.listen_die_dispatched,
                "{name} must dispatch OnListenCharacterDie"
            );
        }
        assert!(world.pending_dying_entities.is_empty());
    }

    #[test]
    fn force_kill_clears_limbo_and_dispatches_listen_die_for_deferred_insert_killer() {
        let mut world = BattleWorld::new();
        world.add_entity(Entity::new(EntityId(1), "hero", 100.0, 1000.0, false));
        let mut foe = Entity::new(EntityId(2), "foe", 100.0, 1000.0, true);
        foe.current_hp = 0.0;
        foe.vm_limbo_pending = true;
        foe.vm_phase_change_pending = true;
        foe.in_attack_limbo = true;
        foe.deferred_insert_death_killer = "hero".into();
        world.add_entity(foe);
        world
            .pending_dying_entities
            .push(("foe".into(), "hero".into()));
        world
            .pending_limbo_after_dying
            .push(("foe".into(), "hero".into()));

        let fk = json!({
            "$type": "RPG.GameCore.ForceKill",
            "TargetType": { "Alias": "ParamEntity" }
        });
        let mut ctx = ExecutionContext::new("hero", "");
        ctx.param_entity_id = Some("foe".into());
        world.execute_task(&fk, &mut ctx).unwrap();

        let after = world.get_entity("foe").unwrap();
        assert_eq!(after.current_hp, 0.0);
        assert!(!after.vm_limbo_pending);
        assert!(!after.vm_phase_change_pending);
        assert!(!after.in_attack_limbo);
        assert!(after.deferred_insert_death_killer.is_empty());
        assert!(after.listen_die_dispatched);
        assert!(world.pending_dying_entities.is_empty());
        assert!(world.pending_limbo_after_dying.is_empty());
    }

    #[test]
    fn lose_hp_shared_loss_omits_by_damage_flag_and_preserves_source_modifier_uid() {
        let mut world = BattleWorld::new();
        world.add_entity(Entity::new(EntityId(1), "hero", 100.0, 1000.0, false));
        let mut ctrl = Entity::new(EntityId(2), "ctrl", 100.0, 5000.0, true);
        ctrl.is_unselectable = true;
        ctrl.not_in_formation = true;
        world.add_entity(ctrl);
        let mut p1 = Entity::new(EntityId(3), "p1", 100.0, 5000.0, true);
        p1.level = 80;
        p1.max_toughness = 120.0;
        p1.current_toughness = 120.0;
        world.add_entity(p1);
        world.hp_shared_groups.insert("p1".into(), "ctrl".into());

        world.bundle_mut().load_global_modifier_value(
            "src_lose_mod",
            &json!({
                "DynamicValues": {
                    "SrcTag": { "FixedValue": { "Value": 42.0 } }
                }
            }),
        );
        world.bundle_mut().load_global_modifier_value(
            "watch_main_hp",
            &json!({
                "_CallbackList": [
                    {
                        "Event": "OnHPChange",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                                "TargetType": { "Alias": "ModifierOwnerEntity" },
                                "DynamicKey": { "Value": "MainHpTotal" },
                                "AddValue": 1
                            },
                            {
                                "$type": "RPG.GameCore.SetDynamicValueByCopying",
                                "FromModifierName": "ParamModifier",
                                "FromDynamicKey": { "Value": "SrcTag" },
                                "ToTargetType": { "Alias": "ModifierOwnerEntity" },
                                "ToDynamicKey": { "Value": "SeenSrcTag" }
                            },
                            {
                                "$type": "RPG.GameCore.PredicateTaskList",
                                "Predicate": {
                                    "$type": "RPG.GameCore.ByContainsParamFlag",
                                    "Flag": "IsHPChangeByDamage"
                                },
                                "SuccessTaskList": [{
                                    "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                                    "TargetType": { "Alias": "ModifierOwnerEntity" },
                                    "DynamicKey": { "Value": "MainHpByDmg" },
                                    "AddValue": 1
                                }]
                            },
                            {
                                "$type": "RPG.GameCore.PredicateTaskList",
                                "Predicate": {
                                    "$type": "RPG.GameCore.ByTargetTeam",
                                    "TargetType": { "Alias": "CurrentDamageAttackerEntity" },
                                    "Team": "TeamLight"
                                },
                                "SuccessTaskList": [{
                                    "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                                    "TargetType": { "Alias": "ModifierOwnerEntity" },
                                    "DynamicKey": { "Value": "MainHpHasAttacker" },
                                    "AddValue": 1
                                }]
                            }
                        ]
                    },
                    {
                        "Event": "OnBeforeMortallyWonded",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                                "TargetType": { "Alias": "ModifierOwnerEntity" },
                                "DynamicKey": { "Value": "MortalTotal" },
                                "AddValue": 1
                            },
                            {
                                "$type": "RPG.GameCore.PredicateTaskList",
                                "Predicate": {
                                    "$type": "RPG.GameCore.ByContainsParamFlag",
                                    "Flag": "IsHPChangeByDamage"
                                },
                                "SuccessTaskList": [{
                                    "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                                    "TargetType": { "Alias": "ModifierOwnerEntity" },
                                    "DynamicKey": { "Value": "MortalByDmg" },
                                    "AddValue": 1
                                }]
                            }
                        ]
                    }
                ]
            }),
        );
        world.bundle_mut().load_global_modifier_value(
            "watch_listen_hp",
            &json!({
                "_CallbackList": [
                    {
                        "Event": "OnListenHPChange",
                        "CallbackConfig": [
                            {
                                "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                                "TargetType": { "Alias": "ModifierOwnerEntity" },
                                "DynamicKey": { "Value": "ListenHpTotal" },
                                "AddValue": 1
                            },
                            {
                                "$type": "RPG.GameCore.PredicateTaskList",
                                "Predicate": {
                                    "$type": "RPG.GameCore.ByContainsParamFlag",
                                    "Flag": "IsHPChangeByDamage"
                                },
                                "SuccessTaskList": [{
                                    "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                                    "TargetType": { "Alias": "ModifierOwnerEntity" },
                                    "DynamicKey": { "Value": "ListenHpByDmg" },
                                    "AddValue": 1
                                }]
                            }
                        ]
                    },
                    {
                        "Event": "OnTriggerDeath",
                        "CallbackConfig": [{
                            "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                            "TargetType": { "Alias": "ModifierOwnerEntity" },
                            "DynamicKey": { "Value": "HeroKillCredit" },
                            "AddValue": 1
                        }]
                    }
                ]
            }),
        );
        let src_uid = world
            .grant_modifier_simple("hero", "hero", "src_lose_mod")
            .unwrap()
            .unwrap();
        world
            .modifier_engine
            .update_dynamic_value(src_uid, dotnet_hash("SrcTag"), |_| 42.0);
        world
            .grant_modifier_simple("ctrl", "ctrl", "watch_main_hp")
            .unwrap();
        world
            .grant_modifier_simple("hero", "hero", "watch_listen_hp")
            .unwrap();

        // 1) Non-lethal LoseHP on sub-part p1 propagates to ctrl with by_damage=false,
        //    no AttackerID, and preserves ctx.modifier_uid as callback_modifier_uid.
        let lose = json!({
            "$type": "RPG.GameCore.LoseHP",
            "TargetType": { "Alias": "ParamEntity" },
            "DamageValue": { "FixedValue": { "Value": 200.0 } }
        });
        let mut ctx = ExecutionContext::new("hero", "test_lose");
        ctx.param_entity_id = Some("p1".into());
        ctx.modifier_uid = Some(src_uid);
        world.execute_task(&lose, &mut ctx).unwrap();
        assert_eq!(
            world
                .entity_dynamics
                .get_str("ctrl", dotnet_hash("MainHpTotal")),
            Some(1.0)
        );
        assert_eq!(
            world
                .entity_dynamics
                .get_str("ctrl", dotnet_hash("MainHpByDmg")),
            None
        );
        assert_eq!(
            world
                .entity_dynamics
                .get_str("ctrl", dotnet_hash("MainHpHasAttacker")),
            None
        );
        assert_eq!(
            world
                .entity_dynamics
                .get_str("ctrl", dotnet_hash("SeenSrcTag")),
            Some(42.0)
        );
        assert_eq!(
            world
                .entity_dynamics
                .get_str("hero", dotnet_hash("ListenHpTotal")),
            Some(1.0)
        );
        assert_eq!(
            world
                .entity_dynamics
                .get_str("hero", dotnet_hash("ListenHpByDmg")),
            None
        );

        // 2) Damage-based TriggerStanceCountDown on p1 propagates to ctrl with
        //    by_damage=true and AttackerID = hero.
        let cd = json!({
            "$type": "RPG.GameCore.TriggerStanceCountDown",
            "TargetType": { "Alias": "ParamEntity" }
        });
        let mut cd_ctx = ExecutionContext::new("hero", "test_cd");
        cd_ctx.param_entity_id = Some("p1".into());
        world.execute_task(&cd, &mut cd_ctx).unwrap();
        assert_eq!(
            world
                .entity_dynamics
                .get_str("ctrl", dotnet_hash("MainHpTotal")),
            Some(2.0)
        );
        assert_eq!(
            world
                .entity_dynamics
                .get_str("ctrl", dotnet_hash("MainHpByDmg")),
            Some(1.0)
        );
        assert_eq!(
            world
                .entity_dynamics
                .get_str("ctrl", dotnet_hash("MainHpHasAttacker")),
            Some(1.0)
        );
        assert_eq!(
            world
                .entity_dynamics
                .get_str("hero", dotnet_hash("ListenHpTotal")),
            Some(2.0)
        );
        assert_eq!(
            world
                .entity_dynamics
                .get_str("hero", dotnet_hash("ListenHpByDmg")),
            Some(1.0)
        );

        // 3) Lethal LoseHP on p1 still attributes kill credit to hero without setting
        //    IsHPChangeByDamage on OnBeforeMortallyWonded / OnHPChange / OnListenHPChange.
        let lethal_lose = json!({
            "$type": "RPG.GameCore.LoseHP",
            "TargetType": { "Alias": "ParamEntity" },
            "DamageValue": { "FixedValue": { "Value": 99999.0 } }
        });
        world.execute_task(&lethal_lose, &mut ctx).unwrap();
        assert_eq!(
            world
                .entity_dynamics
                .get_str("ctrl", dotnet_hash("MortalTotal")),
            Some(1.0)
        );
        assert_eq!(
            world
                .entity_dynamics
                .get_str("ctrl", dotnet_hash("MortalByDmg")),
            None
        );
        assert_eq!(
            world
                .entity_dynamics
                .get_str("ctrl", dotnet_hash("MainHpByDmg")),
            Some(1.0)
        );
        assert_eq!(
            world
                .entity_dynamics
                .get_str("hero", dotnet_hash("ListenHpByDmg")),
            Some(1.0)
        );
        assert_eq!(
            world
                .entity_dynamics
                .get_str("hero", dotnet_hash("HeroKillCredit")),
            Some(2.0)
        );
    }
}
