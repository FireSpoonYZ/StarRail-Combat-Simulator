//! Official `TargetAlias` / `TargetType` compound expression evaluator (Phase 2).
//!
//! 1-to-1 parity with `simulator/vm/target_alias.py`:
//! - Atomic anchors (`Caster`, `ModifierOwnerEntity`, `ParamEntity`, `AllLightTeam`, `AllEnemy`, etc.)
//! - Compound set operators: `+` (order-preserving union), `-` (set difference), `|` (fallback if empty)
//! - Chained dot-modifiers: `.GetServant`, `.GetSummoner`, `.RemoveBattleEvent`, `.RemoveUnselectable`,
//!   `.GetAliveOnly`, `.GetAliveOrLimbo`, `.RemoveServant`, `.WithSummoner`, `.WithServant`,
//!   `.SortByHP`, `.SortByHPRatio`, `.Reverse`, `.SortByFormation`, `.SelectFirst`, `.SelectLast`, `.Select<N>`
//! - Structured `TargetType` JSON (`TargetAlias`, `TargetConcat`, `TargetFetchPartner`, `TargetSequence`, `TargetQuery`, etc.)

use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value;
use std::sync::Arc;

mod resolution;
pub(crate) use resolution::{TargetResolution, TargetStop};
pub(in crate::vm) use resolution::{filter as filter_random_targets, shuffle as shuffle_targets};
use resolution::{after, Combine, TargetFrame, TargetResult, Targets};

/// Runtime context for executing an Ability, Modifier callback, Task, or Predicate.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ExecutionContext {
    pub caster_id: String,
    pub ability_name: String,
    pub modifier_owner_id: Option<String>,
    pub modifier_uid: Option<u64>,
    /// Static listener and parent task depth; inherited by suspended tasks.
    pub listener_site: Option<(crate::scheduler::InsertListener, usize)>,
    pub ability_target_ids: Vec<String>,
    /// The original ability list while Retarget temporarily exposes a single visitor.
    pub ability_owner_targets: Option<Vec<String>>,
    pub ability_target_selection: Option<usize>,
    pub skill_target_ids: Vec<String>,
    pub attack_target_ids: Vec<String>,
    pub param_entity_id: Option<String>,
    pub param_entity2_id: Option<String>,
    pub param_skill_targets: Vec<String>,
    pub template_param_targets: Vec<String>,
    #[serde(with = "crate::vm::checkpoint_option")]
    pub template_param_target_spec: Option<Arc<Value>>,
    pub local_dynamics: FxHashMap<i32, f64>,
    pub template_dynamics: Option<Arc<FxHashMap<i32, f64>>>,
    pub damage_data: Option<FxHashMap<String, f64>>,
    pub damage_meta: Option<FxHashMap<String, String>>,
    /// Defender whose damage resolution is currently active. Post-hit-all
    /// callbacks observe the final defender processed by the enclosing damage.
    pub current_damage_defender: Option<String>,
    pub damage_tags: Vec<String>,
    pub heal_data: Option<FxHashMap<String, f64>>,
    pub callback_modifier_name: String,
    pub set_delay_zero_batch: Vec<String>,
    pub set_delay_zero_prev_av: FxHashMap<String, f64>,
    pub callback_behavior_flags: Vec<String>,
    pub callback_status_type: String,
    pub callback_modifier_uid: Option<u64>,
    pub change_value: f64,
    pub change_value2: f64,
    pub param_flags: Vec<String>,
    pub current_skill_type: String,
    pub current_attack_type: String,
    pub custom_strings: FxHashMap<String, String>,
    pub param_strings: Vec<String>,
    pub sp_change_tags: Vec<(i32, i32)>,
    pub change_reason: String,
    pub custom_event_type: (i32, i32),
    pub change_raw_delta: f64,
    pub change_clamped_add: f64,
    pub attack_attacker_id: Option<String>,
    pub param_entity_stack: Vec<Option<String>>,
    pub(crate) in_target_sequence: bool,
    pub template_param_sequences: Option<Arc<FxHashMap<String, Arc<[Value]>>>>,
    pub suppress_damage_retarget_oracle: bool,
    pub retarget_want_mods: Vec<String>,
    pub stack_property_force_refresh: bool,
}

impl ExecutionContext {
    pub fn new(caster_id: impl Into<String>, ability_name: impl Into<String>) -> Self {
        Self {
            caster_id: caster_id.into(),
            ability_name: ability_name.into(),
            ..Default::default()
        }
    }

    pub(crate) fn owner_ability_targets(&self) -> &[String] {
        self.ability_owner_targets.as_deref().unwrap_or(&self.ability_target_ids)
    }

    pub(in crate::vm) fn current_ability_targets(&self) -> &[String] {
        match self.ability_target_selection {
            Some(index) => self.owner_ability_targets().get(index).map(std::slice::from_ref).unwrap_or_default(),
            None => &self.ability_target_ids,
        }
    }

    pub fn clone_with_param(&self, param_entity_id: Option<String>) -> Self {
        let mut next = self.clone();
        next.param_entity_stack.push(self.param_entity_id.clone());
        next.param_entity_id = param_entity_id;
        next
    }
}

/// Lightweight snapshot view of an entity needed by `TargetAlias` & `Predicate` evaluation.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct TargetEntityView {
    pub name: String,
    pub avatar_id: i32,
    pub monster_id: i32,
    pub monster_template_id: i32,
    pub monster_rank: String,
    pub monster_phase: i32,
    pub max_phase: i32,
    pub avatar_base_type: String,
    pub damaging_control_skills: FxHashSet<String>,
    pub is_enemy: bool,
    pub is_memosprite: bool,
    pub is_countdown: bool,
    pub is_battle_event: bool,
    pub is_unselectable: bool,
    pub not_in_formation: bool,
    pub is_departed: bool,
    pub negative_hp_enabled: bool,
    pub is_proxy: bool,
    pub is_dummy: bool,
    pub is_backup: bool,
    pub is_avatar_change_target: bool,
    pub avatar_change_source_id: Option<String>,
    pub avatar_change_target_id: Option<String>,
    pub is_infinite_hp: bool,
    pub is_boss: bool,
    pub is_body_part: bool,
    pub body_part_owner: Option<String>,
    #[serde(default)]
    pub body_part_identify_type: Option<i32>,
    pub current_hp: f64,
    pub max_hp: f64,
    pub current_toughness: f64,
    pub max_toughness: f64,
    pub is_broken: bool,
    pub current_stance_count: i32,
    pub max_red_stance: f64,
    pub current_red_stance: f64,
    pub red_stance_count: i32,
    pub red_stance_active: bool,
    pub energy: f64,
    pub max_energy: f64,
    pub remaining_av: f64,
    pub speed: f64,
    pub element: String,
    pub weaknesses: Vec<String>,
    #[serde(default)]
    pub base_weaknesses: Option<Vec<String>>,
    pub protected_weaknesses: Vec<String>,
    pub master_name: Option<String>,
    pub summoner_name: Option<String>,
    #[serde(default)]
    pub in_attack_limbo: bool,
    pub in_revivable_limbo: bool,
    pub in_deathrattle_limbo: bool,
    pub in_servant_init: bool,
    pub vm_limbo_pending: bool,
    #[serde(default)]
    pub vm_phase_change_pending: bool,
    #[serde(default)]
    pub removed_from_battle: bool,
    pub spawn_seq: usize,
    pub formation_index: Option<f64>,
    pub custom_value_tags: Vec<String>,
    pub custom_value_tag_hashes: FxHashSet<i32>,
    pub skill_tags: FxHashMap<String, Vec<(i32, i32)>>,
    pub unique_name: String,
    pub unselectable_by_teams: Vec<String>,
}

// 4.8 RPG.GameCore.AliveStateMask (resolved-enums.json:6454-6589).
pub(crate) const ALIVE_NO_ONE: u16 = 0;
pub(crate) const ALIVE_BIT_ALIVE: u16 = 1;
pub(crate) const ALIVE_BIT_LIMBO: u16 = 2;
pub(crate) const ALIVE_BIT_LIMBO_REVIVABLE: u16 = 4;
pub(crate) const ALIVE_BIT_DEATHRATTLE: u16 = 8;
pub(crate) const ALIVE_BIT_DYING: u16 = 16;
pub(crate) const ALIVE_BIT_DIED: u16 = 32;
pub(crate) const ALIVE_BIT_WILL_BE_DESTROY: u16 = 64;
pub(crate) const ALIVE_BIT_DESTROYED: u16 = 128;
pub(crate) const ALIVE_BIT_ON_STAGE: u16 = 256;
pub(crate) const ALIVE_BIT_UN_STAGE: u16 = 512;

pub(crate) const ALIVE_MASK_ALIVE_ONLY: u16 = ALIVE_BIT_ALIVE;
pub(crate) const ALIVE_MASK_LIMBO_ONLY: u16 =
    ALIVE_BIT_LIMBO | ALIVE_BIT_LIMBO_REVIVABLE | ALIVE_BIT_DEATHRATTLE;
pub(crate) const ALIVE_MASK_DIED_BUT_NOT_DISPOSE: u16 = ALIVE_BIT_DYING | ALIVE_BIT_DIED;
pub(crate) const ALIVE_MASK_ALIVE_OR_LIMBO: u16 = ALIVE_BIT_ALIVE | ALIVE_MASK_LIMBO_ONLY;
pub(crate) const ALIVE_MASK_ALIVE_OR_REVIVABLE: u16 =
    ALIVE_BIT_ALIVE | ALIVE_BIT_LIMBO_REVIVABLE;
pub(crate) const ALIVE_MASK_LIMBO_OR_DEAD: u16 =
    ALIVE_MASK_LIMBO_ONLY | ALIVE_MASK_DIED_BUT_NOT_DISPOSE;
pub(crate) const ALIVE_MASK_NOT_DESTROYED: u16 = ALIVE_BIT_ALIVE | ALIVE_MASK_LIMBO_OR_DEAD;
pub(crate) const ALIVE_MASK_ALIVE_STATE_CHECK: u16 = 0x00FF;
pub(crate) const ALIVE_MASK_STAGE_CHECK: u16 = ALIVE_BIT_ON_STAGE | ALIVE_BIT_UN_STAGE;
pub(crate) const ALIVE_ANYONE: u16 = 0xFFFF;

fn parse_alive_state_mask_token(tok: &str) -> Option<u16> {
    match tok {
        "NoOne" => Some(ALIVE_NO_ONE),
        "Anyone" => Some(ALIVE_ANYONE),
        "Bit_Alive" | "Mask_AliveOnly" | "Alive" => Some(ALIVE_MASK_ALIVE_ONLY),
        "Bit_Limbo" => Some(ALIVE_BIT_LIMBO),
        "Bit_LimboRevivable" | "Revivable" => Some(ALIVE_BIT_LIMBO_REVIVABLE),
        "Bit_Deathrattle" | "Deathrattle" => Some(ALIVE_BIT_DEATHRATTLE),
        "Bit_Dying" | "Dying" => Some(ALIVE_BIT_DYING),
        "Bit_Died" => Some(ALIVE_BIT_DIED),
        "Bit_WillBeDestroy" => Some(ALIVE_BIT_WILL_BE_DESTROY),
        "Bit_Destroyed" => Some(ALIVE_BIT_DESTROYED),
        "Bit_OnStage" => Some(ALIVE_BIT_ON_STAGE),
        "Bit_UnStage" => Some(ALIVE_BIT_UN_STAGE),
        "Mask_LimboOnly" | "Limbo" => Some(ALIVE_MASK_LIMBO_ONLY),
        "Mask_DiedButNotDispose" | "Dead" | "Died" => Some(ALIVE_MASK_DIED_BUT_NOT_DISPOSE),
        "Mask_AliveOrLimbo" | "AliveOrLimbo" => Some(ALIVE_MASK_ALIVE_OR_LIMBO),
        "Mask_AliveOrRevivable" => Some(ALIVE_MASK_ALIVE_OR_REVIVABLE),
        "Mask_LimboOrDead" => Some(ALIVE_MASK_LIMBO_OR_DEAD),
        "Mask_NotDestroyed" => Some(ALIVE_MASK_NOT_DESTROYED),
        "Mask_AliveStateCheck" => Some(ALIVE_MASK_ALIVE_STATE_CHECK),
        "Mask_StageCheck" => Some(ALIVE_MASK_STAGE_CHECK),
        "-1" => Some(ALIVE_ANYONE),
        _ => tok.parse::<u16>().ok(),
    }
}

pub(crate) fn parse_alive_state_mask_bits(mask: &str) -> Option<u16> {
    let trimmed = mask.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(bits) = parse_alive_state_mask_token(trimmed) {
        return Some(bits);
    }
    let mut acc = 0u16;
    let mut any = false;
    for part in trimmed.split(['|', ',']) {
        let tok = part.trim();
        if tok.is_empty() {
            continue;
        }
        acc |= parse_alive_state_mask_token(tok)?;
        any = true;
    }
    any.then_some(acc)
}

fn parse_alive_state_mask_value(val: Option<&Value>) -> Option<Option<u16>> {
    match val {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) => Some(parse_alive_state_mask_bits(s)),
        Some(Value::Number(n)) => Some(n.as_i64().map(|v| {
            if v < 0 {
                ALIVE_ANYONE
            } else {
                (v as u64).min(u16::MAX as u64) as u16
            }
        })),
        Some(_) => Some(None),
    }
}

pub(crate) fn resolve_alive_state_mask(
    primary: Option<&Value>,
    fallback: Option<&Value>,
) -> Option<u16> {
    if let Some(parsed) = parse_alive_state_mask_value(primary) {
        return parsed;
    }
    if let Some(parsed) = parse_alive_state_mask_value(fallback) {
        return parsed;
    }
    Some(ALIVE_MASK_ALIVE_ONLY)
}

impl TargetEntityView {
    #[inline]
    pub fn is_battle_event_entity(&self) -> bool {
        self.is_countdown || self.is_battle_event
    }

    #[inline]
    pub fn is_alive(&self) -> bool {
        if self.removed_from_battle || self.vm_limbo_pending || self.vm_phase_change_pending {
            return false;
        }
        self.current_hp > 0.0
            || self.is_infinite_hp
            || self.in_deathrattle_limbo
            || self.in_servant_init
    }

    #[inline]
    pub(crate) fn alive_state_bit(&self) -> u16 {
        if self.removed_from_battle {
            ALIVE_BIT_DESTROYED
        } else if self.vm_limbo_pending || self.vm_phase_change_pending {
            ALIVE_BIT_LIMBO
        } else if self.current_hp > 0.0 || self.is_infinite_hp || self.in_servant_init {
            ALIVE_BIT_ALIVE
        } else if self.in_attack_limbo {
            ALIVE_BIT_LIMBO
        } else if self.in_revivable_limbo {
            ALIVE_BIT_LIMBO_REVIVABLE
        } else if self.in_deathrattle_limbo {
            ALIVE_BIT_DEATHRATTLE
        } else {
            ALIVE_BIT_DIED
        }
    }

    #[inline]
    pub(crate) fn stage_state_bit(&self) -> u16 {
        if self.is_departed {
            ALIVE_BIT_UN_STAGE
        } else {
            ALIVE_BIT_ON_STAGE
        }
    }

    #[inline]
    pub(crate) fn is_alive_or_limbo(&self) -> bool {
        self.matches_alive_mask_bits(ALIVE_MASK_ALIVE_OR_LIMBO)
    }

    #[inline]
    pub(crate) fn matches_alive_mask_bits(&self, mask: u16) -> bool {
        if mask == ALIVE_NO_ONE {
            return false;
        }
        // 4.8 IsMatchedByAliveStateMask/2, 0x18FB220C8..22102: bits 8/9 test
        // _IsOnStage independently of the low byte, including revivable limbo.
        let alive_req = mask & ALIVE_MASK_ALIVE_STATE_CHECK;
        let stage_req = mask & ALIVE_MASK_STAGE_CHECK;
        if alive_req == 0 && stage_req == 0 {
            return false;
        }
        let alive_ok = alive_req == 0 || (self.alive_state_bit() & alive_req) != 0;
        let stage_ok = stage_req == 0 || (self.stage_state_bit() & stage_req) != 0;
        alive_ok && stage_ok
    }

    #[inline]
    pub(crate) fn matches_alive_mask(&self, mask: &str) -> Option<bool> {
        parse_alive_state_mask_bits(mask).map(|bits| self.matches_alive_mask_bits(bits))
    }

    // 4.8 AliveStateMask: Bit_LimboRevivable (4) is neither deathrattle (8) nor a death (32).
    #[inline]
    pub(crate) fn matches_revivable_mask(&self, mask: &str) -> Option<bool> {
        if self.in_revivable_limbo {
            return Some(self.matches_alive_mask(mask).unwrap_or(false));
        }
        match mask {
            "Bit_LimboRevivable" => Some(false),
            "Mask_AliveOrRevivable" => {
                Some(self.matches_alive_mask_bits(ALIVE_MASK_ALIVE_OR_REVIVABLE))
            }
            _ => None,
        }
    }

    #[inline]
    pub fn is_unselectable_for(&self, viewer_is_enemy: Option<bool>) -> bool {
        if self.is_unselectable || self.is_departed {
            return true;
        }
        if !self.unselectable_by_teams.is_empty() {
            if let Some(is_en) = viewer_is_enemy {
                let team = if is_en { "TeamDark" } else { "TeamLight" };
                return self.unselectable_by_teams.iter().any(|t| t == team);
            }
        }
        false
    }
}

/// Read-only world interface consumed by `resolve_target_alias` & `resolve_target_type`.
pub trait TargetWorld {
    fn entities(&self) -> &[TargetEntityView];
    #[inline]
    fn get_entity(&self, id: &str) -> Option<&TargetEntityView> {
        let nb = id.as_bytes();
        self.entities()
            .iter()
            .find(|e| e.name.len() == nb.len() && e.name.as_bytes() == nb)
    }
    fn current_turn_entity(&self) -> Option<&str> {
        None
    }
    fn override_turn_action_entity(&self) -> Option<&str> {
        None
    }
    fn current_turn_skill_targets(&self) -> &[String] {
        &[]
    }
    fn named_targets(&self, name: &str) -> Option<&[String]> {
        let _ = name;
        None
    }
    fn dynamic_entity_params(&self, owner_id: &str, key: &str) -> Option<&[String]> {
        let _ = (owner_id, key);
        None
    }
    fn modifier_caster_id(&self, mod_uid: u64) -> Option<&str> {
        let _ = mod_uid;
        None
    }
    fn elation_time_units(&self) -> &[String] {
        &[]
    }
    fn random_enemy_alias(&self, _ctx: &ExecutionContext, pool: Vec<String>) -> Vec<String> {
        pool
    }
    fn shuffle_targets(&self, _ctx: &ExecutionContext, _pool: &mut Vec<String>) -> bool {
        false
    }
    fn pick_enemy_retarget(&self, _caster_id: &str, _candidates: &[String]) -> Option<String> {
        None
    }
    fn pick_ally_retarget(&self, _caster_id: &str, _candidates: &[String]) -> Option<String> {
        None
    }
    fn pick_mod_add_retarget(
        &self,
        _caster_id: &str,
        _candidates: &[String],
        _want_mods: &[String],
    ) -> Option<String> {
        None
    }
    fn enemy_blast_adjoin(&self, _caster_id: &str, _primary_id: &str) -> Option<Vec<String>> {
        None
    }
    fn entity_elation_priority(&self, entity_id: &str) -> i32 {
        let _ = entity_id;
        9999
    }
    fn entity_property(&self, entity_id: &str, prop_name: &str) -> f64 {
        let Some(e) = self.get_entity(entity_id) else {
            return 0.0;
        };
        match prop_name {
            "CurrentHP" => e.current_hp,
            "MaxHP" => e.max_hp,
            "HPRatio" => {
                if e.max_hp > 0.0 {
                    e.current_hp / e.max_hp
                } else {
                    1.0
                }
            }
            "SPRatio" => {
                if e.max_energy > 0.0 {
                    e.energy / e.max_energy
                } else {
                    0.0
                }
            }
            "Speed" => e.speed,
            "CurrentStance" => {
                if e.current_toughness <= 0.0 && e.red_stance_active {
                    e.current_red_stance
                } else {
                    e.current_toughness
                }
            }
            "MaxStance" => e.max_toughness,
            "ActionDelay" => e.remaining_av / 10.0,
            _ => 0.0,
        }
    }
    fn eval_dynamic_num(&self, spec: &Value, ctx: &ExecutionContext, default: f64) -> f64 {
        let _ = ctx;
        match spec {
            Value::Number(n) => n.as_f64().unwrap_or(default),
            Value::Object(m) => m
                .get("FixedValue")
                .and_then(|fv| fv.as_f64().or_else(|| fv.get("Value").and_then(Value::as_f64)))
                .or_else(|| m.get("Value").and_then(Value::as_f64))
                .unwrap_or(default),
            _ => default,
        }
    }
    fn eval_filter_predicate(&self, pred: &Value, ctx: &ExecutionContext) -> bool {
        let _ = (pred, ctx);
        true
    }
    fn include_limbo(&self) -> bool {
        false
    }
    fn include_phase_limbo(&self) -> bool {
        false
    }
    fn include_pending_dead_enemies(&self) -> bool {
        false
    }
    fn has_any_modifier(&self, entity_id: &str) -> bool {
        let _ = entity_id;
        false
    }
    fn is_pending_dead_enemy(&self, entity_id: &str) -> bool {
        let _ = entity_id;
        false
    }
    fn has_pending_deathrattle_action(&self, entity_id: &str) -> bool {
        let _ = entity_id;
        false
    }
    fn resolve_global_target_alias(&self, name: &str) -> Option<&Value> {
        let _ = name;
        None
    }
    fn relation_group_map(&self, rel: &str) -> Option<&FxHashMap<String, String>> {
        let _ = rel;
        None
    }
    fn modifier_value_for_entity(
        &self,
        _entity_id: &str,
        _mod_name: &str,
        _value_type: &str,
    ) -> f64 {
        0.0
    }
    fn modifier_status_count(&self, _entity_id: &str, _status_type: &str) -> usize {
        0
    }
    fn entity_dynamic_value(&self, _entity_id: &str, _key_hash: i32) -> f64 {
        0.0
    }
}

/// Thin wrapper over a `&dyn TargetWorld` that temporarily overrides `include_limbo()` and/or
/// `include_phase_limbo()` for `TargetSequence` retries (e.g. `Predicate.AddedOrAlive == true`
/// or `BattleAllEntity` + `ByCompareMonsterUniqueID`/`ByCompareMonsterID` while a boss is in phase limbo).
pub(crate) struct LimboOverrideWorld<'a>(pub(crate) &'a dyn TargetWorld, pub(crate) bool, pub(crate) bool);

impl<'a> TargetWorld for LimboOverrideWorld<'a> {
    fn entities(&self) -> &[TargetEntityView] {
        self.0.entities()
    }
    fn get_entity(&self, id: &str) -> Option<&TargetEntityView> {
        self.0.get_entity(id)
    }
    fn current_turn_entity(&self) -> Option<&str> {
        self.0.current_turn_entity()
    }
    fn override_turn_action_entity(&self) -> Option<&str> {
        self.0.override_turn_action_entity()
    }
    fn named_targets(&self, name: &str) -> Option<&[String]> {
        self.0.named_targets(name)
    }
    fn dynamic_entity_params(&self, owner_id: &str, key: &str) -> Option<&[String]> {
        self.0.dynamic_entity_params(owner_id, key)
    }
    fn modifier_caster_id(&self, mod_uid: u64) -> Option<&str> {
        self.0.modifier_caster_id(mod_uid)
    }
    fn elation_time_units(&self) -> &[String] {
        self.0.elation_time_units()
    }
    fn random_enemy_alias(&self, ctx: &ExecutionContext, pool: Vec<String>) -> Vec<String> {
        self.0.random_enemy_alias(ctx, pool)
    }
    fn shuffle_targets(&self, ctx: &ExecutionContext, pool: &mut Vec<String>) -> bool {
        self.0.shuffle_targets(ctx, pool)
    }
    fn pick_enemy_retarget(&self, caster_id: &str, candidates: &[String]) -> Option<String> {
        self.0.pick_enemy_retarget(caster_id, candidates)
    }
    fn pick_ally_retarget(&self, caster_id: &str, candidates: &[String]) -> Option<String> {
        self.0.pick_ally_retarget(caster_id, candidates)
    }
    fn pick_mod_add_retarget(
        &self,
        caster_id: &str,
        candidates: &[String],
        want_mods: &[String],
    ) -> Option<String> {
        self.0
            .pick_mod_add_retarget(caster_id, candidates, want_mods)
    }
    fn enemy_blast_adjoin(&self, caster_id: &str, primary_id: &str) -> Option<Vec<String>> {
        self.0.enemy_blast_adjoin(caster_id, primary_id)
    }
    fn entity_elation_priority(&self, entity_id: &str) -> i32 {
        self.0.entity_elation_priority(entity_id)
    }
    fn entity_property(&self, entity_id: &str, prop_name: &str) -> f64 {
        self.0.entity_property(entity_id, prop_name)
    }
    fn eval_dynamic_num(&self, spec: &Value, ctx: &ExecutionContext, default: f64) -> f64 {
        self.0.eval_dynamic_num(spec, ctx, default)
    }
    fn eval_filter_predicate(&self, pred: &Value, ctx: &ExecutionContext) -> bool {
        self.0.eval_filter_predicate(pred, ctx)
    }
    fn include_limbo(&self) -> bool {
        self.1
    }
    fn include_phase_limbo(&self) -> bool {
        self.2
    }
    fn include_pending_dead_enemies(&self) -> bool {
        self.0.include_pending_dead_enemies()
    }
    fn has_any_modifier(&self, entity_id: &str) -> bool {
        self.0.has_any_modifier(entity_id)
    }
    fn is_pending_dead_enemy(&self, entity_id: &str) -> bool {
        self.0.is_pending_dead_enemy(entity_id)
    }
    fn has_pending_deathrattle_action(&self, entity_id: &str) -> bool {
        self.0.has_pending_deathrattle_action(entity_id)
    }
    fn resolve_global_target_alias(&self, name: &str) -> Option<&Value> {
        self.0.resolve_global_target_alias(name)
    }
    fn relation_group_map(&self, rel: &str) -> Option<&FxHashMap<String, String>> {
        self.0.relation_group_map(rel)
    }
    fn modifier_value_for_entity(
        &self,
        entity_id: &str,
        mod_name: &str,
        value_type: &str,
    ) -> f64 {
        self.0.modifier_value_for_entity(entity_id, mod_name, value_type)
    }
    fn modifier_status_count(&self, entity_id: &str, status_type: &str) -> usize {
        self.0.modifier_status_count(entity_id, status_type)
    }
    fn entity_dynamic_value(&self, entity_id: &str, key_hash: i32) -> f64 {
        self.0.entity_dynamic_value(entity_id, key_hash)
    }
}

pub fn dedup_preserve(mut items: Vec<String>) -> Vec<String> {
    if items.len() <= 1 {
        if items.len() == 1 && items[0].is_empty() {
            items.clear();
        }
        return items;
    }
    if items.len() <= 16 {
        let mut write = 0;
        for read in 0..items.len() {
            if items[read].is_empty() {
                continue;
            }
            let dup = items[..write].iter().any(|prev| prev == &items[read]);
            if !dup {
                if write != read {
                    items.swap(write, read);
                }
                write += 1;
            }
        }
        items.truncate(write);
        return items;
    }
    let mut seen = FxHashSet::with_capacity_and_hasher(items.len(), Default::default());
    let mut out = Vec::with_capacity(items.len());
    for s in items {
        if !s.is_empty() && seen.insert(s.clone()) {
            out.push(s);
        }
    }
    out
}

fn viewer_is_enemy(world: &dyn TargetWorld, ctx: &ExecutionContext) -> Option<bool> {
    let vid = if !ctx.caster_id.is_empty() && ctx.caster_id != "__LEVEL__" {
        ctx.caster_id.as_str()
    } else if let Some(oid) = ctx.modifier_owner_id.as_deref() {
        if !oid.is_empty() && oid != "__LEVEL__" {
            oid
        } else {
            return None;
        }
    } else {
        return None;
    };
    world.get_entity(vid).map(|e| e.is_enemy)
}

fn alive_avatars(world: &dyn TargetWorld, ctx: &ExecutionContext, include_unselectable: bool) -> Vec<String> {
    let vie = viewer_is_enemy(world, ctx);
    world
        .entities()
        .iter()
        .filter(|e| {
            !e.is_enemy
                && !e.is_memosprite
                && !e.is_battle_event_entity()
                && (e.is_alive() || (world.include_limbo() && e.is_alive_or_limbo()))
                && (include_unselectable || (!e.is_unselectable_for(vie) && !e.is_proxy))
        })
        .map(|e| e.name.clone())
        .collect()
}

fn alive_allies(
    world: &dyn TargetWorld,
    ctx: &ExecutionContext,
    include_unselectable: bool,
    include_countdown: bool,
) -> Vec<String> {
    let vie = viewer_is_enemy(world, ctx);
    world
        .entities()
        .iter()
        .filter(|e| {
            !e.is_enemy
                && (e.is_alive() || (world.include_limbo() && e.is_alive_or_limbo()))
                && (include_countdown || !e.is_battle_event_entity())
                && (include_unselectable || (!e.is_unselectable_for(vie) && !e.is_proxy))
        })
        .map(|e| e.name.clone())
        .collect()
}

fn alive_allies_unselectable(world: &dyn TargetWorld, ctx: &ExecutionContext) -> Vec<String> {
    let vie = viewer_is_enemy(world, ctx);
    world
        .entities()
        .iter()
        .filter(|e| {
            !e.is_enemy
                && !e.is_battle_event_entity()
                && (e.is_alive() || (world.include_limbo() && e.is_alive_or_limbo()))
                && (e.is_unselectable_for(vie) || e.is_proxy)
        })
        .map(|e| e.name.clone())
        .collect()
}

fn alive_enemies_unselectable(
    world: &dyn TargetWorld,
    ctx: &ExecutionContext,
    has_limbo_suffix: bool,
) -> Vec<String> {
    let vie = viewer_is_enemy(world, ctx);
    alive_enemies_ext(world, ctx, true, false, false, has_limbo_suffix)
        .into_iter()
        .filter(|id| {
            world
                .get_entity(id)
                .is_some_and(|e| e.is_unselectable_for(vie))
        })
        .collect()
}

fn is_castorice_servant(world: &dyn TargetWorld, id: &str) -> bool {
    const CASTORICE_AVATAR_ID: i32 = 1407;
    const CASTORICE_SERVANT_ID: i32 = 11407;
    world.get_entity(id).is_some_and(|e| {
        e.is_memosprite
            && (e.avatar_id == CASTORICE_SERVANT_ID
                || e.master_name
                    .as_deref()
                    .and_then(|m| world.get_entity(m))
                    .is_some_and(|m| m.avatar_id == CASTORICE_AVATAR_ID))
    })
}

fn body_part_root_for_entity(world: &dyn TargetWorld, entity_id: &str) -> Option<String> {
    let ent = world.get_entity(entity_id)?;
    if let Some(owner) = ent.body_part_owner.as_deref() {
        Some(owner.to_string())
    } else {
        Some(ent.name.clone())
    }
}

fn is_in_body_part_group(world: &dyn TargetWorld, entity_id: &str) -> bool {
    world.get_entity(entity_id).is_some_and(|ent| {
        ent.is_body_part
            || ent.body_part_owner.is_some()
            || world
                .entities()
                .iter()
                .any(|other| other.body_part_owner.as_deref() == Some(entity_id))
    })
}

fn body_part_root_for_ctx(world: &dyn TargetWorld, ctx: &ExecutionContext) -> Option<String> {
    let mod_owner = ctx.modifier_owner_id.as_deref().filter(|s| !s.is_empty());
    let caster = (!ctx.caster_id.is_empty()).then_some(ctx.caster_id.as_str());
    for cand in [mod_owner, caster].into_iter().flatten() {
        if is_in_body_part_group(world, cand) {
            return body_part_root_for_entity(world, cand);
        }
    }
    for cand in [mod_owner, caster].into_iter().flatten() {
        if let Some(root) = body_part_root_for_entity(world, cand) {
            return Some(root);
        }
    }
    None
}

fn resolve_part_entity_from_root(
    world: &dyn TargetWorld,
    root: &str,
    part_id: i32,
    has_limbo_suffix: bool,
) -> Vec<String> {
    let include_limbo = world.include_limbo() || has_limbo_suffix;
    if part_id == 0 {
        // Core/owner entity (e.g. AML_Boss_00_IF core) is intentionally unselectable
        // throughout Phase 1/2 and may be queried during phase transitions.
        return world
            .get_entity(root)
            .filter(|e| e.is_alive_or_limbo())
            .map(|e| vec![e.name.clone()])
            .unwrap_or_default();
    }
    world
        .entities()
        .iter()
        .enumerate()
        .filter(|(_, e)| {
            e.is_body_part
                && e.body_part_owner.as_deref() == Some(root)
                && e.body_part_identify_type == Some(part_id)
                && (e.is_alive() || (include_limbo && e.is_alive_or_limbo()))
        })
        .max_by_key(|(idx, e)| (e.spawn_seq, *idx))
        .map(|(_, e)| vec![e.name.clone()])
        .unwrap_or_default()
}

fn alive_enemies(
    world: &dyn TargetWorld,
    ctx: &ExecutionContext,
    include_unselectable: bool,
    include_countdown: bool,
    spatial_order: bool,
) -> Vec<String> {
    alive_enemies_ext(world, ctx, include_unselectable, include_countdown, spatial_order, false)
}

fn alive_enemies_ext(
    world: &dyn TargetWorld,
    ctx: &ExecutionContext,
    include_unselectable: bool,
    include_countdown: bool,
    spatial_order: bool,
    has_limbo_suffix: bool,
) -> Vec<String> {
    alive_enemies_full(
        world,
        ctx,
        include_unselectable,
        include_countdown,
        spatial_order,
        has_limbo_suffix,
        world.include_pending_dead_enemies(),
    )
}

fn alive_enemies_full(
    world: &dyn TargetWorld,
    ctx: &ExecutionContext,
    include_unselectable: bool,
    include_countdown: bool,
    spatial_order: bool,
    has_limbo_suffix: bool,
    include_pending_dead: bool,
) -> Vec<String> {
    let vie = viewer_is_enemy(world, ctx);
    let include_limbo = world.include_limbo();
    let include_phase_limbo = world.include_phase_limbo() || has_limbo_suffix;
    let mut matched: Vec<(usize, &TargetEntityView)> = world
        .entities()
        .iter()
        .enumerate()
        .filter(|(_, e)| {
            if !e.is_enemy {
                return false;
            }
            if !e.is_alive() {
                // A modifier surviving cleanup is not evidence that a dead target is in limbo.
                let pending = include_pending_dead
                    && (e.in_attack_limbo || e.vm_limbo_pending || world.is_pending_dead_enemy(&e.name));
                if e.not_in_formation || !(pending
                    || ((include_limbo || has_limbo_suffix) && e.is_alive_or_limbo())
                    || (include_phase_limbo && e.vm_limbo_pending))
                {
                    return false;
                }
            }
            (include_countdown || !e.is_battle_event_entity())
                && (include_unselectable || !e.is_unselectable_for(vie))
        })
        .collect();
    if !spatial_order {
        matched.sort_by_key(|(idx, e)| (e.spawn_seq, *idx));
    } else if matched.iter().any(|(_, e)| e.formation_index.is_some()) {
        matched.sort_by(|(ia, a), (ib, b)| {
            let fa = a.formation_index.unwrap_or(2.0);
            let fb = b.formation_index.unwrap_or(2.0);
            fa.total_cmp(&fb).then_with(|| ia.cmp(ib))
        });
    }
    matched.into_iter().map(|(_, e)| e.name.clone()).collect()
}

fn servants_of(world: &dyn TargetWorld, eid: &str) -> Vec<String> {
    world
        .entities()
        .iter()
        .filter(|e| e.is_memosprite && e.master_name.as_deref() == Some(eid) && e.is_alive())
        .map(|e| e.name.clone())
        .collect()
}

fn dummies_of(world: &dyn TargetWorld, eid: &str) -> Vec<String> {
    world
        .entities()
        .iter()
        .filter(|e| {
            e.is_dummy
                && e.is_alive()
                && (e.summoner_name.as_deref() == Some(eid)
                    || e.master_name.as_deref() == Some(eid))
        })
        .map(|e| e.name.clone())
        .collect()
}

fn battle_events_of(world: &dyn TargetWorld, eid: &str) -> Vec<String> {
    world
        .entities()
        .iter()
        .filter(|e| {
            e.is_battle_event
                && e.is_alive()
                && (e.summoner_name.as_deref() == Some(eid)
                    || e.master_name.as_deref() == Some(eid))
        })
        .map(|e| e.name.clone())
        .collect()
}

fn summoner_of(world: &dyn TargetWorld, eid: &str) -> Vec<String> {
    if let Some(ent) = world.get_entity(eid) {
        let owner = ent.master_name.as_deref().or(ent.summoner_name.as_deref());
        if let Some(oname) = owner {
            if let Some(m) = world.get_entity(oname) {
                return vec![m.name.clone()];
            }
        }
    }
    Vec::new()
}

fn actual_owner_of(world: &dyn TargetWorld, eid: &str) -> String {
    if let Some(ent) = world.get_entity(eid) {
        if !ent.is_memosprite {
            if let Some(mname) = ent.master_name.as_deref() {
                if world.get_entity(mname).is_some() {
                    return mname.to_string();
                }
            }
        }
    }
    eid.to_string()
}

fn adjoin_of(world: &dyn TargetWorld, ctx: &ExecutionContext, anchor_id: &str, dir: &str) -> Vec<String> {
    let Some(anchor) = world.get_entity(anchor_id) else {
        return Vec::new();
    };
    let pool = if anchor.is_enemy {
        alive_enemies_full(world, ctx, false, false, true, false, true)
    } else {
        alive_allies(world, ctx, false, false)
    };
    if !anchor.is_enemy && caster_is_enemy(world, ctx) {
        if let Some(provided) = world.enemy_blast_adjoin(&ctx.caster_id, &anchor.name) {
            let adjoin: Vec<String> = provided
                .into_iter()
                .filter(|n| world.get_entity(n).is_some_and(|e| !e.is_enemy && e.current_hp > 0.0))
                .collect();
            if dir == "both" {
                return adjoin;
            }
            if let Some(idx) = pool.iter().position(|n| n == &anchor.name) {
                return adjoin
                    .into_iter()
                    .filter(|n| {
                        pool.iter()
                            .position(|p| p == n)
                            .is_some_and(|ni| if dir == "left" { ni < idx } else { ni > idx })
                    })
                    .collect();
            }
            return adjoin;
        }
    }
    let Some(idx) = pool.iter().position(|n| n == &anchor.name) else {
        return Vec::new();
    };
    let left = if idx > 0 { Some(pool[idx - 1].clone()) } else { None };
    let right = if idx + 1 < pool.len() { Some(pool[idx + 1].clone()) } else { None };
    match dir {
        "left" => left.into_iter().collect(),
        "right" => right.into_iter().collect(),
        _ => left.into_iter().chain(right).collect(),
    }
}

fn caster_is_enemy(world: &dyn TargetWorld, ctx: &ExecutionContext) -> bool {
    !ctx.caster_id.is_empty()
        && world
            .get_entity(&ctx.caster_id)
            .is_some_and(|e| e.is_enemy)
}

#[inline]
pub(crate) fn fast_trim(s: &str) -> &str {
    let b = s.as_bytes();
    if b.is_empty() {
        return s;
    }
    let first = b[0];
    let last = b[b.len() - 1];
    if first > b' ' && first < 0x80 && last > b' ' && last < 0x80 {
        s
    } else {
        s.trim()
    }
}

fn resolve_single_token(world: &dyn TargetWorld, token: &str, ctx: &ExecutionContext, native: Option<&super::world::BattleWorld>) -> TargetResult {
    let trimmed = fast_trim(token);
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let parts_buf: Vec<&str>;
    let parts: &[&str] = if !trimmed.as_bytes().contains(&b'.') {
        std::slice::from_ref(&trimmed)
    } else {
        parts_buf = trimmed
            .split('.')
            .map(fast_trim)
            .filter(|s| !s.is_empty())
            .collect();
        if parts_buf.is_empty() {
            return Ok(Vec::new());
        }
        parts_buf.as_slice()
    };
    let base = parts[0];
    let has_limbo_suffix = parts[1..].contains(&"GetAliveOrLimbo");
    let with_limbo = LimboOverrideWorld(world, true, world.include_phase_limbo());
    let light = if has_limbo_suffix { &with_limbo as &dyn TargetWorld } else { world };

    let cur: Vec<String> = match base {
        "Caster" => {
            if ctx.caster_id.is_empty() {
                Vec::new()
            } else {
                vec![ctx.caster_id.clone()]
            }
        }
        "SnapshotPropertyEntity" => {
            let eid = ctx
                .modifier_uid
                .and_then(|u| world.modifier_caster_id(u))
                .unwrap_or(&ctx.caster_id);
            if eid.is_empty() { Vec::new() } else { vec![eid.to_string()] }
        }
        "SnapshotEntityActualOwner" => {
            let eid = ctx
                .modifier_uid
                .and_then(|u| world.modifier_caster_id(u))
                .unwrap_or(&ctx.caster_id);
            if eid.is_empty() {
                Vec::new()
            } else {
                vec![actual_owner_of(world, eid)]
            }
        }
        "ModifierOwnerEntity" => {
            let eid = ctx.modifier_owner_id.as_deref().unwrap_or(&ctx.caster_id);
            if eid.is_empty() { Vec::new() } else { vec![eid.to_string()] }
        }
        "ModifierOwnerSummoner" | "ModifierOwnerAllSummoner" => {
            let eid = ctx.modifier_owner_id.as_deref().unwrap_or(&ctx.caster_id);
            if eid.is_empty() { Vec::new() } else { summoner_of(world, eid) }
        }
        "CasterSummoner" => {
            if ctx.caster_id.is_empty() { Vec::new() } else { summoner_of(world, &ctx.caster_id) }
        }
        "CasterServant" => {
            if ctx.caster_id.is_empty() { Vec::new() } else { servants_of(world, &ctx.caster_id) }
        }
        "CasterSummonedMinions" | "CasterSummonMonster" => {
            if ctx.caster_id.is_empty() {
                Vec::new()
            } else {
                let inc_limbo = world.include_limbo();
                let mut minions: Vec<(usize, &TargetEntityView)> = world
                    .entities()
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| {
                        e.is_enemy
                            && !e.is_battle_event_entity()
                            && (e.summoner_name.as_deref() == Some(ctx.caster_id.as_str())
                                || e.master_name.as_deref() == Some(ctx.caster_id.as_str()))
                            && (e.is_alive() || (inc_limbo && e.is_alive_or_limbo()))
                    })
                    .collect();
                minions.sort_by_key(|(idx, e)| (e.spawn_seq, *idx));
                minions.into_iter().map(|(_, e)| e.name.clone()).collect()
            }
        }
        "ModifierOwnerSummonedMinions" => {
            let own_id = ctx.modifier_owner_id.as_deref().unwrap_or(&ctx.caster_id);
            if own_id.is_empty() {
                Vec::new()
            } else {
                let mut minions: Vec<(usize, &TargetEntityView)> = world
                    .entities()
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| {
                        e.is_enemy
                            && !e.is_battle_event_entity()
                            && (e.summoner_name.as_deref() == Some(own_id)
                                || e.master_name.as_deref() == Some(own_id))
                            && e.is_alive()
                    })
                    .collect();
                minions.sort_by_key(|(idx, e)| (e.spawn_seq, *idx));
                minions.into_iter().map(|(_, e)| e.name.clone()).collect()
            }
        }
        "ParamEntity" => ctx.param_entity_id.clone().into_iter().collect(),
        "ParamEntitySummoner" => {
            let from_param = ctx
                .param_entity_id
                .as_deref()
                .filter(|eid| !eid.is_empty())
                .map(|eid| summoner_of(world, eid))
                .unwrap_or_default();
            if !from_param.is_empty() {
                from_param
            } else {
                let owner = ctx.modifier_owner_id.as_deref().unwrap_or(&ctx.caster_id);
                if owner.is_empty() {
                    Vec::new()
                } else {
                    summoner_of(world, owner)
                }
            }
        }
        "ProjectileHitEntity" => {
            if let Some(pid) = &ctx.param_entity_id {
                vec![pid.clone()]
            } else {
                ctx.ability_target_ids.clone()
            }
        }
        "ParamEntity2" => ctx.param_entity2_id.clone().into_iter().collect(),
        "AbilityTargetEntity" if ctx.ability_target_selection.is_some() => ctx.current_ability_targets().to_vec(),
        "AbilityTargetEntity" | "InherentTargetEntity" => {
            if !ctx.ability_target_ids.is_empty() {
                ctx.ability_target_ids.clone()
            } else if !ctx.caster_id.is_empty() {
                vec![ctx.caster_id.clone()]
            } else {
                Vec::new()
            }
        }
        "AbilityTargetServantOrSummoner" => {
            let base_targets: Vec<String> = if !ctx.ability_target_ids.is_empty() {
                ctx.ability_target_ids.clone()
            } else if !ctx.caster_id.is_empty() {
                vec![ctx.caster_id.clone()]
            } else {
                Vec::new()
            };
            let mut related = Vec::new();
            for eid in &base_targets {
                if world.get_entity(eid).is_some_and(|e| e.is_memosprite) {
                    related.extend(summoner_of(world, eid));
                } else {
                    related.extend(servants_of(world, eid));
                }
            }
            dedup_preserve(related)
        }
        "AbilityTargetGroup" => ctx.owner_ability_targets().to_vec(),
        "AbilityTargetAdjoinEntity" => ctx
            .ability_target_ids
            .first()
            .map(|id| adjoin_of(world, ctx, id, "both"))
            .unwrap_or_default(),
        "AbilityTargetLeftEntity" => ctx
            .ability_target_ids
            .first()
            .map(|id| adjoin_of(world, ctx, id, "left"))
            .unwrap_or_default(),
        "AbilityTargetRightEntity" => ctx
            .ability_target_ids
            .first()
            .map(|id| adjoin_of(world, ctx, id, "right"))
            .unwrap_or_default(),
        "AbilityTargetAndAdjoinEntity" => {
            let mut prim = resolve_single_token(world, "AbilityTargetEntity", ctx, native)?;
            prim.extend(resolve_single_token(world, "AbilityTargetAdjoinEntity", ctx, native)?);
            dedup_preserve(prim)
        }
        "SkillTargetEntityList" => {
            if !ctx.skill_target_ids.is_empty() {
                ctx.skill_target_ids.clone()
            } else {
                ctx.ability_target_ids.clone()
            }
        }
        "ModifierOwnerSkillTargetEntityList" => {
            if !ctx.skill_target_ids.is_empty() {
                ctx.skill_target_ids.clone()
            } else if !ctx.ability_target_ids.is_empty() {
                ctx.ability_target_ids.clone()
            } else {
                world.current_turn_skill_targets().to_vec()
            }
        }
        "SkillSubTargetEntityList" => {
            if ctx.skill_target_ids.len() > 1 {
                ctx.skill_target_ids[1..].to_vec()
            } else {
                Vec::new()
            }
        }
        "ParamEntitySkillTargetEntityList" => {
            if !ctx.param_skill_targets.is_empty() {
                ctx.param_skill_targets.clone()
            } else {
                ctx.skill_target_ids.clone()
            }
        }
        "TemplateParamEntityList" => {
            if !ctx.template_param_targets.is_empty() {
                ctx.template_param_targets.clone()
            } else {
                ctx.param_entity_id.clone().into_iter().collect()
            }
        }
        "ParamEntityList" => {
            if !ctx.template_param_targets.is_empty() {
                ctx.template_param_targets.clone()
            } else if !ctx.param_skill_targets.is_empty() {
                ctx.param_skill_targets.clone()
            } else if !ctx.skill_target_ids.is_empty() {
                ctx.skill_target_ids.clone()
            } else if !ctx.attack_target_ids.is_empty() {
                ctx.attack_target_ids.clone()
            } else {
                ctx.param_entity_id.clone().into_iter().collect()
            }
        }
        "AttackTargetList" | "ParamEntityAttackTargetList" | "AbilityAttackTargetList" => {
            if !ctx.attack_target_ids.is_empty() {
                ctx.attack_target_ids.clone()
            } else {
                ctx.ability_target_ids.clone()
            }
        }
        "CurrentTurnOwnerEntity" => {
            world.current_turn_entity().map(str::to_string).into_iter().collect()
        }
        "CurrentTurnActionEntity" => {
            world
                .current_turn_entity()
                .or_else(|| world.override_turn_action_entity())
                .map(str::to_string)
                .into_iter()
                .collect()
        }
        "TurnActionEntitySkillTarget" => {
            let tgts = world.current_turn_skill_targets();
            if !tgts.is_empty() {
                tgts.to_vec()
            } else if !ctx.skill_target_ids.is_empty() {
                ctx.skill_target_ids.clone()
            } else if !ctx.attack_target_ids.is_empty() {
                ctx.attack_target_ids.clone()
            } else {
                ctx.ability_target_ids.clone()
            }
        }
        "SkillPointEntity" => {
            let tgts = world.current_turn_skill_targets();
            tgts.first()
                .or_else(|| ctx.skill_target_ids.first())
                .or_else(|| ctx.attack_target_ids.first())
                .or_else(|| ctx.ability_target_ids.first())
                .cloned()
                .into_iter()
                .collect()
        }
        "CurrentAimAtTarget" => ctx.ability_target_ids.first().cloned().into_iter().collect(),
        "AllLightTeam" | "AllLightMember" => alive_allies(light, ctx, false, false),
        "AllLightTeamIgnoreServant" => alive_avatars(light, ctx, false),
        "AllDarkTeamDyingCharacter" => {
            let mut pairs: Vec<(usize, &TargetEntityView)> = world
                .entities()
                .iter()
                .enumerate()
                .filter(|(_, e)| e.is_enemy && (e.in_deathrattle_limbo || e.vm_limbo_pending))
                .collect();
            pairs.sort_by_key(|(idx, e)| (e.spawn_seq, *idx));
            pairs.into_iter().map(|(_, e)| e.name.clone()).collect()
        }
        "DamageAttackerEntity" => {
            if ctx.caster_id.is_empty() { Vec::new() } else { vec![ctx.caster_id.clone()] }
        }
        "CurrentDamageAttackerEntity" => {
            let aid = ctx
                .damage_meta
                .as_ref()
                .and_then(|m| m.get("AttackerID").cloned())
                .or_else(|| {
                    if ctx.param_entity_id.is_some()
                        && ctx.param_entity_id != ctx.modifier_owner_id
                    {
                        ctx.param_entity_id.clone()
                    } else {
                        None
                    }
                })
                .or_else(|| ctx.attack_attacker_id.clone())
                .or_else(|| {
                    if ctx.caster_id.is_empty() { None } else { Some(ctx.caster_id.clone()) }
                });
            aid.into_iter().collect()
        }
        "DamageDefenderEntity" => {
            if let Some(pid) = &ctx.param_entity_id {
                vec![pid.clone()]
            } else if let Some(a) = ctx.attack_target_ids.first() {
                vec![a.clone()]
            } else {
                ctx.ability_target_ids.first().cloned().into_iter().collect()
            }
        }
        "DarkTeamEntity" => alive_enemies(world, ctx, false, false, false)
            .into_iter()
            .take(1)
            .collect(),
        "LightTeamEntity" => vec!["__LIGHT_TEAM__".to_string()],
        "BattleAllEntity" => {
            let mut all = alive_allies(light, ctx, true, true);
            all.extend(alive_enemies_ext(world, ctx, true, true, false, has_limbo_suffix));
            dedup_preserve(all)
        }
        "LightTeamLeftWithoutServant" => alive_avatars(world, ctx, false)
            .into_iter()
            .take(1)
            .collect(),
        "DarkTeamLeft" => alive_enemies(world, ctx, false, false, true)
            .into_iter()
            .take(1)
            .collect(),
        "DarkTeamRight" => alive_enemies(world, ctx, false, false, true)
            .into_iter()
            .last()
            .into_iter()
            .collect(),
        "ParamEntityActualOwner" => ctx
            .param_entity_id
            .as_deref()
            .map(|p| actual_owner_of(world, p))
            .into_iter()
            .collect(),
        "CasterAdjoinEntity" => adjoin_of(world, ctx, &ctx.caster_id, "both"),
        "CasterLeftEntity" => adjoin_of(world, ctx, &ctx.caster_id, "left"),
        "CasterRightEntity" => adjoin_of(world, ctx, &ctx.caster_id, "right"),
        "ModifierOwnerAdjoinEntity" | "ModifierOwnerEntityAdjoinEntity" => {
            let oid = ctx.modifier_owner_id.as_deref().unwrap_or(&ctx.caster_id);
            adjoin_of(world, ctx, oid, "both")
        }
        "ModifierOwnerEntityAndAdjoinEntity" => {
            let oid = ctx.modifier_owner_id.as_deref().unwrap_or(&ctx.caster_id);
            let mut out = if oid.is_empty() { Vec::new() } else { vec![oid.to_string()] };
            out.extend(adjoin_of(world, ctx, oid, "both"));
            dedup_preserve(out)
        }
        "ParamEntityAdjoinEntity" | "ProjectileHitEntityAdjoinEntity" => ctx
            .param_entity_id
            .as_deref()
            .map(|p| adjoin_of(world, ctx, p, "both"))
            .unwrap_or_default(),
        "AllTeamMember" => {
            if caster_is_enemy(world, ctx) {
                alive_enemies(world, ctx, false, false, false)
            } else {
                alive_allies(light, ctx, false, false)
            }
        }
        "AllTeammate" | "AllTeammateOnlyAddSPOnceForServant" => {
            let list = if caster_is_enemy(world, ctx) {
                alive_enemies(world, ctx, false, false, false)
            } else {
                alive_allies(world, ctx, false, false)
            };
            let filtered: Vec<String> = list
                .into_iter()
                .filter(|id| id != &ctx.caster_id)
                .collect();
            if base == "AllTeammateOnlyAddSPOnceForServant" {
                let mut seen_masters: FxHashSet<String> = FxHashSet::default();
                let mut deduped: Vec<String> = Vec::with_capacity(filtered.len());
                for eid in &filtered {
                    if let Some(ent) = world.get_entity(eid) {
                        if ent.is_memosprite {
                            if let Some(master) = ent.master_name.as_deref() {
                                if master == ctx.caster_id
                                    || seen_masters.contains(master)
                                    || filtered.iter().any(|x| x == master)
                                {
                                    continue;
                                }
                                seen_masters.insert(master.to_string());
                                deduped.push(eid.clone());
                                continue;
                            }
                        }
                    }
                    seen_masters.insert(eid.clone());
                    deduped.push(eid.clone());
                }
                deduped
            } else {
                filtered
            }
        }
        "AllTeammateWithUnselectable" | "AllUnselectableWithAllTeammate" => {
            let list = if caster_is_enemy(world, ctx) {
                alive_enemies(world, ctx, true, false, false)
            } else {
                alive_allies(world, ctx, true, false)
            };
            let self_id = if !ctx.caster_id.is_empty() && ctx.caster_id != "__LEVEL__" {
                ctx.caster_id.as_str()
            } else {
                ctx.modifier_owner_id.as_deref().unwrap_or("")
            };
            list.into_iter().filter(|id| id != self_id).collect()
        }
        "AllLightTeamWithAllLightTeamUnselectable"
        | "AllLightTeamWithAllUnselectableLightTeam"
        | "TeamFormation" => alive_allies(light, ctx, true, false),
        "AllTeamMemberWithUnselectable" | "AllUnselectableWithAllTeamMember" => {
            if caster_is_enemy(world, ctx) {
                alive_enemies_ext(world, ctx, true, false, false, has_limbo_suffix)
            } else {
                alive_allies(light, ctx, true, false)
            }
        }
        "AllLightTeamUnselectable" => alive_allies_unselectable(light, ctx),
        "AllDarkTeamUnselectable" => alive_enemies_unselectable(world, ctx, has_limbo_suffix),
        "AllUnselectable" => {
            let mut all = alive_allies_unselectable(light, ctx);
            all.extend(alive_enemies_unselectable(world, ctx, has_limbo_suffix));
            dedup_preserve(all)
        }
        "AllLightTeamWithAllDarkTeam" => {
            let mut all = alive_allies(light, ctx, false, false);
            all.extend(alive_enemies_ext(
                world,
                ctx,
                false,
                false,
                false,
                has_limbo_suffix,
            ));
            dedup_preserve(all)
        }
        "AllLightTeamWithAllDarkTeamWithAllUnSelectable"
        | "AllLightTeamWithAllDarkTeamWithAllUnselectable" => {
            let mut all = alive_allies(light, ctx, true, false);
            all.extend(alive_enemies_ext(
                world,
                ctx,
                true,
                false,
                false,
                has_limbo_suffix,
            ));
            dedup_preserve(all)
        }
        "AllLightTeamWithoutCastoriceServant" => alive_allies(light, ctx, false, false)
            .into_iter()
            .filter(|id| !is_castorice_servant(light, id))
            .collect(),
        "AllLightTeamWithUnselectableWithoutCastoriceServant" => {
            alive_allies(light, ctx, true, false)
                .into_iter()
                .filter(|id| !is_castorice_servant(light, id))
                .collect()
        }
        "CasterWithAllEnemy" => {
            let mut out = if ctx.caster_id.is_empty() {
                Vec::new()
            } else {
                vec![ctx.caster_id.clone()]
            };
            if caster_is_enemy(world, ctx) {
                out.extend(alive_allies(world, ctx, false, false));
            } else {
                out.extend(alive_enemies_ext(
                    world,
                    ctx,
                    false,
                    false,
                    false,
                    has_limbo_suffix,
                ));
            }
            dedup_preserve(out)
        }
        "CasterWithAllEnemyWithAllUnselectable" => {
            let mut out = if ctx.caster_id.is_empty() {
                Vec::new()
            } else {
                vec![ctx.caster_id.clone()]
            };
            if caster_is_enemy(world, ctx) {
                out.extend(alive_allies(world, ctx, true, false));
            } else {
                out.extend(alive_enemies_ext(
                    world,
                    ctx,
                    true,
                    false,
                    false,
                    has_limbo_suffix,
                ));
            }
            dedup_preserve(out)
        }
        "CasterWithAllLightTeamWithAllLightTeamUnselectable" => {
            let mut out = if ctx.caster_id.is_empty() {
                Vec::new()
            } else {
                vec![ctx.caster_id.clone()]
            };
            out.extend(alive_allies(light, ctx, true, false));
            dedup_preserve(out)
        }
        "AllDarkTeam" => alive_enemies_ext(world, ctx, false, false, false, has_limbo_suffix),
        "AllEnemy" | "TauntOrRandomEnemy" => {
            if caster_is_enemy(world, ctx) {
                alive_allies(world, ctx, false, false)
            } else {
                alive_enemies_ext(world, ctx, false, false, false, has_limbo_suffix)
            }
        }
        "ModifierOwnerEntityAllTeammate" => {
            let owner_id = ctx
                .modifier_owner_id
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(&ctx.caster_id);
            let owner_ctx = ExecutionContext::new(owner_id, &ctx.ability_name);
            match world.get_entity(owner_id) {
                Some(owner) if owner.is_enemy => {
                    alive_enemies_ext(world, &owner_ctx, false, false, false, has_limbo_suffix)
                        .into_iter()
                        .filter(|id| id != owner_id)
                        .collect()
                }
                Some(_) => alive_allies(light, &owner_ctx, false, false)
                    .into_iter()
                    .filter(|id| id != owner_id)
                    .collect(),
                None => Vec::new(),
            }
        }
        "ModifierOwnerAllEnemy" => {
            let owner_id = ctx
                .modifier_owner_id
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(&ctx.caster_id);
            let owner_is_enemy = world.get_entity(owner_id).is_some_and(|e| e.is_enemy);
            if owner_is_enemy {
                alive_allies(world, ctx, false, false)
            } else {
                alive_enemies_ext(world, ctx, false, false, false, has_limbo_suffix)
            }
        }
        "AllEnemyIgnoreServant" | "TauntOrRandomEnemyWithoutServant" => {
            if caster_is_enemy(world, ctx) {
                alive_avatars(world, ctx, false)
            } else {
                alive_enemies_ext(world, ctx, false, false, false, has_limbo_suffix)
                    .into_iter()
                    .filter(|id| !world.get_entity(id).is_some_and(|e| e.is_memosprite))
                    .collect()
            }
        }
        "AllDarkTeamWithAllDarkTeamUnselectable" => alive_enemies_ext(world, ctx, true, false, false, has_limbo_suffix),
        "AllEnemyWithUnSelectable" => {
            if caster_is_enemy(world, ctx) {
                alive_allies(world, ctx, true, false)
            } else {
                alive_enemies_ext(world, ctx, true, false, false, has_limbo_suffix)
            }
        }
        "AllEnemyWithUnSelectableIgnoreServant" => {
            if caster_is_enemy(world, ctx) {
                alive_avatars(world, ctx, true)
            } else {
                alive_enemies_ext(world, ctx, true, false, false, has_limbo_suffix)
                    .into_iter()
                    .filter(|id| !world.get_entity(id).is_some_and(|e| e.is_memosprite))
                    .collect()
            }
        }
        "ServantEntityList" => world
            .entities()
            .iter()
            .filter(|e| e.is_memosprite && !e.is_enemy && e.is_alive())
            .map(|e| e.name.clone())
            .collect(),
        "LeftToRightLightTeamTarget" | "RightToLeftLightTeamTarget" => {
            let allies = alive_allies(world, ctx, false, false);
            let mut avatars = Vec::new();
            let mut memos = Vec::new();
            for n in allies {
                if world.get_entity(&n).is_some_and(|e| e.is_memosprite) {
                    memos.push(n);
                } else {
                    avatars.push(n);
                }
            }
            let av_rank: FxHashMap<&str, usize> = avatars
                .iter()
                .enumerate()
                .map(|(i, n)| (n.as_str(), i))
                .collect();
            memos.sort_by_key(|m| {
                world
                    .get_entity(m)
                    .and_then(|e| e.master_name.as_deref())
                    .and_then(|mn| av_rank.get(mn).copied())
                    .unwrap_or(99)
            });
            let mut ordered = Vec::with_capacity(avatars.len() + memos.len());
            ordered.extend(avatars);
            ordered.extend(memos);
            if base == "LeftToRightLightTeamTarget" {
                ordered.reverse();
            }
            ordered
        }
        "LeftToRightDarkTeamTarget" => alive_enemies(world, ctx, false, false, true),
        "RightToLeftDarkTeamTarget" => {
            let mut v = alive_enemies(world, ctx, false, false, true);
            v.reverse();
            v
        }
        "LightTeamCenter" | "DarkTeamCenter" | "AllTeamCenter" | "LevelEntity" => {
            vec!["__LEVEL__".to_string()]
        }
        "RobinS_Rank01_HighestHPEnemy" => {
            let enemies = alive_enemies(world, ctx, false, false, false);
            enemies
                .into_iter()
                .filter_map(|n| world.get_entity(&n).map(|e| (n, e.current_hp)))
                .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
                .map(|(n, _)| vec![n])
                .unwrap_or_default()
        }
        "BattleEventCaster" => {
            let mut owner_id: Option<String> = None;
            for cand_id in [ctx.modifier_owner_id.as_deref(), Some(ctx.caster_id.as_str())]
                .into_iter()
                .flatten()
            {
                if cand_id.is_empty() {
                    continue;
                }
                if let Some(cand_ent) = world.get_entity(cand_id) {
                    if cand_ent.is_battle_event_entity() {
                        if let Some(mname) = cand_ent.master_name.as_deref() {
                            if !mname.is_empty() && world.get_entity(mname).is_some() {
                                owner_id = Some(mname.to_string());
                                break;
                            }
                        }
                    }
                }
            }
            if let Some(oid) = owner_id {
                vec![oid]
            } else if let Some(named) = world.named_targets("BattleEventCaster") {
                named
                    .iter()
                    .filter(|n| world.get_entity(n).is_some())
                    .cloned()
                    .collect()
            } else {
                Vec::new()
            }
        }
        other
            if other
                .strip_prefix("PartEntity")
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())) =>
        {
            let part_id = other["PartEntity".len()..].parse::<i32>().unwrap_or(-1);
            if part_id < 0 {
                Vec::new()
            } else if let Some(root) = body_part_root_for_ctx(world, ctx) {
                resolve_part_entity_from_root(world, &root, part_id, has_limbo_suffix)
            } else {
                Vec::new()
            }
        }
        other => {
            if let Some(g_spec) = world.resolve_global_target_alias(other) {
                after(resolve_inner(world, Some(g_spec), ctx, native, None), || TargetFrame::Suffix {
                    modifiers: parts[1..].iter().map(|s| s.to_string()).collect(),
                })?
            } else if let Some(named) = world.named_targets(other) {
                named
                    .iter()
                    .filter(|n| world.get_entity(n).is_some())
                    .cloned()
                    .collect()
            } else if let Some(ent) = world.get_entity(other) {
                vec![ent.name.clone()]
            } else {
                let other_hash = crate::expr::dotnet_hash(other);
                world
                    .entities()
                    .iter()
                    .filter(|e| {
                        (e.unique_name == other
                            || e.custom_value_tags.iter().any(|t| t == other)
                            || e.custom_value_tag_hashes.contains(&other_hash))
                            && (e.is_alive()
                                || e.in_deathrattle_limbo
                                || e.vm_limbo_pending
                                || world.current_turn_entity() == Some(e.name.as_str()))
                    })
                    .map(|e| e.name.clone())
                    .collect()
            }
        }
    };

    let cur = if matches!(base, "TauntOrRandomEnemy" | "TauntOrRandomEnemyWithoutServant") {
        match native {
            Some(battle) => after(battle.pick_random_enemy_alias(ctx, cur, true), || TargetFrame::Suffix {
                modifiers: parts[1..].iter().map(|s| s.to_string()).collect(),
            })?,
            None => world.random_enemy_alias(ctx, cur),
        }
    } else {
        cur
    };
    apply_suffix(world, ctx, cur, parts[1..].iter().copied(), native)
}

fn apply_suffix<'a>(
    world: &dyn TargetWorld,
    ctx: &ExecutionContext,
    mut cur: Targets,
    mut modifiers: impl Iterator<Item = &'a str>,
    native: Option<&super::world::BattleWorld>,
) -> TargetResult {
    let vie = viewer_is_enemy(world, ctx);
    while let Some(m) = modifiers.next() {
        match m {
            // 4.8 suffix 175 (0x19F1290CE) dispatches the same TargetShuffle.
            "Shuffle" => {
                if let Some(battle) = native {
                    cur = after(resolution::shuffle(battle, ctx, cur, true, None), || TargetFrame::Suffix {
                        modifiers: modifiers.by_ref().map(str::to_owned).collect(),
                    })?;
                } else {
                    world.shuffle_targets(ctx, &mut cur);
                }
            }
            "GetServant" => {
                let mut nxt = Vec::new();
                for eid in &cur {
                    nxt.extend(servants_of(world, eid));
                }
                cur = dedup_preserve(nxt);
            }
            "GetSummoner" | "GetCreator" => {
                let mut nxt = Vec::new();
                for eid in &cur {
                    nxt.extend(summoner_of(world, eid));
                }
                cur = dedup_preserve(nxt);
            }
            "GetBattleEvent" => {
                let mut nxt = Vec::new();
                for eid in &cur {
                    nxt.extend(battle_events_of(world, eid));
                }
                cur = dedup_preserve(nxt);
            }
            "RemoveBattleEvent" => {
                cur.retain(|eid| {
                    eid != "__LEVEL__"
                        && !world
                            .get_entity(eid)
                            .is_some_and(TargetEntityView::is_battle_event_entity)
                });
            }
            "RemoveUnselectable" => {
                cur.retain(|eid| {
                    !world
                        .get_entity(eid)
                        .is_some_and(|e| e.is_unselectable_for(vie))
                });
            }
            "GetCharacterChangeTarget" => {
                let mut nxt = Vec::new();
                for eid in &cur {
                    if let Some(tid) = world
                        .get_entity(eid)
                        .and_then(|e| e.avatar_change_target_id.as_deref())
                    {
                        if world.get_entity(tid).is_some() {
                            nxt.push(tid.to_string());
                        }
                    }
                }
                cur = dedup_preserve(nxt);
            }
            "GetCharacterChangeSource" => {
                let mut nxt = Vec::new();
                for eid in &cur {
                    if let Some(sid) = world
                        .get_entity(eid)
                        .and_then(|e| e.avatar_change_source_id.as_deref())
                    {
                        if world.get_entity(sid).is_some() {
                            nxt.push(sid.to_string());
                        }
                    }
                }
                cur = dedup_preserve(nxt);
            }
            "GetAliveOnly" => {
                cur.retain(|eid| {
                    world.get_entity(eid).is_some_and(|e| {
                        !e.vm_limbo_pending
                            && !e.in_deathrattle_limbo
                            && (e.current_hp > 0.0 || e.is_infinite_hp)
                    })
                });
            }
            "GetAliveOrLimbo" => {
                cur.retain(|eid| world.get_entity(eid).is_some_and(TargetEntityView::is_alive_or_limbo));
            }
            "RemoveServant" => {
                cur.retain(|eid| {
                    !world
                        .get_entity(eid)
                        .is_some_and(|e| e.is_memosprite || e.is_backup)
                });
            }
            "RemoveBackupServant" => {
                cur.retain(|eid| !world.get_entity(eid).is_some_and(|e| e.is_backup));
            }
            "WithBattleEvent" => {
                let mut nxt = cur.clone();
                for eid in &cur {
                    nxt.extend(battle_events_of(world, eid));
                }
                cur = dedup_preserve(nxt);
            }
            "GetActualOwner" => {
                let mapped: Vec<String> = cur.iter().map(|id| actual_owner_of(world, id)).collect();
                cur = dedup_preserve(mapped);
            }
            "GetDummyCharacter" => {
                let mut nxt = Vec::new();
                for eid in &cur {
                    if world.get_entity(eid).is_some_and(|e| e.is_dummy) {
                        nxt.push(eid.clone());
                    } else {
                        nxt.extend(dummies_of(world, eid));
                    }
                }
                cur = dedup_preserve(nxt);
            }
            "GetServantAndDummyCharacter" => {
                let mut nxt = Vec::new();
                for eid in &cur {
                    nxt.extend(servants_of(world, eid));
                    nxt.extend(dummies_of(world, eid));
                }
                cur = dedup_preserve(nxt);
            }
            "RemoveNonSelfCreateBattleEvent" => {
                cur.retain(|eid| {
                    let Some(e) = world.get_entity(eid) else {
                        return true;
                    };
                    if !e.is_battle_event_entity() {
                        return true;
                    }
                    let creator = e.master_name.as_deref();
                    let owner = e.summoner_name.as_deref().or(e.master_name.as_deref());
                    match (creator, owner) {
                        (Some(c), Some(o)) if !c.is_empty() && !o.is_empty() => c == o,
                        _ => true,
                    }
                });
            }
            "WithSummoner" => {
                let mut nxt = cur.clone();
                for eid in &cur {
                    nxt.extend(summoner_of(world, eid));
                }
                cur = dedup_preserve(nxt);
            }
            "WithServant" => {
                let mut nxt = cur.clone();
                for eid in &cur {
                    nxt.extend(servants_of(world, eid));
                }
                cur = dedup_preserve(nxt);
            }
            "GetSkillAllTarget" => {
                let raw = if !ctx.skill_target_ids.is_empty() {
                    ctx.skill_target_ids.clone()
                } else if !ctx.param_skill_targets.is_empty() {
                    ctx.param_skill_targets.clone()
                } else {
                    ctx.ability_target_ids.clone()
                };
                cur = dedup_preserve(raw);
            }
            "SortByHP" => {
                cur.sort_by(|a, b| {
                    let ha = world.get_entity(a).map(|e| e.current_hp).unwrap_or(0.0);
                    let hb = world.get_entity(b).map(|e| e.current_hp).unwrap_or(0.0);
                    ha.total_cmp(&hb)
                });
            }
            "SortByHPRatio" => {
                cur.sort_by(|a, b| {
                    let ra = world.entity_property(a, "HPRatio");
                    let rb = world.entity_property(b, "HPRatio");
                    ra.total_cmp(&rb)
                });
            }
            "Reverse" => cur.reverse(),
            "SortByFormation" => {
                let pos_map: FxHashMap<&str, usize> = world
                    .entities()
                    .iter()
                    .enumerate()
                    .map(|(i, e)| (e.name.as_str(), i))
                    .collect();
                cur.sort_by(|a, b| {
                    let pa = pos_map.get(a.as_str()).copied().unwrap_or(9999);
                    let pb = pos_map.get(b.as_str()).copied().unwrap_or(9999);
                    let fa = world.get_entity(a).and_then(|e| e.formation_index);
                    let fb = world.get_entity(b).and_then(|e| e.formation_index);
                    let ka = (if fa.is_some() { 0 } else { 1 }, fa.unwrap_or(pa as f64), pa);
                    let kb = (if fb.is_some() { 0 } else { 1 }, fb.unwrap_or(pb as f64), pb);
                    ka.0.cmp(&kb.0)
                        .then_with(|| ka.1.total_cmp(&kb.1))
                        .then_with(|| ka.2.cmp(&kb.2))
                });
            }
            "SortByActionOrder" => {
                cur.sort_by(|a, b| {
                    let ea = world.get_entity(a);
                    let eb = world.get_entity(b);
                    let ava = ea
                        .filter(|e| e.speed > 0.0)
                        .map(|e| e.remaining_av)
                        .unwrap_or(f64::INFINITY);
                    let avb = eb
                        .filter(|e| e.speed > 0.0)
                        .map(|e| e.remaining_av)
                        .unwrap_or(f64::INFINITY);
                    ava.partial_cmp(&avb)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then_with(|| {
                            ea.map_or(usize::MAX, |e| e.spawn_seq)
                                .cmp(&eb.map_or(usize::MAX, |e| e.spawn_seq))
                        })
                });
            }
            "SelectFirst" => {
                if cur.len() > 1 {
                    cur.truncate(1);
                }
            }
            "SelectLast" => {
                cur = cur.into_iter().last().into_iter().collect();
            }
            "GetAllTeamMember" => {
                let mut nxt = Vec::new();
                for eid in &cur {
                    if eid == "__LEVEL__" {
                        continue;
                    }
                    if let Some(ent) = world.get_entity(eid) {
                        if ent.is_enemy {
                            nxt.extend(alive_enemies(world, ctx, true, true, false));
                        } else {
                            nxt.extend(alive_allies(world, ctx, true, true));
                        }
                    }
                }
                cur = dedup_preserve(nxt);
            }
            other => {
                if let Some(num_s) = other.strip_prefix("Select") {
                    if let Ok(n) = num_s.parse::<usize>() {
                        if n >= 1 && n <= cur.len() {
                            cur = vec![cur[n - 1].clone()];
                        } else {
                            cur.clear();
                        }
                    }
                }
            }
        }
    }

    Ok(cur)
}

fn resolve_alias_term(
    world: &dyn TargetWorld, term: &str, ctx: &ExecutionContext,
    native: Option<&super::world::BattleWorld>,
) -> TargetResult {
    let t = fast_trim(term);
    if t.starts_with('(') {
        let bytes = t.as_bytes();
        let mut depth = 0usize;
        let mut close_idx = None;
        for (i, &b) in bytes.iter().enumerate() {
            if b == b'(' {
                depth += 1;
            } else if b == b')' {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    close_idx = Some(i);
                    break;
                }
            }
        }
        if let Some(ci) = close_idx {
            let inner = &t[1..ci];
            let mods = fast_trim(&t[ci + 1..]).split('.').map(fast_trim).filter(|s| !s.is_empty());
            let cur = after(resolve_alias(world, inner, ctx, native, Vec::new(), '+'), || TargetFrame::Suffix {
                modifiers: mods.clone().map(str::to_owned).collect(),
            })?;
            return apply_suffix(world, ctx, cur, mods, native);
        }
    }
    resolve_single_token(world, t, ctx, native)
}

/// Evaluate a compound `TargetAlias` expression supporting `(…)`, `+`, `-`, and `|`.
pub fn resolve_target_alias(world: &dyn TargetWorld, alias: &str, ctx: &ExecutionContext) -> Vec<String> {
    resolve_alias(world, alias, ctx, None, Vec::new(), '+').unwrap_or_default()
}

fn resolve_alias(
    world: &dyn TargetWorld,
    alias: &str,
    ctx: &ExecutionContext,
    native: Option<&super::world::BattleWorld>,
    mut result: Targets,
    mut op: char,
) -> TargetResult {
    let s = fast_trim(alias);
    if s.is_empty() {
        return Ok(result);
    }
    if result.is_empty() && op == '+' {
        match s {
            "Caster" => return Ok(if ctx.caster_id.is_empty() { Vec::new() } else { vec![ctx.caster_id.clone()] }),
            "ParamEntity" => return Ok(ctx.param_entity_id.clone().into_iter().collect()),
            "ModifierOwnerEntity" => {
                let eid = ctx.modifier_owner_id.as_deref().unwrap_or(&ctx.caster_id);
                return Ok(if eid.is_empty() { Vec::new() } else { vec![eid.to_string()] });
            }
            "ParamEntity2" => return Ok(ctx.param_entity2_id.clone().into_iter().collect()),
            _ => {}
        }
    }
    let mut start = 0;
    let mut depth = 0usize;
    for (i, sep) in s.char_indices().map(|(i, c)| (i, Some(c))).chain(std::iter::once((s.len(), None))) {
        match sep {
            Some('(') => depth += 1,
            Some(')') => depth = depth.saturating_sub(1),
            Some('+' | '-' | '|') if depth == 0 => (),
            None => (),
            _ => continue,
        }
        if matches!(sep, Some('(' | ')')) { continue; }
        let term = s[start..i].trim();
        if !term.is_empty() {
            let items = after(resolve_alias_term(world, term, ctx, native), || TargetFrame::Alias {
                result: result.clone(), op, rest: s[i..].to_string(),
            })?;
            result = Combine::alias(op).merge(result, items);
        }
        if let Some(ch) = sep {
            op = ch;
            start = i + 1;
        }
    }
    Ok(result)
}

/// Evaluate any official `TargetType` JSON node (`TargetAlias`, `TargetConcat`, `TargetSequence`, `TargetQuery`, etc.).
pub fn resolve_target_type(
    world: &dyn TargetWorld,
    spec: Option<&Value>,
    ctx: &ExecutionContext,
) -> Vec<String> {
    resolve_inner(world, spec, ctx, None, None).unwrap_or_default()
}

fn resolve_inner(
    world: &dyn TargetWorld,
    spec: Option<&Value>,
    ctx: &ExecutionContext,
    native: Option<&super::world::BattleWorld>,
    resumed: Option<(usize, Targets)>,
) -> TargetResult {
    let val = spec.unwrap_or(&Value::Null);
    match val {
        Value::Null => Ok(if ctx.caster_id.is_empty() { Vec::new() } else { vec![ctx.caster_id.clone()] }),
        Value::String(s) => {
            let trimmed = fast_trim(s);
            if let Some(g_spec) = world.resolve_global_target_alias(trimmed) {
                return resolve_inner(world, Some(g_spec), ctx, native, None);
            }
            resolve_alias(world, trimmed, ctx, native, Vec::new(), '+')
        }
        Value::Object(map) => {
            let t = map.get("$type").and_then(Value::as_str).unwrap_or("");
            if t == "RPG.GameCore.TargetAlias" || (t.is_empty() && map.contains_key("Alias")) {
                let alias = fast_trim(map.get("Alias").and_then(Value::as_str).unwrap_or(""));
                if let Some(g_spec) = world.resolve_global_target_alias(alias) {
                    return resolve_inner(world, Some(g_spec), ctx, native, None);
                }
                return resolve_alias(world, alias, ctx, native, Vec::new(), '+');
            }
            if matches!(t, "RPG.GameCore.TargetConcat" | "RPG.GameCore.TargetCompute") {
                let op = match (t, map.get("ComputeType").and_then(Value::as_str)) {
                    ("RPG.GameCore.TargetCompute", Some("Minus")) => Combine::Minus,
                    ("RPG.GameCore.TargetCompute", Some("Intersect" | "Intersection")) => Combine::Intersect,
                    _ => Combine::Union,
                };
                let Some(Value::Array(arr)) = map.get("Targets") else { return Ok(Vec::new()) };
                return resolution::combine(world, ctx, native, op, None, arr);
            }
            if t == "RPG.GameCore.TargetFetchParamEntityList" {
                if !ctx.param_skill_targets.is_empty() {
                    return Ok(dedup_preserve(ctx.param_skill_targets.clone()));
                }
                if !ctx.ability_target_ids.is_empty() {
                    return Ok(dedup_preserve(ctx.ability_target_ids.clone()));
                }
                if let Some(pid) = &ctx.param_entity_id {
                    return Ok(vec![pid.clone()]);
                }
                return Ok(Vec::new());
            }
            if t == "RPG.GameCore.TargetFetchCurrentDamageDefender" {
                return Ok(ctx.current_damage_defender.clone().into_iter().collect());
            }
            if t == "RPG.GameCore.TargetFetchElationTimeAllTargets" {
                return Ok(world.elation_time_units().to_vec());
            }
            if t == "RPG.GameCore.TargetFetchUniqueNameEntity" {
                let uname = match map.get("UniqueName") {
                    Some(Value::Object(o)) => o
                        .get("RawString")
                        .or_else(|| o.get("Value"))
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                    Some(Value::String(s)) => s.as_str(),
                    _ => "",
                };
                if uname.is_empty() {
                    return Ok(Vec::new());
                }
                let mut out = Vec::new();
                if let Some(named) = world.named_targets(uname) {
                    for tid in named {
                        if world.get_entity(tid).is_some() {
                            out.push(tid.clone());
                        }
                    }
                }
                if out.is_empty() {
                    for e in world.entities() {
                        if e.unique_name == uname {
                            out.push(e.name.clone());
                        }
                    }
                }
                return Ok(dedup_preserve(out));
            }
            if t == "RPG.GameCore.TargetFetchCaster" || t == "RPG.GameCore.TargetFetchCurrentInsertTurnSource" {
                return Ok(if ctx.caster_id.is_empty() {
                    Vec::new()
                } else {
                    vec![ctx.caster_id.clone()]
                });
            }
            if t == "RPG.GameCore.TargetFetchParamEntityByIndex" {
                let idx = map.get("Index").and_then(Value::as_i64).unwrap_or(0) as usize;
                if idx == 0 {
                    return Ok(ctx.param_entity_id.clone().into_iter().collect());
                }
                if ctx.param_entity_stack.len() >= idx {
                    return Ok(ctx.param_entity_stack[ctx.param_entity_stack.len() - idx]
                        .clone()
                        .into_iter()
                        .collect());
                }
                if idx == 1 {
                    return Ok(ctx.param_entity2_id.clone().into_iter().collect());
                }
                return Ok(Vec::new());
            }
            if t == "RPG.GameCore.TargetFetchPartner" {
                let partner_id = map
                    .get("PartnerID")
                    .or_else(|| map.get("AvatarID"))
                    .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                    .unwrap_or(0) as i32;
                if partner_id <= 0 {
                    return Ok(Vec::new());
                }
                return Ok(dedup_preserve(
                    world
                        .entities()
                        .iter()
                        .filter(|e| !e.is_enemy && e.avatar_id == partner_id)
                        .map(|e| e.name.clone())
                        .collect(),
                ));
            }
            if t == "RPG.GameCore.TargetFetchMonsterByID" {
                let mid = map
                    .get("MonsterID")
                    .map(|v| world.eval_dynamic_num(v, ctx, 0.0).round_ties_even() as i32)
                    .unwrap_or(0);
                if mid <= 0 {
                    return Ok(Vec::new());
                }
                let alive_only = map.get("AliveOnly").and_then(Value::as_bool).unwrap_or(true);
                let vie = viewer_is_enemy(world, ctx);
                return Ok(dedup_preserve(
                    world
                        .entities()
                        .iter()
                        .filter(|e| {
                            e.is_enemy
                                && !e.is_battle_event_entity()
                                && e.monster_id == mid
                                && (!alive_only || (e.is_alive() && !e.is_unselectable_for(vie)))
                        })
                        .map(|e| e.name.clone())
                        .collect(),
                ));
            }
            if t == "RPG.GameCore.TargetQuery" {
                let team_mask = map.get("TeamTypeMask").and_then(Value::as_str).unwrap_or("");
                let mask_bits = resolve_alive_state_mask(map.get("AliveStateMask"), None);
                let want_enemy = if team_mask.is_empty() {
                    None
                } else {
                    Some(team_mask.contains("TeamDark"))
                };
                let allow_unstage = mask_bits.is_some_and(|b| (b & ALIVE_BIT_UN_STAGE) != 0);
                let sort_dying = mask_bits.is_some_and(|b| {
                    (b & (ALIVE_BIT_DEATHRATTLE | ALIVE_BIT_DYING)) != 0
                        && (b & ALIVE_BIT_ALIVE) == 0
                });
                let vie = viewer_is_enemy(world, ctx);
                let mut matched: Vec<(usize, &TargetEntityView)> = world
                    .entities()
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| {
                        if e.is_battle_event_entity() {
                            return false;
                        }
                        if let Some(we) = want_enemy {
                            if e.is_enemy != we {
                                return false;
                            }
                        }
                        let Some(bits) = mask_bits else {
                            return false;
                        };
                        if !e.matches_alive_mask_bits(bits) {
                            return false;
                        }
                        if allow_unstage
                            || (e.alive_state_bit()
                                & (ALIVE_BIT_DEATHRATTLE
                                    | ALIVE_BIT_DYING
                                    | ALIVE_BIT_DIED
                                    | ALIVE_BIT_WILL_BE_DESTROY
                                    | ALIVE_BIT_DESTROYED))
                                != 0
                        {
                            true
                        } else {
                            !e.is_unselectable_for(vie)
                        }
                    })
                    .collect();
                if sort_dying && matched.len() >= 2 {
                    matched.sort_by_key(|(i, e)| (e.spawn_seq, *i));
                }
                return Ok(matched.into_iter().map(|(_, e)| e.name.clone()).collect());
            }
            if t == "RPG.GameCore.TargetFetchRelationGroupMember" {
                let rel = map
                    .get("Relation")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("HPShare");
                let Some(rel_map) = world.relation_group_map(rel) else {
                    return Ok(Vec::new());
                };
                if rel_map.is_empty() {
                    return Ok(Vec::new());
                }
                let anchor = ctx
                    .modifier_owner_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(ctx.caster_id.as_str());
                if anchor.is_empty() {
                    return Ok(Vec::new());
                }
                let main_id = if let Some(mid) = rel_map.get(anchor) {
                    mid.as_str()
                } else if rel_map.values().any(|v| v == anchor) {
                    anchor
                } else {
                    return Ok(Vec::new());
                };
                let mtype = map.get("MemberType").and_then(Value::as_str).unwrap_or("");
                if mtype == "Main" {
                    return Ok(vec![main_id.to_string()]);
                }
                if mtype == "Sub" {
                    let mut subs: Vec<String> = Vec::new();
                    for e in world.entities() {
                        if rel_map.get(&e.name).is_some_and(|mid| mid == main_id) {
                            subs.push(e.name.clone());
                        }
                    }
                    let mut extra: Vec<String> = rel_map
                        .iter()
                        .filter(|(sid, mid)| {
                            mid.as_str() == main_id && !subs.iter().any(|x| x == *sid)
                        })
                        .map(|(sid, _)| sid.clone())
                        .collect();
                    extra.sort();
                    subs.extend(extra);
                    return Ok(subs);
                }
                return Ok(Vec::new());
            }
            if t == "RPG.GameCore.TargetSelector" {
                return resolution::select(world, ctx, native, val);
            }
            if t == "RPG.GameCore.TargetSequence" {
                if let Some(Value::Array(steps)) = map.get("Sequence") {
                    let Some(first) = steps.first() else { return Ok(Vec::new()) };
                    let tail = |next| TargetFrame::Sequence {
                        spec: Arc::new(val.clone()), next, limbo: world.include_limbo(),
                        phase_limbo: world.include_phase_limbo(),
                    };
                    let (next, mut cur) = match resumed {
                        Some(pair) => pair,
                        None => (1, after(resolve_inner(world, Some(first), ctx, native, None), || tail(1))?),
                    };
                    if next == 0 || next > steps.len() {
                        return Err(TargetStop::Error("invalid target sequence offset".into()));
                    }
                    for (i, step) in steps.iter().enumerate().skip(next) {
                        let Some(sm) = step.as_object() else { continue };
                        let st = sm.get("$type").and_then(Value::as_str).unwrap_or("");
                        match st {
                            "RPG.GameCore.TargetFilter" => {
                                if let Some(pred) = sm.get("Predicate") {
                                    if let Some(battle) = native.filter(|_| super::ir::pred_contains_random_chance(Some(pred))) {
                                        cur = after(resolution::filter(battle, ctx, pred, Vec::new(), cur), || tail(i + 1))?;
                                        continue;
                                    }
                                    cur.retain(|tid| {
                                        let sub = ctx.clone_with_param(Some(tid.clone()));
                                        world.eval_filter_predicate(pred, &sub)
                                    });
                                }
                            }
                            "RPG.GameCore.TargetReverse" => cur.reverse(),
                            "RPG.GameCore.TargetMapDynamicEntityParam" => {
                                let dkey = sm
                                    .get("DynamicKey")
                                    .and_then(|v| {
                                        v.as_str().or_else(|| v.get("Value").and_then(Value::as_str))
                                    })
                                    .unwrap_or("");
                                let mut nxt_dp = Vec::new();
                                let mut seen_dp = FxHashSet::default();
                                if !dkey.is_empty() {
                                    for oid in &cur {
                                        if let Some(mapped) = world.dynamic_entity_params(oid, dkey) {
                                            for mid in mapped {
                                                if !mid.is_empty() && seen_dp.insert(mid.clone()) {
                                                    nxt_dp.push(mid.clone());
                                                }
                                            }
                                        }
                                    }
                                }
                                cur = nxt_dp;
                            }
                            "RPG.GameCore.TargetTake" => {
                                let cnt = sm
                                    .get("Count")
                                    .map(|v| world.eval_dynamic_num(v, ctx, 1.0).round_ties_even().max(0.0) as usize)
                                    .unwrap_or(1);
                                cur.truncate(cnt);
                            }
                            "RPG.GameCore.TargetIndex" => {
                                let spec_i = sm.get("IndexValue").or_else(|| sm.get("Index"));
                                let idx = spec_i
                                    .map(|v| world.eval_dynamic_num(v, ctx, 0.0).round_ties_even() as isize)
                                    .unwrap_or(0);
                                if idx >= 0 && (idx as usize) < cur.len() {
                                    cur = vec![cur[idx as usize].clone()];
                                } else {
                                    cur.clear();
                                }
                            }
                            "RPG.GameCore.TargetSortByProperty" | "RPG.GameCore.TargetSortByPropertyRatio" => {
                                let (prop, highest) = if st == "RPG.GameCore.TargetSortByPropertyRatio" {
                                    (
                                        sm.get("PropertyRatioType").and_then(Value::as_str).unwrap_or("HPRatio"),
                                        sm.get("HighestFirst").and_then(Value::as_bool).unwrap_or(false),
                                    )
                                } else {
                                    (
                                        sm.get("PropertyType").and_then(Value::as_str).unwrap_or("CurrentHP"),
                                        sm.get("HighestFirst").and_then(Value::as_bool).unwrap_or(false),
                                    )
                                };
                                if sm.get("AliveOnly").and_then(Value::as_bool).unwrap_or(true) {
                                    cur.retain(|tid| {
                                        world.get_entity(tid).is_some_and(|e| {
                                            !e.vm_limbo_pending
                                                && !e.in_deathrattle_limbo
                                                && (e.current_hp > 0.0 || e.is_infinite_hp)
                                        })
                                    });
                                }
                                cur.sort_by(|a, b| {
                                    let va = world.entity_property(a, prop);
                                    let vb = world.entity_property(b, prop);
                                    if highest {
                                        vb.total_cmp(&va)
                                    } else {
                                        va.total_cmp(&vb)
                                    }
                                });
                            }
                            "RPG.GameCore.TargetSortByFormation" => {
                                let highest = sm
                                    .get("HighestFirst")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false);
                                let all_light = !cur.is_empty()
                                    && cur.iter().all(|tid| {
                                        !world.get_entity(tid).is_some_and(|e| e.is_enemy)
                                    });
                                if all_light {
                                    let av_idx: FxHashMap<&str, usize> = world
                                        .entities()
                                        .iter()
                                        .filter(|e| {
                                            !e.is_enemy
                                                && !e.is_memosprite
                                                && !e.is_battle_event_entity()
                                        })
                                        .enumerate()
                                        .map(|(i, e)| (e.name.as_str(), i))
                                        .collect();
                                    let n_av = av_idx.len();
                                    let light_key = |tid: &str| -> f64 {
                                        let Some(e) = world.get_entity(tid) else {
                                            return 0.0;
                                        };
                                        if let Some(&idx) = av_idx.get(tid) {
                                            return idx as f64;
                                        }
                                        if e.is_memosprite {
                                            let m_idx = e
                                                .master_name
                                                .as_deref()
                                                .and_then(|m| av_idx.get(m).copied())
                                                .unwrap_or_else(|| n_av.saturating_sub(1));
                                            if (m_idx as f64) < (n_av as f64) / 2.0 {
                                                return -1.0 - (n_av.saturating_sub(m_idx) as f64) * 0.01;
                                            }
                                            return (n_av as f64) + (m_idx as f64) * 0.01;
                                        }
                                        (n_av as f64) + 1.0
                                    };
                                    let reverse = !highest;
                                    cur.sort_by(|a, b| {
                                        let ka = light_key(a);
                                        let kb = light_key(b);
                                        if reverse {
                                            kb.total_cmp(&ka)
                                        } else {
                                            ka.total_cmp(&kb)
                                        }
                                    });
                                } else if highest {
                                    cur.reverse();
                                }
                            }
                            "RPG.GameCore.TargetSortByElationPriority" => {
                                cur.sort_by_key(|tid| world.entity_elation_priority(tid));
                            }
                            "RPG.GameCore.TargetSortMonsterRank" => {
                                let highest = sm
                                    .get("HighestFirst")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(true);
                                let rank_score = |rank: &str, is_boss: bool| -> u8 {
                                    match rank {
                                        "Minion" => 1,
                                        "MinionLv2" => 2,
                                        "Elite" => 3,
                                        "LittleBoss" => 4,
                                        "BigBoss" | "Boss" => 5,
                                        _ => {
                                            if is_boss {
                                                4
                                            } else {
                                                2
                                            }
                                        }
                                    }
                                };
                                let max_rank = sm
                                    .get("MaxRank")
                                    .and_then(Value::as_str)
                                    .map(|r| rank_score(r, true));
                                cur.sort_by(|a, b| {
                                    let score_of = |tid: &str| -> u8 {
                                        let raw = world
                                            .get_entity(tid)
                                            .map(|e| rank_score(&e.monster_rank, e.is_boss))
                                            .unwrap_or(0);
                                        if let Some(cap) = max_rank {
                                            raw.min(cap)
                                        } else {
                                            raw
                                        }
                                    };
                                    let va = score_of(a);
                                    let vb = score_of(b);
                                    if highest {
                                        vb.cmp(&va)
                                    } else {
                                        va.cmp(&vb)
                                    }
                                });
                            }
                            "RPG.GameCore.TargetFilterAliveState" => {
                                let mask_bits = resolve_alive_state_mask(
                                    sm.get("Mask").or_else(|| sm.get("AliveStateMask")),
                                    None,
                                );
                                cur.retain(|tid| {
                                    world.get_entity(tid).is_some_and(|e| {
                                        mask_bits
                                            .is_some_and(|bits| e.matches_alive_mask_bits(bits))
                                    })
                                });
                            }
                            "RPG.GameCore.TargetFetchActualOwner" => {
                                cur = dedup_preserve(
                                    cur.iter().map(|tid| actual_owner_of(world, tid)).collect(),
                                );
                            }
                            "RPG.GameCore.TargetMapPartEntity" => {
                                let part_id =
                                    sm.get("PartID").and_then(Value::as_i64).unwrap_or(0) as i32;
                                let mut mapped = Vec::new();
                                for tid in &cur {
                                    if let Some(root) = body_part_root_for_entity(world, tid) {
                                        mapped.extend(resolve_part_entity_from_root(
                                            world, &root, part_id, false,
                                        ));
                                    }
                                }
                                cur = dedup_preserve(mapped);
                            }
                            "RPG.GameCore.TargetMapPartOwnerEntity" => {
                                let mut mapped = Vec::new();
                                for tid in &cur {
                                    if let Some(owner) = world
                                        .get_entity(tid)
                                        .and_then(|e| e.body_part_owner.as_deref())
                                    {
                                        if world
                                            .get_entity(owner)
                                            .is_some_and(TargetEntityView::is_alive_or_limbo)
                                        {
                                            mapped.push(owner.to_string());
                                        }
                                    }
                                }
                                cur = dedup_preserve(mapped);
                            }
                            "RPG.GameCore.TargetShuffle" => {
                                if let Some(battle) = native {
                                    cur = after(resolution::shuffle(battle, ctx, cur, true, None), || tail(i + 1))?;
                                } else if !world.shuffle_targets(ctx, &mut cur) && !ctx.suppress_damage_retarget_oracle {
                                    let dark_cands: Vec<String> = cur
                                        .iter()
                                        .filter(|cid| {
                                            world.get_entity(cid).is_some_and(|e| e.is_enemy)
                                        })
                                        .cloned()
                                        .collect();
                                    if dark_cands.len() >= 2 {
                                        if let Some(picked) =
                                            world.pick_enemy_retarget(&ctx.caster_id, &dark_cands)
                                        {
                                            if let Some(pos) = cur.iter().position(|c| c == &picked)
                                            {
                                                if pos > 0 {
                                                    let v = cur.remove(pos);
                                                    cur.insert(0, v);
                                                }
                                            }
                                        }
                                    } else if dark_cands.is_empty() {
                                        let light_cands: Vec<String> = cur
                                            .iter()
                                            .filter(|cid| {
                                                world.get_entity(cid).is_some_and(|e| !e.is_enemy)
                                            })
                                            .cloned()
                                            .collect();
                                        if light_cands.len() >= 2 {
                                            if let Some(picked) = world
                                                .pick_ally_retarget(&ctx.caster_id, &light_cands)
                                            {
                                                if let Some(pos) =
                                                    cur.iter().position(|c| c == &picked)
                                                {
                                                    if pos > 0 {
                                                        let v = cur.remove(pos);
                                                        cur.insert(0, v);
                                                    }
                                                }
                                            }
                                        }
                                    }
                                } else if !ctx.retarget_want_mods.is_empty() {
                                    let dark_cands: Vec<String> = cur
                                        .iter()
                                        .filter(|cid| {
                                            world.get_entity(cid).is_some_and(|e| e.is_enemy)
                                        })
                                        .cloned()
                                        .collect();
                                    if dark_cands.len() >= 2 {
                                        if let Some(picked) = world.pick_mod_add_retarget(
                                            &ctx.caster_id,
                                            &dark_cands,
                                            &ctx.retarget_want_mods,
                                        ) {
                                            if let Some(pos) = cur.iter().position(|c| c == &picked)
                                            {
                                                if pos > 0 {
                                                    let v = cur.remove(pos);
                                                    cur.insert(0, v);
                                                }
                                            }
                                        }
                                    } else if dark_cands.is_empty() {
                                        let light_cands: Vec<String> = cur
                                            .iter()
                                            .filter(|cid| {
                                                world.get_entity(cid).is_some_and(|e| !e.is_enemy)
                                            })
                                            .cloned()
                                            .collect();
                                        if light_cands.len() >= 2 {
                                            if let Some(picked) = world.pick_mod_add_retarget(
                                                &ctx.caster_id,
                                                &light_cands,
                                                &ctx.retarget_want_mods,
                                            ) {
                                                if let Some(pos) =
                                                    cur.iter().position(|c| c == &picked)
                                                {
                                                    if pos > 0 {
                                                        let v = cur.remove(pos);
                                                        cur.insert(0, v);
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            "RPG.GameCore.TargetFetchRelationGroupMember" => {
                                let rel = sm
                                    .get("Relation")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or("HPShare");
                                let mtype = sm
                                    .get("MemberType")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or("Sub");
                                let mut nxt = Vec::new();
                                if let Some(rel_map) = world.relation_group_map(rel) {
                                    for tid in &cur {
                                        if mtype == "Main" {
                                            if let Some(mid) = rel_map.get(tid) {
                                                nxt.push(mid.clone());
                                            }
                                        } else {
                                            for e in world.entities() {
                                                if rel_map.get(&e.name).is_some_and(|mid| mid == tid) {
                                                    nxt.push(e.name.clone());
                                                }
                                            }
                                            let mut extra: Vec<String> = rel_map
                                                .iter()
                                                .filter(|(sid, mid)| {
                                                    mid.as_str() == tid.as_str()
                                                        && !nxt.iter().any(|x| x == *sid)
                                                })
                                                .map(|(sid, _)| sid.clone())
                                                .collect();
                                            extra.sort();
                                            nxt.extend(extra);
                                        }
                                    }
                                }
                                cur = dedup_preserve(nxt);
                            }
                            "RPG.GameCore.TargetMapTeamFormation" => {}
                            "RPG.GameCore.TargetMapAllTeamMember" => {
                                let mut nxt = Vec::new();
                                for tid in &cur {
                                    let want_enemy = if tid == "__LIGHT_TEAM__" {
                                        Some(false)
                                    } else if tid == "__DARK_TEAM__" {
                                        Some(true)
                                    } else if tid == "__LEVEL__" {
                                        None
                                    } else {
                                        world.get_entity(tid).map(|e| e.is_enemy)
                                    };
                                    if let Some(we) = want_enemy {
                                        for e in world.entities() {
                                            if !e.is_battle_event_entity() && e.is_enemy == we {
                                                nxt.push(e.name.clone());
                                            }
                                        }
                                    }
                                }
                                cur = dedup_preserve(nxt);
                            }
                            "RPG.GameCore.TargetSortByModifierValue" => {
                                let mod_name = match step.get("ModifierName") {
                                    Some(Value::String(s)) => s.as_str(),
                                    Some(Value::Object(o)) => {
                                        o.get("Value").and_then(Value::as_str).unwrap_or("")
                                    }
                                    _ => "",
                                };
                                let value_type = step
                                    .get("ValueType")
                                    .and_then(Value::as_str)
                                    .unwrap_or("Layer");
                                let highest_first = step
                                    .get("HighestFirst")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(true);
                                cur.sort_by(|a, b| {
                                    let va = world.modifier_value_for_entity(a, mod_name, value_type);
                                    let vb = world.modifier_value_for_entity(b, mod_name, value_type);
                                    let ord = va
                                        .partial_cmp(&vb)
                                        .unwrap_or(std::cmp::Ordering::Equal);
                                    if highest_first { ord.reverse() } else { ord }
                                });
                            }
                            "RPG.GameCore.TargetSortByModifierStatusCount" => {
                                let status_type = sm
                                    .get("BuffStatus")
                                    .and_then(Value::as_str)
                                    .unwrap_or("Debuff");
                                let highest_first = sm
                                    .get("HighestFirst")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(true);
                                cur.sort_by(|a, b| {
                                    let ca = world.modifier_status_count(a, status_type);
                                    let cb = world.modifier_status_count(b, status_type);
                                    let ord = ca.cmp(&cb);
                                    if highest_first { ord.reverse() } else { ord }
                                });
                            }
                            "RPG.GameCore.TargetMapSkillPointEntity" => {
                                if !cur.is_empty() {
                                    cur = world
                                        .current_turn_skill_targets()
                                        .first()
                                        .or_else(|| ctx.skill_target_ids.first())
                                        .or_else(|| ctx.attack_target_ids.first())
                                        .or_else(|| ctx.ability_target_ids.first())
                                        .cloned()
                                        .into_iter()
                                        .collect();
                                }
                            }
                            "RPG.GameCore.TargetMapActionBarAdjoinEntityList" => {
                                let contains_src = step
                                    .get("ContainsSource")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false);
                                let parse_cnt = |k: &str, def: usize| -> usize {
                                    match step.get(k) {
                                        Some(Value::Object(o)) => o
                                            .get("FixedValue")
                                            .and_then(|fv| fv.get("Value"))
                                            .and_then(Value::as_f64)
                                            .map(|v| v.max(0.0).round() as usize)
                                            .unwrap_or(def),
                                        Some(Value::Number(n)) => {
                                            n.as_f64().map(|v| v.max(0.0).round() as usize).unwrap_or(def)
                                        }
                                        _ => def,
                                    }
                                };
                                let less_max = parse_cnt("LessMaxCount", 1);
                                let greater_max = parse_cnt("GreaterMaxCount", 1);
                                let mut bar: Vec<&TargetEntityView> = world
                                    .entities()
                                    .iter()
                                    .filter(|e| {
                                        e.is_alive()
                                            && !e.is_departed
                                            && e.speed > 0.0
                                            && e.remaining_av < 1e11
                                    })
                                    .collect();
                                bar.sort_by(|a, b| {
                                    a.remaining_av
                                        .partial_cmp(&b.remaining_av)
                                        .unwrap_or(std::cmp::Ordering::Equal)
                                        .then_with(|| a.spawn_seq.cmp(&b.spawn_seq))
                                });
                                let mut nxt = Vec::new();
                                for tid in &cur {
                                    let Some(pos) = bar.iter().position(|e| e.name == *tid) else {
                                        continue;
                                    };
                                    let lo = pos.saturating_sub(less_max);
                                    for item in &bar[lo..pos] {
                                        nxt.push(item.name.clone());
                                    }
                                    if contains_src {
                                        nxt.push(bar[pos].name.clone());
                                    }
                                    let hi = (pos + 1 + greater_max).min(bar.len());
                                    for item in &bar[(pos + 1)..hi] {
                                        nxt.push(item.name.clone());
                                    }
                                }
                                cur = dedup_preserve(nxt);
                            }
                            "RPG.GameCore.TargetMapAttackTargetList" => {
                                let fallback = if !ctx.skill_target_ids.is_empty() {
                                    &ctx.skill_target_ids
                                } else if !ctx.param_skill_targets.is_empty() {
                                    &ctx.param_skill_targets
                                } else {
                                    &ctx.ability_target_ids
                                };
                                let mut nxt = Vec::new();
                                for tid in &cur {
                                    if !ctx.attack_target_ids.is_empty()
                                        && (ctx.caster_id.is_empty() || ctx.caster_id == *tid)
                                    {
                                        nxt.extend(ctx.attack_target_ids.iter().cloned());
                                    } else {
                                        nxt.extend(fallback.iter().cloned());
                                    }
                                }
                                cur = dedup_preserve(nxt);
                            }
                            "RPG.GameCore.TargetFilterTargetType" => {
                                cur = after(resolution::filter_types(world, ctx, native, cur,
                                    sm.get("ExcludeTargetType"), sm.get("IncludeTargetType")), || tail(i + 1))?;
                            }
                            "RPG.GameCore.TargetSortByActionOrder" => {
                                cur.sort_by(|a, b| {
                                    let ea = world.get_entity(a);
                                    let eb = world.get_entity(b);
                                    let ava = ea
                                        .filter(|e| e.speed > 0.0)
                                        .map(|e| e.remaining_av)
                                        .unwrap_or(f64::INFINITY);
                                    let avb = eb
                                        .filter(|e| e.speed > 0.0)
                                        .map(|e| e.remaining_av)
                                        .unwrap_or(f64::INFINITY);
                                    ava.partial_cmp(&avb)
                                        .unwrap_or(std::cmp::Ordering::Equal)
                                        .then_with(|| {
                                            ea.map_or(usize::MAX, |e| e.spawn_seq)
                                                .cmp(&eb.map_or(usize::MAX, |e| e.spawn_seq))
                                        })
                                });
                            }
                            "RPG.GameCore.TargetSortByAITag" => {
                                let key = sm
                                    .get("AITagKey")
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                let key_hash = crate::expr::dotnet_hash(key);
                                let highest_first = sm
                                    .get("HighestFirst")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(true);
                                let max_clamp = sm
                                    .get("MaxClamp")
                                    .map(|v| world.eval_dynamic_num(v, ctx, f64::INFINITY));
                                cur.sort_by(|a, b| {
                                    let mut va = world.entity_dynamic_value(a, key_hash);
                                    let mut vb = world.entity_dynamic_value(b, key_hash);
                                    if let Some(mc) = max_clamp {
                                        va = va.min(mc);
                                        vb = vb.min(mc);
                                    }
                                    let ord = va
                                        .partial_cmp(&vb)
                                        .unwrap_or(std::cmp::Ordering::Equal);
                                    if highest_first { ord.reverse() } else { ord }
                                });
                            }
                            "RPG.GameCore.TargetSortByWeaknessMatch" => {
                                let match_first = sm
                                    .get("MatchFirst")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(true);
                                let defenders = after(resolve_inner(world, sm.get("Defenders"), ctx, native, None), ||
                                    TargetFrame::Weakness { cur: cur.clone(), match_first })
                                    .map_err(|e| e.then(|| tail(i + 1)))?;
                                resolution::sort_weakness(world, &mut cur, &defenders, match_first);
                            }
                            "RPG.GameCore.TargetSortSequence" => {
                                if let Some(Value::Array(sort_steps)) = sm.get("SortSequence") {
                                    cur = after(resolution::sort_sequence(world, ctx, native, cur, sort_steps, Vec::new()), || tail(i + 1))?;
                                }
                            }
                            "RPG.GameCore.TargetFetchUnstageTarget" => {
                                let mut found: Vec<String> = cur
                                    .iter()
                                    .filter(|tid| {
                                        world
                                            .get_entity(tid)
                                            .map(|e| e.is_departed)
                                            .unwrap_or(false)
                                    })
                                    .cloned()
                                    .collect();
                                if found.is_empty() {
                                    let alias0 = steps[0]
                                        .get("Alias")
                                        .and_then(Value::as_str)
                                        .unwrap_or("");
                                    let want_enemy = if alias0.contains("LightTeam")
                                        || alias0.contains("AllTeamMember")
                                    {
                                        Some(false)
                                    } else if alias0.contains("DarkTeam")
                                        || alias0.contains("AllEnemy")
                                    {
                                        Some(true)
                                    } else {
                                        None
                                    };
                                    for e in world.entities() {
                                        if e.is_departed
                                            && !e.is_battle_event_entity()
                                            && want_enemy.is_none_or(|we| e.is_enemy == we)
                                        {
                                            found.push(e.name.clone());
                                        }
                                    }
                                }
                                cur = dedup_preserve(found);
                            }
                            "RPG.GameCore.TargetMapSkillTarget" => {
                                let primary = if !ctx.skill_target_ids.is_empty() {
                                    vec![ctx.skill_target_ids[0].clone()]
                                } else if !ctx.param_skill_targets.is_empty() {
                                    vec![ctx.param_skill_targets[0].clone()]
                                } else if !ctx.ability_target_ids.is_empty() {
                                    vec![ctx.ability_target_ids[0].clone()]
                                } else {
                                    Vec::new()
                                };
                                cur = primary;
                            }
                            "RPG.GameCore.TargetMapSkillSubTarget" => {
                                let src = if !ctx.skill_target_ids.is_empty() {
                                    &ctx.skill_target_ids
                                } else if !ctx.param_skill_targets.is_empty() {
                                    &ctx.param_skill_targets
                                } else {
                                    &ctx.ability_target_ids
                                };
                                cur = if src.len() > 1 {
                                    src[1..].to_vec()
                                } else {
                                    Vec::new()
                                };
                            }
                            _ => {
                                cur = after(resolve_inner(world, Some(step), ctx, native, None), || tail(i + 1))?;
                            }
                        }
                    }
                    if cur.is_empty() && !world.include_limbo() {
                        let has_added_or_alive = steps[1..].iter().any(|st| {
                            st.as_object().is_some_and(|sm| {
                                sm.get("$type").and_then(Value::as_str)
                                    == Some("RPG.GameCore.TargetFilter")
                                    && sm
                                        .get("Predicate")
                                        .and_then(Value::as_object)
                                        .and_then(|pm| pm.get("AddedOrAlive"))
                                        .and_then(Value::as_bool)
                                        .unwrap_or(false)
                            })
                        });
                        if has_added_or_alive {
                            let limbo_world = LimboOverrideWorld(world, true, world.include_phase_limbo());
                            return resolve_inner(&limbo_world, spec, ctx, native, None);
                        }
                    }
                    if cur.is_empty() && !world.include_phase_limbo() {
                        let starts_with_battle_all = steps
                            .first()
                            .and_then(Value::as_object)
                            .is_some_and(|sm| {
                                sm.get("$type").and_then(Value::as_str)
                                    == Some("RPG.GameCore.TargetAlias")
                                    && sm.get("Alias").and_then(Value::as_str)
                                        == Some("BattleAllEntity")
                            });
                        let has_monster_id_filter = starts_with_battle_all
                            && steps[1..].iter().any(|st| {
                                st.as_object().is_some_and(|sm| {
                                    sm.get("$type").and_then(Value::as_str)
                                        == Some("RPG.GameCore.TargetFilter")
                                        && matches!(
                                            sm.get("Predicate")
                                                .and_then(Value::as_object)
                                                .and_then(|pm| pm.get("$type"))
                                                .and_then(Value::as_str),
                                            Some(
                                                "RPG.GameCore.ByCompareMonsterUniqueID"
                                                    | "RPG.GameCore.ByCompareMonsterID"
                                            )
                                        )
                                })
                            });
                        if has_monster_id_filter {
                            let phase_world =
                                LimboOverrideWorld(world, world.include_limbo(), true);
                            return resolve_inner(&phase_world, spec, ctx, native, None);
                        }
                    }
                    return Ok(cur);
                }
                if let Some(Value::Array(arr)) = map.get("Targets") {
                    return resolution::combine(world, ctx, native, Combine::First, None, arr);
                }
                return Ok(Vec::new());
            }
            if let Some(alias) = map.get("Alias").and_then(Value::as_str) {
                return resolve_alias(world, alias, ctx, native, Vec::new(), '+');
            }
            Ok(Vec::new())
        }
        _ => Ok(Vec::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockWorld {
        entities: Vec<TargetEntityView>,
        has_mods: Vec<String>,
    }

    impl TargetWorld for MockWorld {
        fn entities(&self) -> &[TargetEntityView] {
            &self.entities
        }
        fn has_any_modifier(&self, entity_id: &str) -> bool {
            self.has_mods.iter().any(|id| id == entity_id)
        }
    }

    fn mk_ent(name: &str, is_enemy: bool, hp: f64, is_memo: bool, master: Option<&str>) -> TargetEntityView {
        TargetEntityView {
            name: name.to_string(),
            is_enemy,
            is_memosprite: is_memo,
            current_hp: hp,
            max_hp: 1000.0,
            master_name: master.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn test_compound_alias_and_suffixes() {
        let w = MockWorld {
            entities: vec![
                mk_ent("A", false, 800.0, false, None),
                mk_ent("B", false, 400.0, false, None),
                mk_ent("MemoA", false, 500.0, true, Some("A")),
                mk_ent("E1", true, 900.0, false, None),
                mk_ent("E2", true, 300.0, false, None),
            ],
            has_mods: Vec::new(),
        };
        let mut ctx = ExecutionContext::new("A", "Ab");
        ctx.ability_target_ids = vec!["E1".to_string()];

        assert_eq!(
            resolve_target_alias(&w, "AllLightTeam - Caster", &ctx),
            vec!["B".to_string(), "MemoA".to_string()]
        );
        assert_eq!(
            resolve_target_alias(&w, "AllLightTeam.RemoveServant.SortByHP.SelectFirst", &ctx),
            vec!["B".to_string()]
        );
        assert_eq!(
            resolve_target_alias(&w, "Caster.GetServant + AbilityTargetAdjoinEntity", &ctx),
            vec!["MemoA".to_string(), "E2".to_string()]
        );
    }

    #[test]
    fn test_battle_all_entity_get_alive_or_limbo_includes_phase_limbo_enemy() {
        let mut boss = mk_ent("Boss", true, 1.0, false, None);
        boss.vm_limbo_pending = true;
        let w = MockWorld {
            entities: vec![mk_ent("A", false, 800.0, false, None), boss],
            has_mods: vec!["Boss".to_string()],
        };
        let ctx = ExecutionContext::new("Boss", "Monster_ChangePhase");

        assert_eq!(
            resolve_target_alias(&w, "BattleAllEntity", &ctx),
            vec!["A".to_string()]
        );
        assert_eq!(
            resolve_target_alias(&w, "BattleAllEntity.GetAliveOrLimbo", &ctx),
            vec!["A".to_string(), "Boss".to_string()]
        );
    }

    #[test]
    fn test_parenthesized_alias_with_battle_event_and_modifiers() {
        let mut a = mk_ent("A", false, 800.0, false, None);
        a.speed = 100.0;
        a.remaining_av = 50.0;
        a.spawn_seq = 1;
        let mut b = mk_ent("B", false, 700.0, false, None);
        b.speed = 120.0;
        b.remaining_av = 20.0;
        b.spawn_seq = 2;
        let mut c = mk_ent("C", false, 600.0, false, None);
        c.speed = 110.0;
        c.remaining_av = 30.0;
        c.spawn_seq = 3;
        c.vm_limbo_pending = true;
        let mut be_a = mk_ent("BE_A", false, 1.0, false, Some("A"));
        be_a.is_battle_event = true;
        be_a.summoner_name = Some("A".to_string());
        let mut be_b = mk_ent("BE_B", false, 1.0, false, Some("B"));
        be_b.is_battle_event = true;
        be_b.summoner_name = Some("B".to_string());

        let w = MockWorld {
            entities: vec![a, b, c, be_a, be_b],
            has_mods: Vec::new(),
        };
        let mut ctx = ExecutionContext::new("A", "Ab");
        ctx.ability_target_ids = vec!["B".to_string()];

        assert_eq!(
            resolve_target_alias(&w, "(AllLightTeam - Caster).WithBattleEvent", &ctx),
            vec!["B".to_string(), "BE_B".to_string()]
        );
        assert_eq!(
            resolve_target_alias(&w, "(Caster + AllLightTeam).SortByActionOrder", &ctx),
            vec!["B".to_string(), "A".to_string()]
        );
        assert_eq!(
            resolve_target_alias(&w, "(AllLightTeam -Caster).GetAliveOrLimbo", &ctx),
            vec!["B".to_string()]
        );
    }

    #[test]
    fn test_target_sequence_monster_unique_id_finds_phase_limbo_boss() {
        struct FilterMockWorld {
            entities: Vec<TargetEntityView>,
            has_mods: Vec<String>,
            match_name: String,
        }
        impl TargetWorld for FilterMockWorld {
            fn entities(&self) -> &[TargetEntityView] {
                &self.entities
            }
            fn has_any_modifier(&self, entity_id: &str) -> bool {
                self.has_mods.iter().any(|id| id == entity_id)
            }
            fn eval_filter_predicate(&self, _pred: &Value, ctx: &ExecutionContext) -> bool {
                ctx.param_entity_id.as_deref() == Some(self.match_name.as_str())
            }
        }

        let mut boss = mk_ent("Boss", true, 0.0, false, None);
        boss.vm_limbo_pending = true;
        let dead_add = mk_ent("DeadAdd", true, 0.0, false, None);

        let seq_spec = serde_json::json!({
            "$type": "RPG.GameCore.TargetSequence",
            "Sequence": [
                { "$type": "RPG.GameCore.TargetAlias", "Alias": "BattleAllEntity" },
                {
                    "$type": "RPG.GameCore.TargetFilter",
                    "Predicate": {
                        "$type": "RPG.GameCore.ByCompareMonsterUniqueID",
                        "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity" },
                        "TargetMonsterUniqueID": { "IsDynamic": false, "FixedValue": { "Value": 403501 } }
                    }
                }
            ]
        });
        let ctx = ExecutionContext::new("Part", "Ab");

        let w_boss = FilterMockWorld {
            entities: vec![boss.clone(), dead_add.clone()],
            has_mods: vec!["Boss".to_string(), "DeadAdd".to_string()],
            match_name: "Boss".to_string(),
        };
        assert_eq!(
            resolve_target_type(&w_boss, Some(&seq_spec), &ctx),
            vec!["Boss".to_string()]
        );

        let w_dead = FilterMockWorld {
            entities: vec![boss, dead_add],
            has_mods: vec!["Boss".to_string(), "DeadAdd".to_string()],
            match_name: "DeadAdd".to_string(),
        };
        assert!(resolve_target_type(&w_dead, Some(&seq_spec), &ctx).is_empty());
    }

    #[test]
    fn test_all_enemy_include_limbo_includes_phase_limbo_pending_enemy() {
        struct LimboFlagWorld {
            entities: Vec<TargetEntityView>,
            has_mods: Vec<String>,
            limbo: bool,
        }
        impl TargetWorld for LimboFlagWorld {
            fn entities(&self) -> &[TargetEntityView] {
                &self.entities
            }
            fn has_any_modifier(&self, entity_id: &str) -> bool {
                self.has_mods.iter().any(|id| id == entity_id)
            }
            fn include_limbo(&self) -> bool {
                self.limbo
            }
        }

        let mut boss = mk_ent("Boss", true, 0.0, false, None);
        boss.vm_limbo_pending = true;
        let ctx = ExecutionContext::new("Hero", "Bounce");

        let w_no_limbo = LimboFlagWorld {
            entities: vec![mk_ent("Hero", false, 1000.0, false, None), boss.clone()],
            has_mods: vec!["Boss".to_string()],
            limbo: false,
        };
        assert!(resolve_target_alias(&w_no_limbo, "AllEnemy", &ctx).is_empty());

        let w_limbo = LimboFlagWorld {
            entities: vec![mk_ent("Hero", false, 1000.0, false, None), boss],
            has_mods: vec!["Boss".to_string()],
            limbo: true,
        };
        assert_eq!(
            resolve_target_alias(&w_limbo, "AllEnemy", &ctx),
            vec!["Boss".to_string()]
        );
    }

    #[test]
    fn test_all_unselectable_with_all_teammate() {
        let mut boss = mk_ent("Boss", true, 1000.0, false, None);
        boss.is_unselectable = false;
        let part_sel = mk_ent("PartSel", true, 500.0, false, None);
        let mut part_unsel = mk_ent("PartUnsel", true, 500.0, false, None);
        part_unsel.is_unselectable = true;
        let hero = mk_ent("Hero", false, 1000.0, false, None);
        let w = MockWorld {
            entities: vec![hero, boss, part_sel, part_unsel],
            has_mods: Vec::new(),
        };
        let ctx = ExecutionContext::new("Boss", "PhaseTransition");
        assert_eq!(
            resolve_target_alias(&w, "AllUnselectableWithAllTeammate", &ctx),
            vec!["PartSel".to_string(), "PartUnsel".to_string()]
        );
    }

    #[test]
    fn test_all_unselectable_and_team_unselectable_aliases() {
        let hero_sel = mk_ent("HeroSel", false, 1000.0, false, None);
        let mut hero_departed = mk_ent("HeroDep", false, 1000.0, false, None);
        hero_departed.is_departed = true;
        let mut hero_dead_unsel = mk_ent("HeroDeadUnsel", false, 0.0, false, None);
        hero_dead_unsel.is_unselectable = true;
        let mut battle_event = mk_ent("BattleEvent_1", false, 1000.0, false, None);
        battle_event.is_battle_event = true;
        battle_event.is_countdown = true;
        battle_event.is_unselectable = true;

        let mut castorice = mk_ent("UID_1407", false, 1000.0, false, None);
        castorice.avatar_id = 1407;
        let mut dragon = mk_ent("UID_11407", false, 1000.0, true, Some("UID_1407"));
        dragon.avatar_id = 11407;
        dragon.is_unselectable = true;

        let mut boss_off = mk_ent("Feixiao", true, 5000.0, false, None);
        boss_off.is_unselectable = true;
        boss_off.not_in_formation = true;
        boss_off.spawn_seq = 1;
        let mut part_unsel = mk_ent("FeixiaoPart", true, 3000.0, false, None);
        part_unsel.is_unselectable = true;
        part_unsel.spawn_seq = 2;
        let mut limb_sel = mk_ent("FeixiaoLimb", true, 2000.0, false, None);
        limb_sel.spawn_seq = 3;
        let mut enemy_team_unsel = mk_ent("EnemyLightHidden", true, 2000.0, false, None);
        enemy_team_unsel.unselectable_by_teams = vec!["TeamLight".to_string()];
        enemy_team_unsel.spawn_seq = 4;
        let mut enemy_dead_unsel = mk_ent("EnemyDeadUnsel", true, 0.0, false, None);
        enemy_dead_unsel.is_unselectable = true;
        enemy_dead_unsel.spawn_seq = 5;
        let mut enemy_removed = mk_ent("EnemyRemoved", true, 1000.0, false, None);
        enemy_removed.is_unselectable = true;
        enemy_removed.removed_from_battle = true;
        enemy_removed.spawn_seq = 6;

        struct ModFilterWorld {
            entities: Vec<TargetEntityView>,
            has_mods: Vec<String>,
        }
        impl TargetWorld for ModFilterWorld {
            fn entities(&self) -> &[TargetEntityView] {
                &self.entities
            }
            fn has_any_modifier(&self, entity_id: &str) -> bool {
                self.has_mods.iter().any(|id| id == entity_id)
            }
            fn eval_filter_predicate(&self, _pred: &Value, ctx: &ExecutionContext) -> bool {
                ctx.param_entity_id
                    .as_deref()
                    .is_some_and(|pid| self.has_mods.iter().any(|id| id == pid))
            }
        }

        let w = ModFilterWorld {
            entities: vec![
                hero_sel,
                hero_departed,
                hero_dead_unsel,
                battle_event,
                castorice,
                dragon,
                boss_off,
                part_unsel,
                limb_sel,
                enemy_team_unsel,
                enemy_dead_unsel,
                enemy_removed,
            ],
            has_mods: vec!["FeixiaoPart".to_string()],
        };

        let enemy_ctx = ExecutionContext::new("Feixiao", "Monster_W2_Feixiao_00_IF");
        let light_ctx = ExecutionContext::new("HeroSel", "Avatar_Ability");

        // Dark unselectable: includes living unselectable & off-formation living enemies,
        // excludes selectable, dead, removed, and battle events; respects viewer team.
        assert_eq!(
            resolve_target_alias(&w, "AllDarkTeamUnselectable", &enemy_ctx),
            vec!["Feixiao".to_string(), "FeixiaoPart".to_string()]
        );
        assert_eq!(
            resolve_target_alias(&w, "AllDarkTeamUnselectable", &light_ctx),
            vec![
                "Feixiao".to_string(),
                "FeixiaoPart".to_string(),
                "EnemyLightHidden".to_string(),
            ]
        );
        // Disjoint partition: AllDarkTeam + AllDarkTeamUnselectable == AllDarkTeamWithAllDarkTeamUnselectable
        assert_eq!(
            resolve_target_alias(&w, "AllDarkTeam + AllDarkTeamUnselectable", &light_ctx),
            vec![
                "FeixiaoLimb".to_string(),
                "Feixiao".to_string(),
                "FeixiaoPart".to_string(),
                "EnemyLightHidden".to_string(),
            ]
        );

        // Light unselectable: includes departed & unselectable living allies, excludes dead & battle events.
        assert_eq!(
            resolve_target_alias(&w, "AllLightTeamUnselectable", &light_ctx),
            vec!["HeroDep".to_string(), "UID_11407".to_string()]
        );

        // AllUnselectable spans both teams (used by FeixiaoPart_00_Self & Equipment aura cleanup).
        assert_eq!(
            resolve_target_alias(&w, "AllUnselectable", &enemy_ctx),
            vec![
                "HeroDep".to_string(),
                "UID_11407".to_string(),
                "Feixiao".to_string(),
                "FeixiaoPart".to_string(),
            ]
        );
        assert_eq!(
            resolve_target_alias(&w, "AllUnselectable", &light_ctx),
            vec![
                "HeroDep".to_string(),
                "UID_11407".to_string(),
                "Feixiao".to_string(),
                "FeixiaoPart".to_string(),
                "EnemyLightHidden".to_string(),
            ]
        );

        // Exact FeixiaoPart_00_IF / FeixiaoPart_00_Self filter patterns:
        let feixiao_part_if = serde_json::json!({
            "$type": "RPG.GameCore.TargetSequence",
            "Sequence": [
                {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeamUnselectable"},
                {"$type": "RPG.GameCore.TargetFilter", "Predicate": {
                    "$type": "RPG.GameCore.ByIsContainModifier",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                    "ModifierName": {"Value": "Monster_W2_FeixiaoPart_00_Unselectable"}
                }}
            ]
        });
        assert_eq!(
            resolve_target_type(&w, Some(&feixiao_part_if), &enemy_ctx),
            vec!["FeixiaoPart".to_string()]
        );
        let feixiao_part_self = serde_json::json!({
            "$type": "RPG.GameCore.TargetSequence",
            "Sequence": [
                {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllUnselectable"},
                {"$type": "RPG.GameCore.TargetFilter", "Predicate": {
                    "$type": "RPG.GameCore.ByIsContainModifier",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                    "ModifierName": {"Value": "Monster_W2_FeixiaoPart_00_Unselectable"}
                }}
            ]
        });
        assert_eq!(
            resolve_target_type(&w, Some(&feixiao_part_self), &enemy_ctx),
            vec!["FeixiaoPart".to_string()]
        );

        // Team-member with unselectable respects caster team (both light & dark).
        assert_eq!(
            resolve_target_alias(&w, "AllUnselectableWithAllTeamMember", &enemy_ctx),
            vec![
                "Feixiao".to_string(),
                "FeixiaoPart".to_string(),
                "FeixiaoLimb".to_string(),
                "EnemyLightHidden".to_string(),
            ]
        );
        assert_eq!(
            resolve_target_alias(&w, "AllTeamMemberWithUnselectable", &enemy_ctx),
            vec![
                "Feixiao".to_string(),
                "FeixiaoPart".to_string(),
                "FeixiaoLimb".to_string(),
                "EnemyLightHidden".to_string(),
            ]
        );
        assert_eq!(
            resolve_target_alias(&w, "AllUnselectableWithAllTeamMember", &light_ctx),
            vec![
                "HeroSel".to_string(),
                "HeroDep".to_string(),
                "UID_1407".to_string(),
                "UID_11407".to_string(),
            ]
        );

        // Both-teams union with unselectable & CasterWith* variants & Castorice servant filter.
        assert_eq!(
            resolve_target_alias(&w, "AllLightTeamWithAllDarkTeam", &light_ctx),
            vec![
                "HeroSel".to_string(),
                "UID_1407".to_string(),
                "FeixiaoLimb".to_string(),
            ]
        );
        assert_eq!(
            resolve_target_alias(
                &w,
                "AllLightTeamWithAllDarkTeamWithAllUnSelectable",
                &light_ctx
            ),
            vec![
                "HeroSel".to_string(),
                "HeroDep".to_string(),
                "UID_1407".to_string(),
                "UID_11407".to_string(),
                "Feixiao".to_string(),
                "FeixiaoPart".to_string(),
                "FeixiaoLimb".to_string(),
                "EnemyLightHidden".to_string(),
            ]
        );
        assert_eq!(
            resolve_target_alias(&w, "CasterWithAllEnemy", &light_ctx),
            vec!["HeroSel".to_string(), "FeixiaoLimb".to_string()]
        );
        assert_eq!(
            resolve_target_alias(&w, "CasterWithAllEnemyWithAllUnselectable", &light_ctx),
            vec![
                "HeroSel".to_string(),
                "Feixiao".to_string(),
                "FeixiaoPart".to_string(),
                "FeixiaoLimb".to_string(),
                "EnemyLightHidden".to_string(),
            ]
        );
        assert_eq!(
            resolve_target_alias(
                &w,
                "CasterWithAllLightTeamWithAllLightTeamUnselectable",
                &enemy_ctx
            ),
            vec![
                "Feixiao".to_string(),
                "HeroSel".to_string(),
                "HeroDep".to_string(),
                "UID_1407".to_string(),
                "UID_11407".to_string(),
            ]
        );
        assert_eq!(
            resolve_target_alias(&w, "AllLightTeamWithoutCastoriceServant", &light_ctx),
            vec!["HeroSel".to_string(), "UID_1407".to_string()]
        );
        assert_eq!(
            resolve_target_alias(
                &w,
                "AllLightTeamWithUnselectableWithoutCastoriceServant",
                &light_ctx
            ),
            vec![
                "HeroSel".to_string(),
                "HeroDep".to_string(),
                "UID_1407".to_string(),
            ]
        );
    }

    #[test]
    fn test_part_entity_aliases_and_target_map_part_steps() {
        let hero = mk_ent("Hero", false, 1000.0, false, None);
        let mut core = mk_ent("AML_Core", true, 5000.0, false, None);
        core.is_unselectable = true;
        core.spawn_seq = 1;

        let mut dead_p1 = mk_ent("R_Hand_1", true, 0.0, false, Some("AML_Core"));
        dead_p1.is_body_part = true;
        dead_p1.body_part_owner = Some("AML_Core".to_string());
        dead_p1.body_part_identify_type = Some(1);
        dead_p1.spawn_seq = 2;

        let mut live_p1 = mk_ent("R_Hand_2", true, 1500.0, false, Some("AML_Core"));
        live_p1.is_body_part = true;
        live_p1.body_part_owner = Some("AML_Core".to_string());
        live_p1.body_part_identify_type = Some(1);
        live_p1.spawn_seq = 5;

        let mut live_p2 = mk_ent("Middle_1", true, 2000.0, false, Some("AML_Core"));
        live_p2.is_body_part = true;
        live_p2.body_part_owner = Some("AML_Core".to_string());
        live_p2.body_part_identify_type = Some(2);
        live_p2.is_unselectable = true;
        live_p2.spawn_seq = 3;

        let mut limbo_p3 = mk_ent("L_Hand_1", true, 0.0, false, Some("AML_Core"));
        limbo_p3.is_body_part = true;
        limbo_p3.body_part_owner = Some("AML_Core".to_string());
        limbo_p3.body_part_identify_type = Some(3);
        limbo_p3.vm_limbo_pending = true;
        limbo_p3.spawn_seq = 4;

        let w = MockWorld {
            entities: vec![hero, core, dead_p1, live_p1, live_p2, limbo_p3],
            has_mods: Vec::new(),
        };

        // Part2 AI queries PartEntity0 (unselectable core), PartEntity1 (newest live),
        // PartEntity2 (self even if unselectable), and PartEntity3 (limbo -> empty unless .GetAliveOrLimbo).
        let part2_ctx = ExecutionContext::new("Middle_1", "Monster_AML_Boss_00_Part2_AI");
        assert_eq!(
            resolve_target_alias(&w, "PartEntity0", &part2_ctx),
            vec!["AML_Core".to_string()]
        );
        assert_eq!(
            resolve_target_alias(&w, "PartEntity1", &part2_ctx),
            vec!["R_Hand_2".to_string()]
        );
        assert_eq!(
            resolve_target_alias(&w, "PartEntity2", &part2_ctx),
            vec!["Middle_1".to_string()]
        );
        assert!(resolve_target_alias(&w, "PartEntity3", &part2_ctx).is_empty());
        assert_eq!(
            resolve_target_alias(&w, "PartEntity3.GetAliveOrLimbo", &part2_ctx),
            vec!["L_Hand_1".to_string()]
        );

        // Modifier placed by Hero onto Middle_1 still resolves to AML_Core's group via modifier_owner_id.
        let mut hero_mod_on_part = ExecutionContext::new("Hero", "Avatar_Debuff");
        hero_mod_on_part.modifier_owner_id = Some("Middle_1".to_string());
        assert_eq!(
            resolve_target_alias(&w, "PartEntity0", &hero_mod_on_part),
            vec!["AML_Core".to_string()]
        );
        assert_eq!(
            resolve_target_alias(&w, "PartEntity1", &hero_mod_on_part),
            vec!["R_Hand_2".to_string()]
        );

        // Modifier placed by AML_Core onto Hero falls back to caster AML_Core (Hero is not in a body-part group).
        let mut boss_mod_on_hero = ExecutionContext::new("AML_Core", "Boss_Debuff");
        boss_mod_on_hero.modifier_owner_id = Some("Hero".to_string());
        assert_eq!(
            resolve_target_alias(&w, "PartEntity0", &boss_mod_on_hero),
            vec!["AML_Core".to_string()]
        );
        assert_eq!(
            resolve_target_alias(&w, "PartEntity1", &boss_mod_on_hero),
            vec!["R_Hand_2".to_string()]
        );

        // TargetMapPartEntity maps root (or sibling part) -> PartID (FeixiaoPart_00_{Head,Limb,Tail}).
        let map_part1 = serde_json::json!({
            "$type": "RPG.GameCore.TargetSequence",
            "Sequence": [
                {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity0"},
                {"$type": "RPG.GameCore.TargetMapPartEntity", "PartID": 1}
            ]
        });
        assert_eq!(
            resolve_target_type(&w, Some(&map_part1), &part2_ctx),
            vec!["R_Hand_2".to_string()]
        );
        let map_part2_from_root = serde_json::json!({
            "$type": "RPG.GameCore.TargetSequence",
            "Sequence": [
                {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity0"},
                {"$type": "RPG.GameCore.TargetMapPartEntity", "PartID": 2}
            ]
        });
        assert_eq!(
            resolve_target_type(&w, Some(&map_part2_from_root), &part2_ctx),
            vec!["Middle_1".to_string()]
        );

        // TargetMapPartOwnerEntity maps body part -> owner (Boothill pattern) and non-part -> [].
        let mut boothill_ctx = ExecutionContext::new("Hero", "Avatar_Boothill_00_Skill03");
        boothill_ctx.ability_target_ids = vec!["R_Hand_2".to_string()];
        let map_owner = serde_json::json!({
            "$type": "RPG.GameCore.TargetSequence",
            "Sequence": [
                {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                {"$type": "RPG.GameCore.TargetMapPartOwnerEntity"}
            ]
        });
        assert_eq!(
            resolve_target_type(&w, Some(&map_owner), &boothill_ctx),
            vec!["AML_Core".to_string()]
        );
        boothill_ctx.ability_target_ids = vec!["Hero".to_string()];
        assert!(resolve_target_type(&w, Some(&map_owner), &boothill_ctx).is_empty());
    }

    #[test]
    fn test_modifier_owner_entity_all_teammate_and_summoner() {
        let hero_a = mk_ent("Luocha", false, 1000.0, false, None);
        let mut hero_b = mk_ent("AllyHiddenFromDark", false, 1000.0, false, None);
        hero_b.unselectable_by_teams = vec!["TeamDark".to_string()];
        let mut hero_dep = mk_ent("AllyDeparted", false, 1000.0, false, None);
        hero_dep.is_departed = true;
        let hero_dead = mk_ent("AllyDead", false, 0.0, false, None);
        let mut memo = mk_ent("MemoA", false, 500.0, true, Some("Luocha"));
        memo.summoner_name = Some("Luocha".to_string());

        let mut cocolia = mk_ent("Cocolia", true, 0.0, false, None);
        cocolia.vm_limbo_pending = true;
        cocolia.spawn_seq = 1;
        let mut gepard = mk_ent("Gepard", true, 2000.0, false, None);
        gepard.spawn_seq = 2;
        let mut ice_edge = mk_ent("IceEdge", true, 500.0, false, Some("Cocolia"));
        ice_edge.spawn_seq = 3;
        let mut hidden_enemy = mk_ent("HiddenEnemy", true, 500.0, false, None);
        hidden_enemy.is_unselectable = true;
        hidden_enemy.spawn_seq = 4;
        let mut dead_enemy = mk_ent("DeadEnemy", true, 0.0, false, None);
        dead_enemy.spawn_seq = 5;

        let w = MockWorld {
            entities: vec![
                hero_a,
                hero_b,
                hero_dep,
                hero_dead,
                memo,
                cocolia,
                gepard,
                ice_edge,
                hidden_enemy,
                dead_enemy,
            ],
            has_mods: Vec::new(),
        };

        // Cocolia P1 OnLimboWaitHeal -> ForceKill(ModifierOwnerEntityAllTeammate) kills Gepard & IceEdge, not Cocolia.
        let mut cocolia_ctx =
            ExecutionContext::new("Cocolia", "Monster_W1_CocoliaP1_00_IF_02_Revive");
        cocolia_ctx.modifier_owner_id = Some("Cocolia".to_string());
        assert_eq!(
            resolve_target_alias(&w, "ModifierOwnerEntityAllTeammate", &cocolia_ctx),
            vec!["Gepard".to_string(), "IceEdge".to_string()]
        );

        // Light ally modifier (even if cast by an enemy!) resolves teammates from owner's team (Light),
        // so AllyHiddenFromDark (hidden only from TeamDark) IS included as a Light teammate.
        let mut enemy_cast_on_luocha = ExecutionContext::new("Gepard", "Enemy_Debuff");
        enemy_cast_on_luocha.modifier_owner_id = Some("Luocha".to_string());
        assert_eq!(
            resolve_target_alias(&w, "ModifierOwnerEntityAllTeammate", &enemy_cast_on_luocha),
            vec!["AllyHiddenFromDark".to_string(), "MemoA".to_string()]
        );

        // Level/unknown owner has no teammates.
        let mut level_ctx = ExecutionContext::new("__LEVEL__", "Stage_Ab");
        level_ctx.modifier_owner_id = Some("__LEVEL__".to_string());
        assert!(resolve_target_alias(&w, "ModifierOwnerEntityAllTeammate", &level_ctx).is_empty());

        // ModifierOwnerAllSummoner resolves owner's summoner.
        let mut memo_ctx = ExecutionContext::new("Gepard", "Ab");
        memo_ctx.modifier_owner_id = Some("MemoA".to_string());
        assert_eq!(
            resolve_target_alias(&w, "ModifierOwnerAllSummoner", &memo_ctx),
            vec!["Luocha".to_string()]
        );
    }

    #[test]
    fn test_alive_state_mask_query_and_filter_match_48_bits() {
        let mut victim = mk_ent("victim", true, 10.0, false, None);
        victim.spawn_seq = 1;
        let mut attack = mk_ent("attack", true, 0.0, false, None);
        attack.in_attack_limbo = true;
        attack.spawn_seq = 2;
        let mut phase = mk_ent("phase", true, 0.0, false, None);
        phase.vm_limbo_pending = true;
        phase.spawn_seq = 3;
        let mut phase_change = mk_ent("phase_change", true, 10.0, false, None);
        phase_change.vm_phase_change_pending = true;
        phase_change.spawn_seq = 4;
        let mut revivable = mk_ent("revivable", true, 0.0, false, None);
        revivable.in_revivable_limbo = true;
        revivable.spawn_seq = 5;
        let mut deathrattle = mk_ent("deathrattle", true, 0.0, false, None);
        deathrattle.in_deathrattle_limbo = true;
        deathrattle.spawn_seq = 6;
        let mut dead = mk_ent("dead", true, 0.0, false, None);
        dead.spawn_seq = 7;
        let mut destroyed = mk_ent("destroyed", true, 0.0, false, None);
        destroyed.removed_from_battle = true;
        destroyed.spawn_seq = 8;
        let mut departed = mk_ent("departed", true, 10.0, false, None);
        departed.is_departed = true;
        departed.spawn_seq = 9;

        let all = [
            "victim",
            "attack",
            "phase",
            "phase_change",
            "revivable",
            "deathrattle",
            "dead",
            "destroyed",
            "departed",
        ];
        let w = MockWorld {
            entities: vec![
                mk_ent("actor", false, 100.0, false, None),
                victim,
                attack,
                phase,
                phase_change,
                revivable,
                deathrattle,
                dead,
                destroyed,
                departed,
            ],
            has_mods: Vec::new(),
        };
        let mut ctx = ExecutionContext::new("actor", "mask");
        ctx.ability_target_ids = all.iter().map(|s| (*s).to_string()).collect();

        let cases: &[(&str, &[&str], &[&str])] = &[
            ("NoOne", &[], &[]),
            ("Bit_Alive", &["victim"], &["victim", "departed"]),
            ("Mask_AliveOnly", &["victim"], &["victim", "departed"]),
            ("Bit_Limbo", &["attack", "phase", "phase_change"], &["attack", "phase", "phase_change"]),
            ("Bit_LimboRevivable", &["revivable"], &["revivable"]),
            ("Bit_Deathrattle", &["deathrattle"], &["deathrattle"]),
            ("Bit_Dying", &[], &[]),
            ("Bit_Died", &["dead"], &["dead"]),
            ("Bit_Destroyed", &["destroyed"], &["destroyed"]),
            ("Mask_AliveOrRevivable", &["victim", "revivable"], &["victim", "revivable", "departed"]),
            ("Mask_LimboOnly", &["attack", "phase", "phase_change", "revivable", "deathrattle"], &["attack", "phase", "phase_change", "revivable", "deathrattle"]),
            ("Mask_AliveOrLimbo", &["victim", "attack", "phase", "phase_change", "revivable", "deathrattle"], &["victim", "attack", "phase", "phase_change", "revivable", "deathrattle", "departed"]),
            ("Mask_DiedButNotDispose", &["dead"], &["dead"]),
            ("Mask_LimboOrDead", &["attack", "phase", "phase_change", "revivable", "deathrattle", "dead"], &["attack", "phase", "phase_change", "revivable", "deathrattle", "dead"]),
            ("Mask_NotDestroyed", &["victim", "attack", "phase", "phase_change", "revivable", "deathrattle", "dead"], &["victim", "attack", "phase", "phase_change", "revivable", "deathrattle", "dead", "departed"]),
            ("Anyone", &all, &all),
            ("Bit_UnStage", &["departed"], &["departed"]),
            ("Bit_Alive, Bit_OnStage", &["victim"], &["victim"]),
            ("Bit_Alive | Bit_Deathrattle", &["victim", "deathrattle"], &["victim", "deathrattle", "departed"]),
            ("UnknownBogusMask", &[], &[]),
        ];

        for &(mask, want_query, want_filter) in cases {
            let q = serde_json::json!({
                "$type": "RPG.GameCore.TargetQuery",
                "TeamTypeMask": "TeamDark",
                "AliveStateMask": mask
            });
            let f = serde_json::json!({
                "$type": "RPG.GameCore.TargetSequence",
                "Sequence": [
                    {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                    {"$type": "RPG.GameCore.TargetFilterAliveState", "Mask": mask}
                ]
            });
            let exp_q: Vec<String> = want_query.iter().map(|s| (*s).to_string()).collect();
            let exp_f: Vec<String> = want_filter.iter().map(|s| (*s).to_string()).collect();
            assert_eq!(resolve_target_type(&w, Some(&q), &ctx), exp_q, "query {mask}");
            assert_eq!(resolve_target_type(&w, Some(&f), &ctx), exp_f, "filter {mask}");
        }
    }
}
