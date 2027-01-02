#![allow(unused_imports)]
use crate::damage::{calculate_damage, CritMode, DamageBreakdown, DamageInput};
use crate::entity::{Entity, EntityId};
use crate::expr::{dotnet_hash, eval_compiled_expr};
use crate::priority_table::{ActionKind, ActionScheduleCategory, DamageType};
use crate::scheduler::{ActionScheduler, InsertListener, RangeEvent};
use crate::sp::SkillPointManager;
use crate::status::{StatType, StatusCategory, StatusManager, StatusTagMask};
use crate::vm::executor::{
    resolve_custom_str, AvatarChangeBlueprint, BattleEventBlueprint, BattleEventSkillMeta,
    BattleWorld, CommonSkillDef, DamageEventRecord, ElationSkillSpec, PendingAfterAttack,
    PendingElationEchoAdd, PendingElationStart, PendingElationUnit, PendingInsertAbility,
    PendingInsertAction, RunResult, ServantBlueprint, SkillPropertyOverride, Stop, SummonMonsterBlueprint, Tasks,
};
use crate::vm::ir::{
    parse_hash_from_value, parse_postfix_expr, CompiledAbilityBundle, DynamicFloatSpec,
};
use crate::vm::modifier_engine::{
    convert_property_pair, element_penetrate_prop, is_max_hp_affecting_prop, AddModifierOutcome, AddModifierParams,
    ModifierDeathSource, ModifierEngine, ModifierState,
};
use crate::vm::predicates::{
    compare_values, eval_predicate, normalize_element, str_val, PredicateWorld,
};
use crate::vm::target_alias::{
    resolve_target_type, ExecutionContext, TargetEntityView, TargetWorld,
};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value;
use std::{cell::LazyCell, collections::VecDeque, sync::Arc};

const RANGE_KEY_APC: u8 = 0;
const RANGE_KEY_DVC: u8 = 1;
const RANGE_KEY_EPC: u8 = 2;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct WatchRange {
    value: f64,
    delta: f64,
    raw: f64,
    changed: bool,
    next: usize,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct ActiveWatch {
    uid: u64,
    owner: String,
    watches: Arc<[crate::vm::ir::PropertyChangeWatch]>,
    index: usize,
    range: WatchRange,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(in crate::vm) struct WatchTail {
    active: ActiveWatch,
    rest: Vec<u64>,
    clamped: FxHashMap<(String, String), f64>,
}

impl WatchTail {
    pub(in crate::vm) fn resume(self, world: &mut BattleWorld, result: RunResult) -> RunResult {
        if result.is_err() {
            world.watch_depth = world.watch_depth.saturating_sub(1);
            return result;
        }
        world.run_watches(self.rest.into_iter(), self.clamped, Some(self.active), true)
    }
}


#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct DynamicCursor {
    uid: u64,
    watches: Arc<[crate::vm::ir::DynamicValueChangeWatch]>,
    watch: usize,
    range: usize,
    meta: (String, String, String),
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(in crate::vm) struct DynamicTail {
    active: DynamicCursor,
    rest: Vec<u64>,
    target: Option<String>,
    key: i32,
    value: f64,
    delta: f64,
}

impl DynamicTail {
    pub(in crate::vm) fn resume(self, world: &mut BattleWorld, result: RunResult) -> RunResult {
        if result.is_err() {
            world.watch_depth = world.watch_depth.saturating_sub(1);
            return result;
        }
        world.run_dynamic_watches(
            self.rest.into_iter(), self.target.as_deref(), self.key,
            self.value, self.delta, Some(self.active), true,
        )
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(in crate::vm) struct SubCursor {
    index: usize,
    targets: Vec<String>,
    dynamics: FxHashMap<i32, f64>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(in crate::vm) struct PreparedModifier {
    targets: Vec<String>,
    mod_name: String,
    ref_name: String,
    life_time: Option<f64>,
    count: Option<i32>,
    max_layer: Option<i32>,
    is_layer_add: bool,
    resolved_dyn: FxHashMap<i32, f64>,
    custom_strings: FxHashMap<String, String>,
    chance: Option<f64>,
}

impl PreparedModifier {
    pub(in crate::vm) fn valid_checkpoint(&self, step: &ModifierStep) -> bool {
        match step {
            ModifierStep::Next(i) => *i <= self.targets.len(),
            ModifierStep::Chance(i, _) | ModifierStep::Added(i, ..) => *i < self.targets.len(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
enum AddStep {
    Create,
    Added,
    Refresh,
    Stack,
    Sync(Option<u32>, Option<(i32, Option<f64>)>),
    Notify,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(in crate::vm) struct AddBody {
    step: AddStep,
    owner: String,
    name: String,
    reference: String,
    outcome: AddModifierOutcome,
    original: ExecutionContext,
    effective_ability: String,
    master: Option<String>,
    parent_dyn: Option<FxHashMap<i32, f64>>,
    old_max: f64,
    inserted_defer: bool,
    dip: Option<(FxHashMap<String, f64>, FxHashMap<String, f64>)>,
}

impl AddBody {
    pub(in crate::vm) fn resume(self, world: &mut BattleWorld, ctx: &mut ExecutionContext, result: RunResult) -> RunResult {
        if let Some((props, converted)) = self.dip {
            world.modifier_engine.restore_modifier_props_after_transient_dip(
                self.outcome.uid, props, converted,
            );
            if result.is_err() {
                if self.inserted_defer { world.deferred_hp_sync_uids.remove(&self.outcome.uid); }
                return result;
            }
            world.apc_defer_depth += 1;
        }
        let saved = std::mem::take(ctx);
        let mut callback = LazyCell::new(|| saved);
        // Unlike the no-hook fast path, this modifier already owns callback locals.
        LazyCell::force(&callback);
        world.run_add_body(
            &self.owner, &self.name, &self.reference, &self.outcome, &self.original,
            &self.effective_ability, self.master.as_deref(), self.parent_dyn.as_ref(),
            self.old_max, self.inserted_defer, &mut callback, self.step, result, true,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
enum DestroyStep {
    AfterOnDestroy,
    Children,
    Dependencies,
    PostCommit,
    Departed,
    DepartedListen,
    AfterDeparted,
    DirtyHpListen(f64),
    AfterDirtyHp,
    ListenModifierRemove,
    EchoRemove,
    PropertyChanges,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(in crate::vm) struct DestroyModifier {
    step: DestroyStep,
    uid: u64,
    prev_state: ModifierState,
    owner_id: String,
    caster_id: String,
    mod_name: String,
    ab_name: String,
    flags: Vec<String>,
    is_single_block: bool,
    status_type: String,
    child_uids: VecDeque<u64>,
    dep_uids: VecDeque<u64>,
    attached_departed: bool,
    attached_departed_targets: Vec<String>,
    departed_returned: VecDeque<String>,
    attached_unselectable: bool,
    attached_unselectable_targets: Vec<String>,
    attached_unselectable_team_entries: Vec<(String, String)>,
    enabled_negative_hp: bool,
    enabled_negative_hp_targets: Vec<String>,
    applied_lock_action_delay: bool,
    stacked_weakness_targets: Vec<String>,
    weak_res_targets: Vec<String>,
    status_res_targets: Vec<String>,
    had_shield: bool,
    has_res_delta_prop: bool,
    stacked_red_stance: (f64, i32),
    attached_blocked_command_targets: Vec<String>,
    need_rem_event: bool,
    removed_echo_pt: f64,
    had_dirty_hp: bool,
    had_base_speed: bool,
    saved_single_block_tdr: Option<f64>,
    old_max: f64,
}

impl DestroyModifier {
    pub(in crate::vm) fn resume(
        self,
        world: &mut BattleWorld,
        ctx: &mut ExecutionContext,
        result: RunResult,
    ) -> RunResult {
        world.resume_destroy_modifier(self, Some(ctx), result, true)
    }
}

type SingleCallback = (usize, Arc<[crate::vm::ir::CompiledTask]>, Option<Arc<[Value]>>);

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(in crate::vm) struct SingleCallbacks {
    previous: Option<(InsertListener, usize)>,
    rest: Vec<SingleCallback>,
}

impl SingleCallbacks {
    pub(in crate::vm) fn resume(self, world: &mut BattleWorld, ctx: &mut ExecutionContext, result: RunResult) -> RunResult {
        ctx.listener_site = self.previous;
        result?;
        world.run_single_callbacks(self.rest.into_iter(), ctx, true)
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(in crate::vm) enum ModifierStep {
    Next(usize),
    Chance(usize, bool),
    Added(usize, Option<String>, bool),
}

impl BattleWorld {
    /// Grant a named modifier to `owner_id` from `caster_id` with full VM lifecycle.
    pub fn grant_modifier_simple(
        &mut self,
        owner_id: &str,
        caster_id: &str,
        mod_name: &str,
    ) -> Result<Option<u64>, String> {
        let ctx = ExecutionContext::new(caster_id.to_string(), "");
        self.add_modifier_with_lifecycle(
            owner_id,
            mod_name,
            "",
            None,
            None,
            None,
            false,
            None,
        false,
        FxHashMap::default(),
        FxHashMap::default(),
        false,
        &ctx,
        )
    }

    pub(crate) fn capture_caster_snapshot(
        &mut self,
        caster_id: &str,
        use_snapshot_entity: bool,
    ) -> Option<crate::vm::modifier_engine::CasterSnapshot> {
        if caster_id.is_empty() || caster_id == "__LEVEL__" {
            return None;
        }
        let (
            level,
            is_enemy,
            element,
            base_elem_dmg_boost,
            base_elem_dmg_boosts,
            base_atk,
            base_hp,
            base_def,
            base_speed,
            current_hp,
            is_memosprite,
            master_name,
            ent_base_atk,
            ent_base_max_hp,
            ent_base_def,
            ent_base_speed,
            ent_base_crit_rate,
            ent_base_crit_dmg,
            ent_base_dmg_boost,
            ent_base_break_effect,
            ent_base_elation,
        ) = {
            let ent = self.get_entity(caster_id)?;
            (
                ent.level,
                ent.is_enemy,
                ent.element.clone(),
                ent.base_elem_dmg_boost,
                ent.base_elem_dmg_boosts,
                if ent.base_white_atk > 0.0 {
                    ent.base_white_atk
                } else {
                    ent.base_atk
                },
                if ent.base_white_hp > 0.0 {
                    ent.base_white_hp
                } else {
                    ent.base_max_hp
                },
                if ent.base_white_def > 0.0 {
                    ent.base_white_def
                } else {
                    ent.base_def
                },
                if ent.base_white_speed > 0.0 {
                    ent.base_white_speed
                } else {
                    ent.base_speed
                },
                ent.current_hp,
                ent.is_memosprite,
                ent.master_name.clone(),
                ent.base_atk,
                ent.base_max_hp,
                ent.base_def,
                ent.base_speed,
                ent.base_crit_rate,
                ent.base_crit_dmg,
                ent.base_dmg_boost,
                ent.base_break_effect,
                ent.base_elation,
            )
        };
        if use_snapshot_entity {
            let atk = self.calculate_entity_stat(caster_id, StatType::AtkBase, false, None);
            let max_hp =
                self.calculate_entity_stat(caster_id, StatType::MaxHpPercent, false, None);
            let def = self.calculate_entity_stat(caster_id, StatType::Def, false, None);
            let speed = self.calculate_entity_stat(caster_id, StatType::Speed, false, None);
            let crit_rate =
                self.calculate_entity_stat(caster_id, StatType::CritRate, false, None);
            let crit_dmg =
                self.calculate_entity_stat(caster_id, StatType::CritDmg, false, None);
            let dmg_boost =
                self.calculate_entity_stat(caster_id, StatType::DmgBoost, false, None);
            let res_pen =
                self.calculate_entity_stat(caster_id, StatType::ResPen, false, None);
            let def_ignore = self.calculate_entity_stat(
                caster_id,
                StatType::DefShred,
                false,
                Some(StatusCategory::Buff),
            );
            let mut break_effect =
                self.calculate_entity_stat(caster_id, StatType::BreakEffect, false, None);
            if is_memosprite {
                if let Some(mname) = master_name.as_deref() {
                    let master_be = self.calculate_entity_stat(
                        mname,
                        StatType::BreakEffect,
                        false,
                        None,
                    );
                    break_effect = break_effect.max(master_be);
                }
            }
            let elation =
                self.calculate_entity_stat(caster_id, StatType::Elation, false, None);
            let elation_extra =
                self.calculate_entity_stat(caster_id, StatType::ElationExtra, false, None);
            Some(crate::vm::modifier_engine::CasterSnapshot {
                caster_id: caster_id.to_string(),
                level,
                is_enemy,
                element,
                base_elem_dmg_boost,
                base_elem_dmg_boosts,
                use_snapshot_entity: true,
                atk,
                base_atk,
                max_hp,
                base_hp,
                current_hp,
                def,
                base_def,
                speed,
                base_speed,
                crit_rate,
                crit_dmg,
                dmg_boost,
                res_pen,
                def_ignore,
                break_effect,
                elation,
                elation_extra,
            })
        } else {
            Some(crate::vm::modifier_engine::CasterSnapshot {
                caster_id: caster_id.to_string(),
                level,
                is_enemy,
                element,
                base_elem_dmg_boost,
                base_elem_dmg_boosts,
                use_snapshot_entity: false,
                atk: ent_base_atk,
                base_atk,
                max_hp: ent_base_max_hp,
                base_hp,
                current_hp,
                def: ent_base_def,
                base_def,
                speed: ent_base_speed,
                base_speed,
                crit_rate: ent_base_crit_rate,
                crit_dmg: ent_base_crit_dmg,
                dmg_boost: ent_base_dmg_boost,
                res_pen: 0.0,
                def_ignore: 0.0,
                break_effect: ent_base_break_effect,
                elation: ent_base_elation,
                elation_extra: 0.0,
            })
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::vm) fn run_add_modifier(
        &mut self,
        owner_id: &str,
        mod_name: &str,
        ref_name: &str,
        life_time: Option<f64>,
        count: Option<i32>,
        max_layer: Option<i32>,
        is_layer_add: bool,
        halo_parent_uid: Option<u64>,
        is_halo: bool,
        mut resolved_dyn: FxHashMap<i32, f64>,
        custom_strings: FxHashMap<String, String>,
        life_step_immediately: bool,
        ctx: &ExecutionContext,
        can_suspend: bool,
    ) -> Result<Option<u64>, Stop> {
        let cur_turn_id = self.current_turn_id;
        let mut parent_ab = String::new();
        let mut parent_dyn: Option<FxHashMap<i32, f64>> = None;
        if let Some(puid) = ctx.modifier_uid {
            if let Some(pm) = self.modifier_engine.get_modifier(puid) {
                if !pm.dynamic_values.is_empty() {
                    parent_dyn = Some(pm.dynamic_values.clone());
                }
                if ctx.ability_name.is_empty() && !pm.ability_name.is_empty() {
                    parent_ab = pm.ability_name.clone();
                }
            }
        }
        let eff_ab = if !ctx.ability_name.is_empty() {
            ctx.ability_name.as_str()
        } else {
            parent_ab.as_str()
        };
        let master_opt = self
            .get_entity(&ctx.caster_id)
            .and_then(|e| e.master_name.clone());
        let is_virtual_owner = owner_id == "__LEVEL__" || owner_id == "__LIGHT_TEAM__";
        if !is_virtual_owner && !ctx.caster_id.is_empty() && ctx.caster_id != "__LEVEL__" {
            let eff_name = if mod_name.is_empty() { ref_name } else { mod_name };
            if let Some(def) =
                self.bundle
                    .lookup_modifier_with_ref(mod_name, ref_name, &ctx.ability_name)
            {
                let is_force_ctrl = def.behavior_flags.contains("STAT_ForceControl");
                let is_ctrl = def.behavior_flags.contains("STAT_CTRL")
                    || def.behavior_flags.contains("DisableAction")
                    || eff_name == "MCommon_Entangle";
                if is_ctrl && !is_force_ctrl {
                    let owner_enemy = self.get_entity(owner_id).map(|e| e.is_enemy);
                    let caster_enemy = self.get_entity(&ctx.caster_id).map(|e| e.is_enemy);
                    if let (Some(oe), Some(ce)) = (owner_enemy, caster_enemy) {
                        if oe != ce
                            && (self.modifier_engine.has_behavior_flag(
                                owner_id,
                                "EnduranceEnemyLogicOnly",
                                None,
                            ) || self.modifier_engine.has_behavior_flag(
                                owner_id,
                                "EnduranceEnemyOnly",
                                None,
                            ))
                        {
                            return Ok(None);
                        }
                    }
                }
            }
        }
        let old_max = if is_virtual_owner {
            0.0
        } else {
            self.calculate_entity_stat(owner_id, StatType::MaxHpPercent, false, None)
        };
        // Trace-only shadow for the narrowly verified existing-Stack OnStack
        // layer-add/clamp subset. Explicit count/max overrides, dynamic specs,
        // newer modifiers and non-positive adds are intentionally uncovered.
        let onstack_shadow_input: Option<(String, i32, i32, i32)> =
            if self.internal_trace.is_enabled() && count.is_none() && max_layer.is_none() {
                let eff_name_shadow = if mod_name.is_empty() { ref_name } else { mod_name };
                self.bundle
                    .lookup_modifier_with_ref(mod_name, ref_name, &ctx.ability_name)
                    .and_then(|def| {
                        if def.stacking != crate::vm::ir::StackingType::Stack {
                            return None;
                        }
                        let layer_add = match def.layer_add_when_stack {
                            Some(crate::vm::ir::DynamicFloatSpec::Fixed(v)) => {
                                v.round_ties_even() as i32
                            }
                            _ => return None,
                        };
                        if layer_add <= 0 {
                            return None;
                        }
                        let def_max = match def.max_layer {
                            Some(crate::vm::ir::DynamicFloatSpec::Fixed(v)) => {
                                Some(v.round_ties_even() as i32)
                            }
                            Some(_) => return None,
                            None => None,
                        };
                        let existing = self
                            .modifier_engine
                            .get_owner_modifier_uids(owner_id, Some(eff_name_shadow))
                            .into_iter()
                            .filter_map(|u| self.modifier_engine.get_modifier(u))
                            .find(|m| {
                                !m.destroyed && m.caster_id == ctx.caster_id
                            })?;
                        let cap = def_max.unwrap_or(existing.max_layer);
                        if cap <= 0 {
                            return None;
                        }
                        Some((
                            eff_name_shadow.to_string(),
                            existing.layer,
                            cap,
                            layer_add,
                        ))
                    })
            } else {
                None
            };
        let equip_dyns = &self.equip_dynamics;
        let entity_dyns = &self.entity_dynamics;
        let master_ref = master_opt.as_deref();
        let cur_turn_ent = self.current_turn_entity.as_deref();
        // ReadInfo belongs to this modifier and caster, not to the shared ability or its target.
        let binding = self.equipment_modifier_params.get(mod_name)
            .and_then(|entries| entries.iter().find(|p| p.ability == eff_ab && p.caster == ctx.caster_id));
        if let Some(binding) = binding {
            for (&hash, &value) in &binding.values {
                resolved_dyn.entry(hash).or_insert(value);
            }
        }
        let outcome = self.modifier_engine.add_modifier(
            &self.bundle,
            AddModifierParams {
                owner_id,
                caster_id: &ctx.caster_id,
                mod_name,
                ability_name: &ctx.ability_name,
                reference_mod_name: ref_name,
            life_time,
            life_step_immediately,
            count,
                max_layer,
                halo_parent_uid,
                resolved_dynamics: resolved_dyn,
                custom_strings,
                is_layer_add,
                current_turn_entity: cur_turn_ent,
                current_turn_id: cur_turn_id,
            },
            |h| {
                if let Some(value) = binding.and_then(|p| p.values.get(&h)) {
                    return *value;
                }
                if let Some(td) = &ctx.template_dynamics {
                    if let Some(&v) = td.get(&h) {
                        return v;
                    }
                }
                if let Some(&v) = ctx.local_dynamics.get(&h) {
                    return v;
                }
                if let Some(pd) = &parent_dyn {
                    if let Some(&v) = pd.get(&h) {
                        return v;
                    }
                }
                if !eff_ab.is_empty() {
                    if let Some(entries) = equip_dyns.get(&h) {
                        if let Some((_, _, v)) = entries.iter().find(|(eid, ab, _)| {
                            ab == eff_ab
                                && (eid == owner_id
                                    || eid == &ctx.caster_id
                                    || master_ref == Some(eid.as_str()))
                        }) {
                            return *v;
                        }
                    }
                }
                if let Some(entries) = entity_dyns.get_hash_entries(h) {
                    if let Some((_, v)) = entries.iter().find(|(eid, _)| eid == &ctx.caster_id) {
                        return *v;
                    }
                    if let Some((_, v)) = entries.iter().find(|(eid, _)| eid == owner_id) {
                        return *v;
                    }
                    if let Some(m) = master_ref {
                        if let Some((_, v)) = entries.iter().find(|(eid, _)| eid == m) {
                            return *v;
                        }
                    }
                    if let Some((_, v)) = entries.iter().find(|(eid, _)| eid == "__LEVEL__") {
                        return *v;
                    }
                }
                0.0
            },
        );
        let Some(out) = outcome else {
            return Ok(None);
        };
        if let Some((shadow_name, before_layer, base_max_layer, layer_add)) =
            onstack_shadow_input
        {
            if !out.is_new {
                if let Some(m) = self.modifier_engine.get_modifier(out.uid) {
                    let mut model = crate::vm::verified_modifier::VerifiedModifier {
                        layer: before_layer,
                        base_max_layer,
                        extra_max_layer: 0,
                        layer_add_when_stack: layer_add,
                        force_layer_when_stack: None,
                        ..Default::default()
                    };
                    model.on_stack();
                    self.internal_trace.record(
                        self.current_av,
                        crate::internal_trace::InternalEventKind::ModifierOnStackShadow {
                            site: "legacy.add_modifier.on_stack_shadow".to_string(),
                            owner: owner_id.to_string(),
                            modifier: m.name.clone(),
                            uid: out.uid,
                            before_layer,
                            legacy_after_layer: m.layer,
                            modeled_after_layer: model.layer,
                            base_max_layer,
                            layer_add_when_stack: layer_add,
                            matched: model.layer == m.layer,
                        },
                    );
                    let _ = shadow_name;
                }
            }
        }
        if out.skipped_unique {
            return Ok(Some(out.uid));
        }
        if is_halo {
            self.modifier_engine.set_modifier_is_halo(out.uid, true);
        }
        let use_snap_entity = self
            .modifier_engine
            .get_modifier(out.uid)
            .and_then(|m| {
                self.bundle.lookup_instance_modifier(
                    m.def_id,
                    &m.name,
                    &m.reference_mod_name,
                    &m.ability_name,
                )
            })
            .map(|d| d.use_snapshot_entity)
            .unwrap_or(false);
        if let Some(snap) = self.capture_caster_snapshot(&ctx.caster_id, use_snap_entity) {
            self.modifier_engine.set_caster_snapshot(out.uid, snap);
        }
        // Most refreshes have neither lifecycle tasks nor children. Share one private
        // context across those that do, without copying the caller for empty hooks.
        let mut cb_ctx = LazyCell::new(|| {
            let mut callback = ctx.clone();
            callback.modifier_owner_id = Some(owner_id.to_string());
            callback.modifier_uid = Some(out.uid);
            callback
        });
        let inserted_defer = self.deferred_hp_sync_uids.insert(out.uid);
        if out.is_transient_replace_dip {
            if let Some((dip_owner, saved_props, saved_conv)) = self
                .modifier_engine
                .take_modifier_props_for_transient_dip(out.uid)
            {
                let dip_res = self.run_property_changes(Some(&dip_owner), can_suspend);
                if let Err(Stop::Paused(mut p)) = dip_res {
                    // The temporary removal must remain visible for the entire nested callback.
                    p.push_parent(&mut cb_ctx);
                    let child = out.uid;
                    p.push_add_body(AddBody {
                        step: AddStep::Refresh, owner: owner_id.into(), name: mod_name.into(),
                        reference: ref_name.into(), outcome: out, original: ctx.clone(),
                        effective_ability: eff_ab.into(), master: master_opt, parent_dyn,
                        old_max, inserted_defer, dip: Some((saved_props, saved_conv)),
                    });
                    if let Some(parent) = halo_parent_uid {
                        p.push_sub_link(parent, child, owner_id, mod_name);
                    }
                    return Err(Stop::Paused(p));
                }
                self.modifier_engine
                    .restore_modifier_props_after_transient_dip(out.uid, saved_props, saved_conv);
                if inserted_defer && dip_res.is_err() {
                    self.deferred_hp_sync_uids.remove(&out.uid);
                }
                dip_res?;
            }
        }
        self.apc_defer_depth += 1;
        let step = if out.is_new { AddStep::Create } else { AddStep::Refresh };
        let mut result = self.run_add_body(owner_id, mod_name, ref_name, &out, ctx, eff_ab, master_opt.as_deref(),
            parent_dyn.as_ref(), old_max, inserted_defer, &mut cb_ctx, step, Ok(()), can_suspend);
        if let (Some(parent), Err(Stop::Paused(p))) = (halo_parent_uid, &mut result) {
            p.push_sub_link(parent, out.uid, owner_id, mod_name);
        }
        result?;
        Ok(Some(out.uid))
    }

    fn finish_on_stack(&mut self, out: &AddModifierOutcome, owner_id: &str, step: AddStep, ok: bool) {
        let AddStep::Sync(prev_stack_ver, on_stack_trace_before) = step else { return };
        if let Some(prev) = prev_stack_ver {
            if let Some(m) = self.modifier_engine.by_uid.get_mut(&out.uid) {
                if m.on_stack_version_cur == 1 {
                    m.on_stack_version_max = 0;
                    m.on_stack_version_cur = 0;
                } else {
                    m.on_stack_version_cur = prev;
                }
            }
        }
        if ok {
            if let Some((before_layer, before_life_time)) = on_stack_trace_before {
                if let Some(after) = self.modifier_engine.get_modifier(out.uid).and_then(|m| {
                    (!m.destroyed).then(|| {
                        (m.name.clone(), m.layer, m.life_time)
                    })
                }) {
                    let (modifier, after_layer, after_life_time) = after;
                    self.internal_trace.record(
                        self.current_av,
                        crate::internal_trace::InternalEventKind::ModifierOnStack {
                            site: "legacy.add_modifier.on_stack_dispatch".to_string(),
                            owner: owner_id.to_string(),
                            modifier,
                            uid: out.uid,
                            is_new: out.is_new,
                            replaced_existing: out.replaced_existing,
                            before_layer,
                            after_layer,
                            before_life_time,
                            after_life_time,
                        },
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_add_body(
        &mut self,
        owner_id: &str,
        mod_name: &str,
        ref_name: &str,
        out: &AddModifierOutcome,
        ctx: &ExecutionContext,
        eff_ab: &str,
        master_ref: Option<&str>,
        parent_dyn: Option<&FxHashMap<i32, f64>>,
        old_max: f64,
        inserted_defer: bool,
        cb_ctx: &mut LazyCell<ExecutionContext, impl FnOnce() -> ExecutionContext>,
        mut step: AddStep,
        result: RunResult,
        can_suspend: bool,
    ) -> RunResult {
        if matches!(step, AddStep::Sync(..)) {
            self.finish_on_stack(out, owner_id, step, result.is_ok());
        }
        let mut add_body_res = result.and_then(|()| {
            if step == AddStep::Create {
                step = AddStep::Added;
                self.dispatch_single_modifier_event(out.uid, "OnCreate", cb_ctx, can_suspend)?;
            }
            if matches!(step, AddStep::Added | AddStep::Refresh) {
                let event = if out.is_new { "OnAdded" } else { "OnRefresh" };
                step = AddStep::Stack;
                self.dispatch_single_modifier_event(out.uid, event, cb_ctx, can_suspend)?;
            }
            if step == AddStep::Stack {
                let on_stack_trace_before = if self.internal_trace.is_enabled() {
                    self.modifier_engine.get_modifier(out.uid).and_then(|m| {
                        (!m.destroyed).then_some((m.layer, m.life_time))
                    })
                } else {
                    None
                };
                let equip_dyns = &self.equip_dynamics;
                let entity_dyns = &self.entity_dynamics;
                self.modifier_engine.reset_properties_for_on_stack(
                    &self.bundle,
                    out.uid,
                    |h| {
                        if let Some(td) = &ctx.template_dynamics {
                            if let Some(&v) = td.get(&h) {
                                return v;
                            }
                        }
                        if let Some(&v) = ctx.local_dynamics.get(&h) {
                            return v;
                        }
                        if let Some(pd) = &parent_dyn {
                            if let Some(&v) = pd.get(&h) {
                                return v;
                            }
                        }
                        if !eff_ab.is_empty() {
                            if let Some(entries) = equip_dyns.get(&h) {
                                if let Some((_, _, v)) = entries.iter().find(|(eid, ab, _)| {
                                    ab == eff_ab
                                        && (eid == owner_id
                                            || eid == &ctx.caster_id
                                            || master_ref == Some(eid.as_str()))
                                }) {
                                    return *v;
                                }
                            }
                        }
                        if let Some(entries) = entity_dyns.get_hash_entries(h) {
                            if let Some((_, v)) = entries.iter().find(|(eid, _)| eid == &ctx.caster_id) {
                                return *v;
                            }
                            if let Some((_, v)) = entries.iter().find(|(eid, _)| eid == owner_id) {
                                return *v;
                            }
                            if let Some(m) = master_ref {
                                if let Some((_, v)) = entries.iter().find(|(eid, _)| eid == m) {
                                    return *v;
                                }
                            }
                            if let Some((_, v)) = entries.iter().find(|(eid, _)| eid == "__LEVEL__") {
                                return *v;
                            }
                        }
                        0.0
                    },
                );
                let prev_stack_ver = self.modifier_engine.by_uid.get_mut(&out.uid).map(|m| {
                    let prev = m.on_stack_version_cur;
                    let next_max = m.on_stack_version_max.saturating_add(1);
                    m.on_stack_version_max = next_max;
                    m.on_stack_version_cur = next_max;
                    prev
                });
                step = AddStep::Sync(prev_stack_ver, on_stack_trace_before);
                let result = self.dispatch_single_modifier_event(out.uid, "OnStack", cb_ctx, can_suspend);
                if matches!(result, Err(Stop::Paused(_))) {
                    return result;
                }
                self.finish_on_stack(out, owner_id, step, result.is_ok());
                result?;
            }
            step = AddStep::Notify;
            if inserted_defer {
                self.deferred_hp_sync_uids.remove(&out.uid);
            }
            if !matches!(owner_id, "__LEVEL__" | "__LIGHT_TEAM__") {
                self.sync_entity_hp_after_max_hp_change(owner_id, old_max, false);
            }
            let (has_dirty_hp, spd_ov, has_base_speed, has_res_delta) = self
                .modifier_engine
                .get_modifier(out.uid)
                .map(|m| {
                    if m.properties.is_empty() {
                        (false, None, false, false)
                    } else {
                        (
                            m.properties.contains_key("DirtyHPRatio"),
                            m.properties.get("SpeedOverride").copied(),
                            m.properties.contains_key("BaseSpeed"),
                            m.properties.keys().any(|k| {
                                crate::vm::modifier_engine::element_resistance_delta_prop(k)
                                    .is_some()
                            }),
                        )
                    }
                })
                .unwrap_or((false, None, false, false));
            if has_dirty_hp {
                self.recompute_dirty_hp_ratio(owner_id)?;
            }
            if let Some(spd_ov) = spd_ov {
                self.apply_speed_override_side_effect(owner_id, spd_ov);
            }
            if has_base_speed {
                self.recompute_countdown_base_speed(owner_id);
            }
            if has_res_delta {
                self.recompute_entity_damage_res(owner_id);
            }
            let has_add_ev = out.is_new
                && !out.replaced_existing
                && (self
                    .modifier_engine
                    .has_event_listeners("OnModifierAdd", Some(owner_id))
                    || self
                        .modifier_engine
                        .has_event_listeners("OnListenModifierAdd", None));
            let has_stack_ev = self
                .modifier_engine
                .has_event_listeners("OnModifierOnStack", Some(owner_id))
                || self
                    .modifier_engine
                    .has_event_listeners("OnListenModifierOnStack", None);
            let has_any_add_suc = self
                .modifier_engine
                .has_event_listeners("OnAddModifierSuc", None);
            let trace_on = self.diag.trace_enabled;
            if trace_on || has_add_ev || has_stack_ev || has_any_add_suc {
                let lc_info = self.modifier_engine.get_modifier(out.uid).and_then(|m| {
                    let is_debuff_trace = trace_on && m.status_type == "Debuff";
                    let has_add_suc = has_any_add_suc
                        && !m.caster_id.is_empty()
                        && self
                            .modifier_engine
                            .has_event_listeners("OnAddModifierSuc", Some(&m.caster_id));
                    if !(is_debuff_trace || has_add_ev || has_stack_ev || has_add_suc) {
                        return None;
                    }
                    Some((
                        is_debuff_trace,
                        has_add_ev || has_stack_ev || has_add_suc,
                        m.name.clone(),
                        if has_add_ev || has_stack_ev || has_add_suc {
                            m.behavior_flags.iter().cloned().collect::<Vec<_>>()
                        } else {
                            Vec::new()
                        },
                        m.status_type.clone(),
                        m.caster_id.clone(),
                    ))
                });
                if let Some((is_debuff_trace, need_dispatch, m_name, m_flags, m_status, m_caster)) =
                    lc_info
                {
                    if is_debuff_trace {
                        self.diag.debuff_stack_diag.push((
                            self.current_av,
                            owner_id.to_string(),
                            m_name.clone(),
                            m_caster.clone(),
                        ));
                    }
                    if need_dispatch {
                        let mut lc_ctx = ExecutionContext::new(&m_caster, &ctx.ability_name);
                        lc_ctx.param_entity_id = Some(owner_id.to_string());
                        lc_ctx.param_entity2_id = Some(m_caster.clone());
                        lc_ctx.callback_modifier_name = m_name;
                        lc_ctx.callback_behavior_flags = m_flags;
                        lc_ctx.callback_status_type = m_status;
                        lc_ctx.callback_modifier_uid = Some(out.uid);
                        let start = if out.is_new && !out.replaced_existing { 0 } else { 2 };
                        self.run_add_events(owner_id, &m_caster, out.uid, start, &mut lc_ctx, can_suspend)?;
                    }
                }
            }
            Ok(())
        });
        if step != AddStep::Notify {
            if let Err(Stop::Paused(p)) = &mut add_body_res {
                p.push_add_body(AddBody {
                    step, owner: owner_id.into(), name: mod_name.into(), reference: ref_name.into(),
                    outcome: out.clone(), original: ctx.clone(), effective_ability: eff_ab.into(),
                    master: master_ref.map(str::to_owned), parent_dyn: parent_dyn.cloned(), old_max,
                    inserted_defer, dip: None,
                });
                return add_body_res;
            }
        }
        if inserted_defer {
            self.deferred_hp_sync_uids.remove(&out.uid);
        }
        let ability = &LazyCell::get(cb_ctx).unwrap_or(ctx).ability_name;
        self.finish_add_modifier(owner_id, mod_name, ref_name, ability, || cb_ctx, out, add_body_res, can_suspend)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn add_modifier_with_lifecycle(
        &mut self,
        owner_id: &str,
        mod_name: &str,
        ref_name: &str,
        life_time: Option<f64>,
        count: Option<i32>,
        max_layer: Option<i32>,
        is_layer_add: bool,
        halo_parent_uid: Option<u64>,
        is_halo: bool,
        resolved_dyn: FxHashMap<i32, f64>,
        custom_strings: FxHashMap<String, String>,
        life_step_immediately: bool,
        ctx: &ExecutionContext,
    ) -> Result<Option<u64>, String> {
        self.run_add_modifier(
            owner_id, mod_name, ref_name, life_time, count, max_layer, is_layer_add,
            halo_parent_uid, is_halo, resolved_dyn, custom_strings, life_step_immediately, ctx, false,
        ).map_err(Stop::error)
    }

    pub(crate) fn recompute_entity_blocked_commands(&mut self, entity_id: &str) {
        if entity_id.is_empty() || entity_id == "__LEVEL__" {
            return;
        }
        let Some(mut blocked) = self
            .get_entity(entity_id)
            .map(|e| e.static_blocked_command_types.clone())
        else {
            return;
        };
        let live_uids = self.modifier_engine.all_active_uids();
        for luid in live_uids {
            if let Some(m) = self.modifier_engine.get_modifier(luid) {
                if !m.destroyed {
                    if let Some(cmds) = m.attached_blocked_commands.get(entity_id) {
                        blocked.extend(cmds.iter().cloned());
                    }
                }
            }
        }
        if let Some(e) = self.get_entity_mut(entity_id) {
            e.blocked_command_types = blocked;
        }
    }

    pub fn destroy_modifier_with_lifecycle(&mut self, uid: u64) -> Result<(), String> {
        self.destroy_modifier_with_source(uid, ModifierDeathSource::Remove)
    }

    pub fn destroy_modifier_with_source(
        &mut self,
        uid: u64,
        source: ModifierDeathSource,
    ) -> Result<(), String> {
        self.run_destroy_modifier(uid, source, false).map_err(Stop::error)
    }

    pub(in crate::vm) fn run_destroy_modifier(
        &mut self, uid: u64, source: ModifierDeathSource, can_suspend: bool,
    ) -> RunResult {
        let has_listen_rem = self
            .modifier_engine
            .has_event_listeners("OnListenModifierRemove", None);
        let has_any_rem = self
            .modifier_engine
            .has_event_listeners("OnModifierRemove", None);
        let Some((
            prev_state,
            owner_id,
            caster_id,
            mod_name,
            ab_name,
            flags,
            is_single_block,
            status_type,
            child_uids,
            attached_departed,
            attached_departed_targets,
            attached_unselectable,
            attached_unselectable_targets,
            attached_unselectable_team_entries,
            enabled_negative_hp,
            enabled_negative_hp_targets,
            applied_lock_action_delay,
            stacked_weakness_targets,
            weak_res_targets,
            status_res_targets,
            had_shield,
            has_res_delta_prop,
            stacked_red_stance,
            attached_blocked_command_targets,
            on_destroy_tasks,
            need_rem_event,
            removed_echo_pt,
        )) = self.modifier_engine.get_modifier(uid).and_then(|m| {
            if m.state == ModifierState::Destroyed || m.destroyed || m.stats_detached {
                return None;
            }
            let prev_state = m.state;
            let need_rem = has_listen_rem
                || (has_any_rem
                    && self
                        .modifier_engine
                        .has_event_listeners("OnModifierRemove", Some(&m.owner_id)));
            let need_raw_multi = self.oracle.v2_modifier_oracle_enabled;
            let on_destroy_tasks: Vec<_> = self
                .bundle
                .lookup_instance_modifier(
                    m.def_id,
                    &m.name,
                    &m.reference_mod_name,
                    &m.ability_name,
                )
                .and_then(|def| def.callbacks_by_event.get("OnDestroy"))
                .map(|cbs| {
                    cbs.iter()
                        .map(|c| {
                            let raw = if need_raw_multi && c.tasks.len() >= 2 {
                                Some(std::sync::Arc::clone(&c.tasks))
                            } else {
                                None
                            };
                            (c.cb_idx, std::sync::Arc::clone(&c.compiled_tasks), raw)
                        })
                        .collect()
                })
                .unwrap_or_default();
            let removed_echo_pt = if m.behavior_flags.contains("ElationEchoPoint") {
                let echo_hash = dotnet_hash("ElationEchoPoint");
                m.dynamic_values
                    .get(&echo_hash)
                    .copied()
                    .or_else(|| m.properties.get("ElationEchoPoint").copied())
                    .unwrap_or(0.0)
                    .max(0.0)
            } else {
                0.0
            };
            Some((
                prev_state,
                m.owner_id.clone(),
                m.caster_id.clone(),
                m.name.clone(),
                m.ability_name.clone(),
                if need_rem {
                    m.behavior_flags.iter().cloned().collect::<Vec<_>>()
                } else {
                    Vec::new()
                },
                m.behavior_flags.contains("SingleBlock"),
                if need_rem {
                    m.status_type.clone()
                } else {
                    String::new()
                },
                if m.sub_modifier_links.is_empty() {
                    VecDeque::new()
                } else {
                    m.sub_modifier_links
                        .iter()
                        .map(|(_, _, cuid)| *cuid)
                        .collect::<VecDeque<_>>()
                },
                m.attached_departed,
                if m.attached_departed_targets.is_empty() {
                    Vec::new()
                } else {
                    m.attached_departed_targets.iter().cloned().collect::<Vec<_>>()
                },
                m.attached_unselectable,
                if m.attached_unselectable_targets.is_empty() {
                    Vec::new()
                } else {
                    m.attached_unselectable_targets
                        .iter()
                        .cloned()
                        .collect::<Vec<_>>()
                },
                m.attached_unselectable_team_entries.clone(),
                m.enabled_negative_hp,
                if m.enabled_negative_hp_targets.is_empty() {
                    Vec::new()
                } else {
                    m.enabled_negative_hp_targets.iter().cloned().collect::<Vec<_>>()
                },
                m.applied_lock_action_delay,
                if m.stacked_weaknesses.is_empty() {
                    Vec::new()
                } else {
                    m.stacked_weaknesses.keys().cloned().collect::<Vec<_>>()
                },
                if m.weak_resistance_deltas.is_empty() {
                    Vec::new()
                } else {
                    m.weak_resistance_deltas.keys().cloned().collect::<Vec<_>>()
                },
                if m.stacked_status_resistance.is_empty() {
                    Vec::new()
                } else {
                    m.stacked_status_resistance.keys().cloned().collect::<Vec<_>>()
                },
                m.shield_value > 0.0,
                !m.properties.is_empty()
                    && m.properties.keys().any(|k| {
                        crate::vm::modifier_engine::element_resistance_delta_prop(k).is_some()
                    }),
                m.stacked_red_stance,
                if m.attached_blocked_commands.is_empty() {
                    Vec::new()
                } else {
                    m.attached_blocked_commands.keys().cloned().collect::<Vec<_>>()
                },
                on_destroy_tasks,
                need_rem,
                removed_echo_pt,
            ))
        })
        else {
            return Ok(());
        };
        if let Some(m) = self.modifier_engine.by_uid.get_mut(&uid) {
            m.death_source = source;
            m.state = ModifierState::Destroyed;
        }
        let mut state = DestroyModifier {
            step: DestroyStep::Children,
            uid,
            prev_state,
            owner_id,
            caster_id,
            mod_name,
            ab_name,
            flags,
            is_single_block,
            status_type,
            child_uids,
            dep_uids: VecDeque::new(),
            attached_departed,
            attached_departed_targets,
            departed_returned: VecDeque::new(),
            attached_unselectable,
            attached_unselectable_targets,
            attached_unselectable_team_entries,
            enabled_negative_hp,
            enabled_negative_hp_targets,
            applied_lock_action_delay,
            stacked_weakness_targets,
            weak_res_targets,
            status_res_targets,
            had_shield,
            has_res_delta_prop,
            stacked_red_stance,
            attached_blocked_command_targets,
            need_rem_event,
            removed_echo_pt,
            had_dirty_hp: false,
            had_base_speed: false,
            saved_single_block_tdr: None,
            old_max: 0.0,
        };
        if !on_destroy_tasks.is_empty() {
            let custom_strings = self
                .modifier_engine
                .get_modifier_mut_preserving_flags(uid)
                .map(|m| {
                    m.stats_detached = true;
                    if state.prev_state == ModifierState::Active {
                        m.destroy_reentry_depth = m.destroy_reentry_depth.saturating_add(1);
                    }
                    m.custom_strings.clone()
                })
                .unwrap_or_default();
            let mut d_ctx = ExecutionContext::new(&state.caster_id, &state.ab_name);
            d_ctx.modifier_owner_id = Some(state.owner_id.clone());
            d_ctx.modifier_uid = Some(uid);
            d_ctx.custom_strings = custom_strings;
            state.step = DestroyStep::AfterOnDestroy;
            let res = self.run_single_callbacks(on_destroy_tasks.into_iter(), &mut d_ctx, can_suspend);
            if let Err(Stop::Paused(mut p)) = res {
                p.push_destroy_modifier(state);
                return Err(Stop::Paused(p));
            }
            return self.resume_destroy_modifier(state, None, res, can_suspend);
        }
        self.resume_destroy_modifier(state, None, Ok(()), can_suspend)
    }

    fn run_check_property_changes(
        &mut self,
        changed_owner: Option<&str>,
        can_suspend: bool,
    ) -> RunResult {
        if can_suspend && self.apc_defer_depth == 0 {
            self.run_property_changes(changed_owner, true)
        } else {
            self.check_property_changes(changed_owner).map_err(Stop::Error)
        }
    }

    fn resume_destroy_modifier(
        &mut self,
        mut state: DestroyModifier,
        mut ctx: Option<&mut ExecutionContext>,
        result: RunResult,
        can_suspend: bool,
    ) -> RunResult {
        if matches!(state.step, DestroyStep::AfterOnDestroy) {
            if state.prev_state == ModifierState::Active {
                if let Some(m) = self.modifier_engine.by_uid.get_mut(&state.uid) {
                    m.destroy_reentry_depth = m.destroy_reentry_depth.saturating_sub(1);
                }
            }
            result?;
            state.step = DestroyStep::Children;
        } else {
            result?;
        }
        loop {
            match state.step {
                DestroyStep::AfterOnDestroy => {
                    return Err(Stop::Error("unexpected AfterOnDestroy continuation step".into()));
                }
                DestroyStep::Children => {
                    while let Some(child_uid) = state.child_uids.pop_front() {
                        if child_uid != state.uid {
                            let res = self.run_destroy_modifier(
                                child_uid,
                                ModifierDeathSource::Remove,
                                can_suspend,
                            );
                            if let Err(Stop::Paused(mut p)) = res {
                                p.push_destroy_modifier(state);
                                return Err(Stop::Paused(p));
                            }
                            res?;
                        }
                    }
                    // Cascade AdditionConfig.DependencyOnRemove via full lifecycle so OnDestroy,
                    // damage_res/weakness recomputation, and OnModifierRemove run on dependent modifiers.
                    state.dep_uids = if !self.modifier_engine.has_other_active_modifier(
                        &state.owner_id,
                        &state.mod_name,
                        state.uid,
                        true,
                    ) {
                        self.modifier_engine
                            .collect_dependency_on_remove_uids(
                                &state.owner_id,
                                &state.mod_name,
                                state.uid,
                                true,
                            )
                            .into()
                    } else {
                        VecDeque::new()
                    };
                    state.step = DestroyStep::Dependencies;
                }
                DestroyStep::Dependencies => {
                    if let Some(du) = state.dep_uids.pop_front() {
                        let res = self.run_destroy_modifier(
                            du,
                            ModifierDeathSource::Remove,
                            can_suspend,
                        );
                        if let Err(Stop::Paused(mut p)) = res {
                            p.push_destroy_modifier(state);
                            return Err(Stop::Paused(p));
                        }
                        res?;
                        continue;
                    }
                    let (had_dirty_hp, had_base_speed, had_extra_sp_cap, saved_single_block_tdr) = self
                        .modifier_engine
                        .get_modifier(state.uid)
                        .map(|m| {
                            (
                                m.properties.contains_key("DirtyHPRatio"),
                                m.properties.contains_key("BaseSpeed"),
                                m.properties
                                    .get("MaxExtraSpecialSP")
                                    .is_some_and(|&v| v > 0.0),
                                m.saved_toughness_dmg_reduction,
                            )
                        })
                        .unwrap_or((false, false, false, None));
                    let is_virtual_owner =
                        state.owner_id == "__LEVEL__" || state.owner_id == "__LIGHT_TEAM__";
                    let old_max = if is_virtual_owner {
                        0.0
                    } else {
                        self.calculate_entity_stat(&state.owner_id, StatType::MaxHpPercent, false, None)
                    };
                    state.had_dirty_hp = had_dirty_hp;
                    state.had_base_speed = had_base_speed;
                    state.saved_single_block_tdr = saved_single_block_tdr;
                    state.old_max = old_max;
                    self.modifier_engine.destroy_modifier(&self.bundle, state.uid);
                    state.step = DestroyStep::PostCommit;
                    if had_extra_sp_cap {
                        let cap = self
                            .modifier_engine
                            .get_modifier_property_sum(&state.owner_id, "MaxExtraSpecialSP");
                        // As in ModifyProperty, only a positive remaining maximum bounds the pool.
                        if cap > 0.0 {
                            if let Some(e) = self
                                .get_entity_mut(&state.owner_id)
                                .filter(|e| e.extra_special_sp > cap)
                            {
                                e.extra_special_sp = cap;
                                let res = self.run_check_property_changes(
                                    Some(&state.owner_id),
                                    can_suspend,
                                );
                                if let Err(Stop::Paused(mut p)) = res {
                                    p.push_destroy_modifier(state);
                                    return Err(Stop::Paused(p));
                                }
                                res?;
                            }
                        }
                    }
                }
                DestroyStep::PostCommit => {
                    if state.owner_id != "__LEVEL__" && state.is_single_block {
                        let has_other_lock = self
                            .modifier_engine
                            .owner_modifier_uids_slice(&state.owner_id, None)
                            .iter()
                            .any(|&u| {
                                u != state.uid
                                    && self.modifier_engine.get_modifier(u).is_some_and(|m| {
                                        !m.destroyed
                                            && (m.behavior_flags.contains("MuteBreak")
                                                || m.behavior_flags.contains("SingleBlock"))
                                    })
                            });
                        if let Some(e) = self.get_entity_mut(&state.owner_id) {
                            e.barrier_guarded = false;
                            if !has_other_lock {
                                e.toughness_locked = false;
                            }
                            if let Some(s_tdr) = state.saved_single_block_tdr {
                                e.toughness_dmg_reduction = s_tdr;
                            }
                        }
                    }
                    if self.entities.iter().any(|e| !e.locked_hp_thresholds.is_empty()) {
                        let mod_lock_key = format!("__lock_hp_mod_{}", state.uid);
                        for e in &mut self.entities {
                            if !e.locked_hp_thresholds.is_empty() {
                                e.locked_hp_thresholds.remove(&mod_lock_key);
                            }
                        }
                    }
                    if state.attached_departed && !state.attached_departed_targets.is_empty() {
                        let live_uids = self.modifier_engine.all_active_uids();
                        let mut newly_returned = VecDeque::new();
                        for tid in std::mem::take(&mut state.attached_departed_targets) {
                            let still_held = live_uids.iter().any(|&luid| {
                                self.modifier_engine.get_modifier(luid).is_some_and(|m| {
                                    m.attached_departed
                                        && m.attached_departed_targets.contains(&tid)
                                })
                            });
                            if !still_held {
                                if let Some(e) = self.get_entity_mut(&tid) {
                                    if !e.static_departed && e.is_departed {
                                        e.is_departed = false;
                                        if e.distance_remaining >= 1e11 {
                                            if let Some(saved) =
                                                e.saved_distance_before_departed.take()
                                            {
                                                e.distance_remaining = saved;
                                            }
                                        }
                                        newly_returned.push_back(tid);
                                    }
                                }
                            }
                        }
                        if !newly_returned.is_empty() {
                            self.mark_entities_dirty();
                            self.sync_views_fast();
                            state.departed_returned = newly_returned;
                        }
                    }
                    state.step = DestroyStep::Departed;
                }
                DestroyStep::Departed => {
                    if let Some(tid) = state.departed_returned.pop_front() {
                        let mut dctx = ExecutionContext::new(&tid, "");
                        dctx.param_entity_id = Some(tid.clone());
                        state.step = DestroyStep::DepartedListen;
                        let res = self.run_event(
                            "OnDepartedEnd",
                            Some(&tid),
                            None,
                            &mut dctx,
                            can_suspend,
                        );
                        if let Err(Stop::Paused(mut p)) = res {
                            p.push_destroy_modifier(state);
                            return Err(Stop::Paused(p));
                        }
                        res?;
                        state.step = DestroyStep::Departed;
                        let res = self.run_event(
                            "OnListenDepartedEnd",
                            None,
                            None,
                            &mut dctx,
                            can_suspend,
                        );
                        if let Err(Stop::Paused(mut p)) = res {
                            p.push_destroy_modifier(state);
                            return Err(Stop::Paused(p));
                        }
                        res?;
                        continue;
                    }
                    state.step = DestroyStep::AfterDeparted;
                }
                DestroyStep::DepartedListen => {
                    state.step = DestroyStep::Departed;
                    let dctx = ctx
                        .take()
                        .ok_or_else(|| Stop::Error("missing context for OnListenDepartedEnd".into()))?;
                    let res = self.run_event(
                        "OnListenDepartedEnd",
                        None,
                        None,
                        dctx,
                        can_suspend,
                    );
                    if let Err(Stop::Paused(mut p)) = res {
                        p.push_destroy_modifier(state);
                        return Err(Stop::Paused(p));
                    }
                    res?;
                }
                DestroyStep::AfterDeparted => {
                    if state.attached_unselectable && !state.attached_unselectable_targets.is_empty() {
                        let live_uids = self.modifier_engine.all_active_uids();
                        for tid in std::mem::take(&mut state.attached_unselectable_targets) {
                            let still_held = live_uids.iter().any(|&luid| {
                                self.modifier_engine.get_modifier(luid).is_some_and(|m| {
                                    m.attached_unselectable
                                        && m.attached_unselectable_targets.contains(&tid)
                                })
                            });
                            if !still_held {
                                if let Some(e) = self.get_entity_mut(&tid) {
                                    if !e.static_unselectable {
                                        e.is_unselectable = false;
                                    }
                                }
                            }
                        }
                    }
                    if !state.attached_unselectable_team_entries.is_empty() {
                        let live_uids = self.modifier_engine.all_active_uids();
                        for (tid, team) in
                            std::mem::take(&mut state.attached_unselectable_team_entries)
                        {
                            let still_held = live_uids.iter().any(|&luid| {
                                self.modifier_engine.get_modifier(luid).is_some_and(|m| {
                                    m.attached_unselectable_team_entries
                                        .iter()
                                        .any(|(mtid, mteam)| mtid == &tid && mteam == &team)
                                })
                            });
                            if !still_held {
                                if let Some(e) = self.get_entity_mut(&tid) {
                                    if !e.static_unselectable_by_teams.contains(&team) {
                                        e.unselectable_by_teams.remove(&team);
                                    }
                                }
                                self.mark_views_dirty();
                            }
                        }
                    }
                    if !state.attached_blocked_command_targets.is_empty() {
                        for tid in std::mem::take(&mut state.attached_blocked_command_targets) {
                            self.recompute_entity_blocked_commands(&tid);
                        }
                    }
                    if state.enabled_negative_hp && !state.enabled_negative_hp_targets.is_empty() {
                        let live_uids = self.modifier_engine.all_active_uids();
                        for tid in std::mem::take(&mut state.enabled_negative_hp_targets) {
                            let still_held = live_uids.iter().any(|&luid| {
                                self.modifier_engine.get_modifier(luid).is_some_and(|m| {
                                    m.enabled_negative_hp
                                        && m.enabled_negative_hp_targets.contains(&tid)
                                })
                            });
                            if !still_held {
                                if let Some(e) = self.get_entity_mut(&tid) {
                                    e.negative_hp_enabled = false;
                                }
                            }
                        }
                    }
                    if state.applied_lock_action_delay {
                        let still_locked = self
                            .modifier_engine
                            .owner_modifier_uids_slice(&state.owner_id, None)
                            .iter()
                            .any(|&luid| {
                                self.modifier_engine
                                    .get_modifier(luid)
                                    .is_some_and(|m| !m.destroyed && m.applied_lock_action_delay)
                            });
                        if !still_locked {
                            if let Some(e) = self.get_entity_mut(&state.owner_id) {
                                e.action_delay_locked = false;
                                e.action_delay_lock_whitelist.clear();
                                e.action_delay_lock_allow_redirect_decrease = false;
                                e.action_delay_lock_allow_redirect_increase = false;
                            }
                        }
                    }
                    for tid in &state.stacked_weakness_targets {
                        self.recompute_entity_weaknesses(tid, true);
                    }
                    for tid in &state.weak_res_targets {
                        self.recompute_entity_damage_res(tid);
                    }
                    if state.has_res_delta_prop && !state.weak_res_targets.contains(&state.owner_id) {
                        self.recompute_entity_damage_res(&state.owner_id);
                    }
                    if state.had_dirty_hp {
                        if let Some(lost) = self.apply_dirty_hp_ratio(&state.owner_id) {
                            let mut hp_ctx = ExecutionContext::new(state.owner_id.clone(), "");
                            hp_ctx.change_value = -lost;
                            state.step = DestroyStep::DirtyHpListen(lost);
                            let res = self.run_event(
                                "OnHPChange",
                                Some(&state.owner_id),
                                None,
                                &mut hp_ctx,
                                can_suspend,
                            );
                            if let Err(Stop::Paused(mut p)) = res {
                                p.push_destroy_modifier(state);
                                return Err(Stop::Paused(p));
                            }
                            res?;
                            continue;
                        }
                    }
                    state.step = DestroyStep::AfterDirtyHp;
                }
                DestroyStep::DirtyHpListen(lost) => {
                    let mut listen_ctx = ExecutionContext::new(state.owner_id.clone(), "");
                    listen_ctx.param_entity_id = Some(state.owner_id.clone());
                    listen_ctx.change_value = -lost;
                    state.step = DestroyStep::AfterDirtyHp;
                    let res = self.run_event(
                        "OnListenHPChange",
                        None,
                        None,
                        &mut listen_ctx,
                        can_suspend,
                    );
                    if let Err(Stop::Paused(mut p)) = res {
                        p.push_destroy_modifier(state);
                        return Err(Stop::Paused(p));
                    }
                    res?;
                }
                DestroyStep::AfterDirtyHp => {
                    if state.had_base_speed {
                        self.recompute_countdown_base_speed(&state.owner_id);
                    }
                    for tid in &state.status_res_targets {
                        self.recompute_entity_debuff_resist(tid);
                    }
                    if state.had_shield {
                        self.sync_entity_shield(&state.owner_id);
                    }
                    if state.stacked_red_stance.0 > 0.0 || state.stacked_red_stance.1 > 0 {
                        if let Some(e) = self.get_entity_mut(&state.owner_id) {
                            e.max_red_stance =
                                (e.max_red_stance - state.stacked_red_stance.0).max(0.0);
                            e.base_red_stance_count =
                                (e.base_red_stance_count - state.stacked_red_stance.1).max(0);
                            e.red_stance_count =
                                e.red_stance_count.min(e.base_red_stance_count);
                            if e.max_red_stance <= 0.0 {
                                e.current_red_stance = 0.0;
                                e.red_stance_active = false;
                            } else {
                                e.current_red_stance =
                                    e.current_red_stance.min(e.max_red_stance);
                            }
                        }
                    }
                    let is_virtual_owner =
                        state.owner_id == "__LEVEL__" || state.owner_id == "__LIGHT_TEAM__";
                    if !is_virtual_owner {
                        self.sync_entity_hp_after_max_hp_change(
                            &state.owner_id,
                            state.old_max,
                            true,
                        );
                    }
                    if state.need_rem_event {
                        let caster_id = std::mem::take(&mut state.caster_id);
                        let mut rem_ctx = ExecutionContext::new(&caster_id, &state.ab_name);
                        rem_ctx.param_entity_id = Some(state.owner_id.clone());
                        rem_ctx.param_entity2_id = Some(caster_id);
                        rem_ctx.callback_modifier_name = std::mem::take(&mut state.mod_name);
                        rem_ctx.callback_behavior_flags = std::mem::take(&mut state.flags);
                        rem_ctx.callback_status_type = std::mem::take(&mut state.status_type);
                        rem_ctx.callback_modifier_uid = Some(state.uid);
                        state.step = DestroyStep::ListenModifierRemove;
                        let res = self.run_event(
                            "OnModifierRemove",
                            Some(&state.owner_id),
                            None,
                            &mut rem_ctx,
                            can_suspend,
                        );
                        if let Err(Stop::Paused(mut p)) = res {
                            p.push_destroy_modifier(state);
                            return Err(Stop::Paused(p));
                        }
                        res?;
                        state.step = DestroyStep::EchoRemove;
                        let res = self.run_event(
                            "OnListenModifierRemove",
                            None,
                            None,
                            &mut rem_ctx,
                            can_suspend,
                        );
                        if let Err(Stop::Paused(mut p)) = res {
                            p.push_destroy_modifier(state);
                            return Err(Stop::Paused(p));
                        }
                        res?;
                    } else {
                        state.step = DestroyStep::EchoRemove;
                    }
                }
                DestroyStep::ListenModifierRemove => {
                    state.step = DestroyStep::EchoRemove;
                    let rem_ctx = ctx
                        .take()
                        .ok_or_else(|| {
                            Stop::Error("missing context for OnListenModifierRemove".into())
                        })?;
                    let res = self.run_event(
                        "OnListenModifierRemove",
                        None,
                        None,
                        rem_ctx,
                        can_suspend,
                    );
                    if let Err(Stop::Paused(mut p)) = res {
                        p.push_destroy_modifier(state);
                        return Err(Stop::Paused(p));
                    }
                    res?;
                }
                DestroyStep::EchoRemove => {
                    state.step = DestroyStep::PropertyChanges;
                    if state.removed_echo_pt > 0.0
                        && self
                            .modifier_engine
                            .has_event_listeners("OnListenElationEchoPointBuffRemove", None)
                    {
                        let mut echo_ctx = ExecutionContext::new(&state.owner_id, &state.ab_name);
                        echo_ctx.param_entity_id = Some(state.owner_id.clone());
                        echo_ctx.change_value = state.removed_echo_pt;
                        let res = self.run_event(
                            "OnListenElationEchoPointBuffRemove",
                            None,
                            None,
                            &mut echo_ctx,
                            can_suspend,
                        );
                        if let Err(Stop::Paused(mut p)) = res {
                            p.push_destroy_modifier(state);
                            return Err(Stop::Paused(p));
                        }
                        res?;
                    }
                }
                DestroyStep::PropertyChanges => {
                    return self.run_check_property_changes(Some(&state.owner_id), can_suspend);
                }
            }
        }
    }

    pub fn tick_life_step_with_lifecycle(
        &mut self,
        moment: &str,
        actor_id: &str,
    ) -> Result<(), String> {
        let expired = self.modifier_engine.collect_expired_life_step(
            moment,
            actor_id,
            self.current_turn_id,
        );
        for uid in expired {
            self.destroy_modifier_with_source(uid, ModifierDeathSource::LifeStep)?;
        }
        Ok(())
    }

    /// Official single-loop `ProcessOnLevelTurnEnd` (0x18FCA87C0) combined with
    /// `TurnBasedModifierInstance::OnTurnEnd` (0xFCE79C0) and `_ModifierLifeStep` (0xFCE73C0):
    /// forward-iterates `actor_id`'s modifiers, gating dead/unstaged entities on
    /// `keep_active_when_unstage` (+0x2AD); for each modifier, ticks `TurnEnd` lifetime first
    /// (destroying with `LifeStep` and immediately invoking `make_limbo_entities_die` if Limbo
    /// queues are non-empty), then dispatches that modifier's own `OnTurnEnd` callback.
    pub fn process_on_level_turn_end(
        &mut self,
        actor_id: &str,
        te_ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.modifier_engine
            .mark_turn_end_ticked(actor_id, self.current_turn_id);
        let entity_alive = self
            .get_entity(actor_id)
            .is_some_and(|e| e.current_hp > 0.0 || e.is_infinite_hp);
        let uids = self.modifier_engine.get_owner_modifier_uids(actor_id, None);
        for uid in uids {
            let (is_active, keep_unstage, should_tick_life) = {
                let Some(m) = self.modifier_engine.get_modifier(uid) else {
                    continue;
                };
                if m.destroyed || m.state != ModifierState::Active {
                    continue;
                }
                let tick = (m.life_step_moment.is_empty() || m.life_step_moment == "TurnEnd")
                    && m.life_time.is_some_and(|lt| lt >= 0.0);
                (true, m.keep_active_when_unstage, tick)
            };
            if !is_active || (!entity_alive && !keep_unstage) {
                continue;
            }
            if should_tick_life && !self.modifier_engine.consume_skip_turn_end(uid) {
                let expired = if let Some(m) = self.modifier_engine.by_uid.get_mut(&uid) {
                    if let Some(lt) = m.life_time {
                        let new_lt = lt - 1.0;
                        m.life_time = Some(new_lt);
                        new_lt <= 0.0
                    } else {
                        false
                    }
                } else {
                    false
                };
                if expired {
                    self.destroy_modifier_with_source(uid, ModifierDeathSource::LifeStep)?;
                    if !self.pending_limbo_after_dying.is_empty()
                        || !self.pending_dying_entities.is_empty()
                    {
                        self.make_limbo_entities_die()?;
                    }
                }
            }
            let mctx_info = self.modifier_engine.get_modifier(uid).and_then(|m| {
                if m.destroyed || m.state != ModifierState::Active {
                    None
                } else {
                    Some((
                        m.caster_id.clone(),
                        m.ability_name.clone(),
                        m.owner_id.clone(),
                    ))
                }
            });
            if let Some((caster_id, ability_name, owner_id)) = mctx_info {
                let mut mctx = LazyCell::new(|| {
                    let mut mctx = te_ctx.clone();
                    mctx.caster_id = caster_id;
                    mctx.ability_name = ability_name;
                    mctx.modifier_owner_id = Some(owner_id);
                    mctx.modifier_uid = Some(uid);
                    mctx
                });
                self.dispatch_single_modifier_event(uid, "OnTurnEnd", &mut mctx, false).map_err(Stop::error)?;
            }
        }
        self.modifier_engine.destroyed_dyn_cache.clear();
        Ok(())
    }


    /// Recompute an entity's effective weakness list and toughness lock from its base weaknesses
    /// and all active modifiers' `stacked_weaknesses` declarations (matches Python `ModifierEngine.recompute_entity_weaknesses`).
    pub fn recompute_entity_weaknesses(&mut self, entity_id: &str, unlock_if_unprotected: bool) {
        if entity_id.is_empty() || entity_id == "__LEVEL__" {
            return;
        }
        let base_weaknesses: Vec<String> = {
            let Some(e) = self.get_entity_mut(entity_id) else {
                return;
            };
            if e.base_weaknesses.is_none() {
                e.base_weaknesses = Some(e.weaknesses.clone());
            }
            e.base_weaknesses.clone().unwrap_or_default()
        };
        let mut cur = base_weaknesses;
        let mut mods: Vec<(u64, Vec<(String, Vec<String>)>)> = self
            .modifier_engine
            .all_active_uids()
            .into_iter()
            .filter_map(|uid| {
                let m = self.modifier_engine.get_modifier(uid)?;
                if m.destroyed {
                    return None;
                }
                let ops = m.stacked_weaknesses.get(entity_id)?;
                Some((m.spawn_order, ops.clone()))
            })
            .collect();
        mods.sort_by_key(|(so, _)| *so);
        let mut has_protected: Option<bool> = None;
        let mut protected_elems: FxHashSet<String> = FxHashSet::default();
        for (_, ops) in mods {
            for (op, elems) in ops {
                match op.as_str() {
                    "Override" => {
                        cur = elems;
                    }
                    "Attach" | "Add" => {
                        for el in elems {
                            if !cur.contains(&el) {
                                cur.push(el);
                            }
                        }
                    }
                    "Remove" | "Clear" | "ClearAttach" => {
                        cur.retain(|el| !elems.contains(el));
                    }
                    "Protected" => {
                        has_protected = Some(true);
                        for el in elems {
                            protected_elems.insert(el);
                        }
                    }
                    "ClearProtected" => {
                        has_protected = Some(false);
                        if elems.is_empty() {
                            protected_elems.clear();
                        } else {
                            for el in &elems {
                                protected_elems.remove(el);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        let has_flag_lock = self
            .modifier_engine
            .owner_modifier_uids_slice(entity_id, None)
            .iter()
            .any(|&uid| {
                self.modifier_engine.get_modifier(uid).is_some_and(|m| {
                    !m.destroyed
                        && (m.behavior_flags.contains("MuteBreak")
                            || m.behavior_flags.contains("SingleBlock"))
                })
            });
        if let Some(e) = self.get_entity_mut(entity_id) {
            e.weaknesses = cur;
            e.protected_weaknesses = protected_elems;
            if has_protected == Some(true) {
                e.toughness_locked = true;
            } else if has_protected == Some(false) || unlock_if_unprotected {
                if !has_flag_lock {
                    e.toughness_locked = false;
                }
            }
        }
        self.mark_views_dirty();
    }

    fn apply_dirty_hp_ratio(&mut self, owner_id: &str) -> Option<f64> {
        let (is_enemy, is_infinite_hp, old_hp) = self
            .get_entity(owner_id)
            .map(|e| (e.is_enemy, e.is_infinite_hp, e.current_hp))?;
        if is_enemy && is_infinite_hp {
            // Training dummies ignore Elation debt / DirtyHPRatio max-HP clamping.
            return None;
        }
        if !is_enemy && self.modifier_engine.has_behavior_flag(owner_id, "ImmuneDebuff", None) {
            return None;
        }
        let total_dirty = self
            .modifier_engine
            .get_modifier_property_sum(owner_id, "DirtyHPRatio");
        let new_lock = total_dirty.clamp(0.0, 1.0);
        let max_hp = self.calculate_entity_stat(owner_id, StatType::MaxHpPercent, false, None);
        let mut enemy_clamped = false;
        if let Some(e) = self.get_entity_mut(owner_id) {
            e.hp_lock_ratio = new_lock;
            if !is_enemy {
                e.clamp_hp(max_hp);
            } else if old_hp > 1.0 {
                let cap = e.effective_hp_cap(max_hp).max(1.0);
                if e.current_hp > cap {
                    e.current_hp = cap;
                    enemy_clamped = true;
                }
            }
        }
        if enemy_clamped {
            self.sync_hp_shared_subtargets(owner_id);
        }
        if !is_enemy {
            let new_hp = self
                .get_entity(owner_id)
                .map(|e| e.current_hp)
                .unwrap_or(old_hp);
            let lost = old_hp - new_hp;
            if lost > 1e-6 {
                return Some(lost);
            }
        }
        None
    }

    /// Recompute an entity's elemental `damage_res` from its base `damage_res`,
    /// all active modifiers' `weak_resistance_deltas`, and owner `*ResistanceDelta` properties.
    #[inline(never)]
    pub fn recompute_dirty_hp_ratio(&mut self, owner_id: &str) -> Result<(), String> {
        if let Some(lost) = self.apply_dirty_hp_ratio(owner_id) {
            self.emit_hp_change(owner_id, -lost, None, "", false)?;
        }
        Ok(())
    }

    pub fn apply_speed_override_side_effect(&mut self, owner_id: &str, val: f64) {
        if owner_id.is_empty() || owner_id == "__LEVEL__" || owner_id == "__LIGHT_TEAM__" {
            return;
        }
        if val.abs() < 1e-12 {
            return;
        }
        if let Some(e) = self.get_entity_mut(owner_id) {
            e.base_speed = val;
            if val <= 0.0 {
                e.distance_remaining = 1e12;
            }
        }
    }

    pub fn recompute_countdown_base_speed(&mut self, owner_id: &str) {
        if owner_id.is_empty() || owner_id == "__LEVEL__" || owner_id == "__LIGHT_TEAM__" {
            return;
        }
        let Some((can_recompute, init_ov)) = self
            .get_entity(owner_id)
            .map(|e| (e.is_countdown || e.is_battle_event, e.initial_override_base_speed))
        else {
            return;
        };
        if !can_recompute {
            return;
        }
        let stacked = self
            .modifier_engine
            .get_modifier_property_sum(owner_id, "BaseSpeed");
        if stacked > 0.0 || init_ov > 0.0 {
            if let Some(e) = self.get_entity_mut(owner_id) {
                e.base_speed = (init_ov + stacked).max(1.0);
            }
        }
    }

    pub fn recompute_entity_damage_res(&mut self, entity_id: &str) {
        if entity_id.is_empty() || entity_id == "__LEVEL__" {
            return;
        }
        let (base_res, is_enemy, base_weak): (FxHashMap<String, f64>, bool, Vec<String>) = {
            let Some(e) = self.get_entity_mut(entity_id) else {
                return;
            };
            if e.base_damage_res.is_none() {
                e.base_damage_res = Some(e.damage_res.clone());
            }
            let bw = e
                .base_weaknesses
                .clone()
                .unwrap_or_else(|| e.weaknesses.clone());
            (e.base_damage_res.clone().unwrap_or_default(), e.is_enemy, bw)
        };
        let default_res_for = |elem: &str| -> f64 {
            if !is_enemy {
                0.0
            } else if base_weak.iter().any(|w| normalize_element(w) == elem) {
                0.0
            } else {
                0.20
            }
        };
        let mut res = base_res;
        let mut mods: Vec<(u64, u64)> = self
            .modifier_engine
            .all_active_uids()
            .into_iter()
            .filter_map(|uid| {
                let m = self.modifier_engine.get_modifier(uid)?;
                if m.destroyed {
                    return None;
                }
                Some((m.spawn_order, uid))
            })
            .collect();
        mods.sort_by_key(|(so, _)| *so);
        for (_, uid) in mods {
            let Some(m) = self.modifier_engine.get_modifier(uid) else {
                continue;
            };
            if let Some(deltas) = m.weak_resistance_deltas.get(entity_id) {
                for (stype, elem, val) in deltas {
                    if stype == "Delta" {
                        let d = default_res_for(elem);
                        *res.entry(elem.clone()).or_insert(d) += *val;
                    } else {
                        res.insert(elem.clone(), *val);
                    }
                }
            }
            if m.owner_id == entity_id {
                for (prop_name, &pval) in &m.properties {
                    if let Some(elem) = crate::vm::modifier_engine::element_resistance_delta_prop(prop_name) {
                        let d = default_res_for(elem);
                        *res.entry(elem.to_string()).or_insert(d) += pval;
                    }
                }
            }
        }
        if let Some(e) = self.get_entity_mut(entity_id) {
            e.damage_res = res;
        }
    }

    /// Recompute an entity's `debuff_resist` from its base `debuff_resist` and
    /// all active modifiers' `stacked_status_resistance` declarations.
    pub fn recompute_entity_debuff_resist(&mut self, entity_id: &str) {
        if entity_id.is_empty() || entity_id == "__LEVEL__" {
            return;
        }
        let base_res: FxHashMap<String, f64> = {
            let Some(e) = self.get_entity_mut(entity_id) else {
                return;
            };
            if e.base_debuff_resist.is_none() {
                e.base_debuff_resist = Some(e.debuff_resist.clone());
            }
            e.base_debuff_resist.clone().unwrap_or_default()
        };
        let mut res = base_res;
        let mut mods: Vec<(u64, Vec<(String, f64)>)> = self
            .modifier_engine
            .all_active_uids()
            .into_iter()
            .filter_map(|uid| {
                let m = self.modifier_engine.get_modifier(uid)?;
                if m.destroyed {
                    return None;
                }
                let entries = m.stacked_status_resistance.get(entity_id)?;
                Some((m.spawn_order, entries.clone()))
            })
            .collect();
        mods.sort_by_key(|(so, _)| *so);
        for (_, entries) in mods {
            for (flag, val) in entries {
                if !flag.is_empty() {
                    *res.entry(flag).or_insert(0.0) += val;
                }
            }
        }
        if let Some(e) = self.get_entity_mut(entity_id) {
            e.debuff_resist = res;
        }
    }


    /// Proportionally scale `current_hp` when an entity's `MaxHP` changes due to
    /// modifier add/remove or `StackProperty`/`ModifyProperty` (matches `simulator/status.py`).
    pub(crate) fn sync_entity_hp_after_max_hp_change(
        &mut self,
        entity_id: &str,
        old_max: f64,
        is_removal: bool,
    ) {
        if old_max <= 0.0 || !old_max.is_finite() {
            return;
        }
        let new_max = self.calculate_entity_stat(entity_id, StatType::MaxHpPercent, false, None);
        if !new_max.is_finite() || (new_max - old_max).abs() < 1e-9 {
            return;
        }
        let Some(e) = self.get_entity_mut(entity_id) else {
            return;
        };
        if !is_removal {
            if new_max > old_max && e.current_hp > 0.0 {
                e.current_hp = (e.current_hp * (new_max / old_max)).min(new_max);
            } else if new_max < old_max {
                if !e.is_countdown && e.current_hp > 0.0 {
                    e.current_hp = (e.current_hp * (new_max / old_max)).min(new_max).max(1.0);
                } else {
                    e.current_hp = e.current_hp.min(new_max);
                }
            }
        } else if !e.is_countdown && new_max > 0.0 && new_max < old_max && e.current_hp > 1.0 {
            e.current_hp = (e.current_hp * (new_max / old_max)).min(new_max).max(1.0);
        } else if new_max > 0.0 && e.current_hp > new_max {
            e.current_hp = new_max;
        }
    }

    /// Initialize `OnDynamicValueChange` range states for a newly created modifier
    /// and fire `OnEnterRange` if its current value is already in range.
    pub(crate) fn init_dynamic_value_ranges(&mut self, uid: u64) -> Result<(), String> {
        let Some((owner_id, caster_id, ability_name, dvc_list)) = self
            .modifier_engine
            .get_modifier(uid)
            .and_then(|m| {
                let def = self.bundle.lookup_instance_modifier(
                    m.def_id,
                    &m.name,
                    &m.reference_mod_name,
                    &m.ability_name,
                )?;
                if def.on_dynamic_value_change.is_empty() {
                    return None;
                }
                Some((
                    m.owner_id.clone(),
                    m.caster_id.clone(),
                    m.ability_name.clone(),
                    std::sync::Arc::clone(&def.on_dynamic_value_change),
                ))
            })
        else {
            return Ok(());
        };
        for (w_idx, watch) in dvc_list.iter().enumerate() {
            let cur_val = if watch.scope_is_caster {
                self.entity_dynamics
                    .get(&(caster_id.clone(), watch.key_hash))
                    .copied()
                    .unwrap_or(0.0)
            } else {
                self.modifier_engine
                    .get_modifier(uid)
                    .and_then(|m| {
                        m.resolve_bound_value(watch.key_hash)
                            .or_else(|| m.dynamic_values.get(&watch.key_hash).copied())
                    })
                    .or_else(|| {
                        self.entity_dynamics
                            .get(&(owner_id.clone(), watch.key_hash))
                            .copied()
                    })
                    .unwrap_or(0.0)
            };
            for (r_idx, rng) in watch.ranges.iter().enumerate() {
                let mut cb_ctx = ExecutionContext::new(caster_id.clone(), ability_name.clone());
                cb_ctx.modifier_owner_id = Some(owner_id.clone());
                cb_ctx.modifier_uid = Some(uid);
                cb_ctx.param_entity_id = Some(owner_id.clone());
                let lo = rng.min.eval(|h| self.resolve_hash_value(h, &cb_ctx), -1e18);
                let hi = rng.max.eval(|h| self.resolve_hash_value(h, &cb_ctx), 1e18);
                let in_range = cur_val >= lo - 1e-9 && cur_val <= hi + 1e-9;
                if let Some(m) = self.modifier_engine.get_modifier_mut_preserving_flags(uid) {
                    m.range_states
                        .insert((RANGE_KEY_DVC, w_idx, r_idx), in_range);
                }
                if in_range && !rng.compiled_on_enter.is_empty() {
                    cb_ctx.listener_site = Some((InsertListener::DynamicValue {
                        watch: w_idx, range: r_idx, event: RangeEvent::OnEnterRange,
                    }, self.task_path.len()));
                    self.execute_compiled_tasks(&rng.compiled_on_enter, &mut cb_ctx)?;
                }
            }
        }
        Ok(())
    }

    /// Attach all active `IsHaloStatus` sub-modifiers whose target selector matches
    /// `new_entity_id` (matches `modifier_engine.py:attach_halos_to_new_entity`).
    pub(crate) fn attach_halos_to_new_entity(&mut self, new_entity_id: &str) -> Result<(), String> {
        let mut holders: Vec<(u8, u64, u64, String, String, String, String)> = self
            .modifier_engine
            .all_active_uids()
            .into_iter()
            .filter_map(|uid| {
                let m = self.modifier_engine.get_modifier(uid)?;
                let bucket = if m.owner_id == "__LEVEL__" { 0 } else { 1 };
                Some((
                    bucket,
                    m.spawn_order,
                    uid,
                    m.owner_id.clone(),
                    m.caster_id.clone(),
                    m.name.clone(),
                    m.ability_name.clone(),
                ))
            })
            .collect();
        holders.sort_by_key(|h| (h.0, h.1));

        for (_, _, parent_uid, owner_id, caster_id, mod_name, ability_name) in holders {
            let halo_subs: Vec<_> = match self.bundle.lookup_modifier(&mod_name, &ability_name) {
                Some(def) => def
                    .sub_modifiers
                    .iter()
                    .filter(|s| s.is_halo)
                    .cloned()
                    .collect(),
                None => continue,
            };
            if halo_subs.is_empty() {
                continue;
            }
            let mut parent_ctx = ExecutionContext::new(&caster_id, &ability_name);
            parent_ctx.modifier_owner_id = Some(owner_id.clone());
            parent_ctx.modifier_uid = Some(parent_uid);
            for sub in halo_subs {
                self.sync_views();
                if let Some(pred) = &sub.predicate {
                    if !eval_predicate(self, Some(pred), &parent_ctx)? {
                        continue;
                    }
                }
                let sub_targets =
                    resolve_target_type(self, sub.target_type.as_ref(), &parent_ctx);
                if !sub_targets.iter().any(|t| t == new_entity_id) {
                    continue;
                }
                let eff_sub_name = if !sub.name.is_empty() {
                    sub.name.as_str()
                } else {
                    sub.reference_mod_name.as_str()
                };
                if self.modifier_engine.has_modifier(
                    new_entity_id,
                    eff_sub_name,
                    Some(&caster_id),
                ) {
                    continue;
                }
                let mut sub_dyn = FxHashMap::default();
                for (dh, spec) in &sub.dynamic_values {
                    let v = spec.eval(|h| self.resolve_hash_value(h, &parent_ctx), 0.0);
                    sub_dyn.insert(*dh, v);
                }
                if let Some(child_uid) = self.add_modifier_with_lifecycle(
                    new_entity_id,
                    &sub.name,
                    &sub.reference_mod_name,
                    None,
                    None,
                    None,
                    false,
                    Some(parent_uid),
        true,
        sub_dyn,
        FxHashMap::default(),
        false,
        &parent_ctx,
                )? {
                    self.modifier_engine.record_sub_modifier_link(
                        parent_uid,
                        new_entity_id.to_string(),
                        sub.name.clone(),
                        child_uid,
                    );
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::vm) fn attach_sub_modifiers<'a>(
        &mut self,
        parent_uid: u64,
        mod_name: &str,
        ref_name: &str,
        ability: &str,
        callback: impl FnOnce() -> &'a ExecutionContext,
        can_suspend: bool,
        cursor: &mut Option<SubCursor>,
    ) -> RunResult {
        let name = if mod_name.is_empty() { ref_name } else { mod_name };
        let Some(def) = self.bundle.lookup_modifier_with_ref(name, ref_name, ability) else {
            return Ok(());
        };
        if def.sub_modifiers.is_empty() { return Ok(()); }
        let subs = def.sub_modifiers.clone();
        let parent_ctx = callback();
        let start = cursor.as_ref().map_or(0, |c| c.index);
        for (index, sub) in subs.into_iter().enumerate().skip(start) {
            let (targets, mut dynamics) = if let Some(saved) = cursor.take() {
                (saved.targets, saved.dynamics)
            } else {
                self.sync_views();
                if let Some(pred) = &sub.predicate {
                    if !eval_predicate(self, Some(pred), parent_ctx)? { continue; }
                }
                let targets = resolve_target_type(self, sub.target_type.as_ref(), parent_ctx);
                if targets.is_empty() { continue; }
                let dynamics = sub.dynamic_values.iter().map(|(key, spec)| {
                    (*key, spec.eval(|h| self.resolve_hash_value(h, parent_ctx), 0.0))
                }).collect();
                (targets, dynamics)
            };
            let mut targets = targets.into_iter();
            while let Some(target) = targets.next() {
                let values = if targets.len() == 0 { std::mem::take(&mut dynamics) } else { dynamics.clone() };
                let result = self.run_add_modifier(
                    &target, &sub.name, &sub.reference_mod_name, None, None, None,
                    false, Some(parent_uid), sub.is_halo, values, FxHashMap::default(),
                    false, parent_ctx, can_suspend,
                );
                if let Err(stop @ Stop::Paused(_)) = result {
                    // The child continuation links the exact instance before we advance to its siblings.
                    *cursor = Some(SubCursor { index, targets: targets.collect(), dynamics });
                    return Err(stop);
                }
                if let Some(child) = result? {
                    self.modifier_engine.record_sub_modifier_link(parent_uid, target, sub.name.clone(), child);
                }
            }
        }
        Ok(())
    }

    pub fn dispatch_event_to_modifiers(
        &mut self,
        uids: &[u64],
        event_name: &str,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.run_event_to_modifiers(uids, event_name, ctx, false).map_err(Stop::error)
    }

    pub(in crate::vm) fn run_event_to_modifiers(
        &mut self,
        uids: &[u64],
        event_name: &str,
        ctx: &mut ExecutionContext,
        can_suspend: bool,
    ) -> RunResult {
        for (i, &uid) in uids.iter().enumerate() {
            let Some((owner_id, caster_id, ability_name)) = self
                .modifier_engine
                .get_modifier(uid)
                .filter(|m| !m.destroyed)
                .map(|m| (m.owner_id.clone(), m.caster_id.clone(), m.ability_name.clone()))
            else {
                continue;
            };
            let mut mctx = LazyCell::new(|| {
                let mut mctx = ctx.clone();
                mctx.caster_id = caster_id;
                mctx.ability_name = ability_name;
                mctx.modifier_owner_id = Some(owner_id);
                mctx.modifier_uid = Some(uid);
                mctx
            });
            let mut result = self.dispatch_single_modifier_event(uid, event_name, &mut mctx, can_suspend);
            drop(mctx);
            if let Err(Stop::Paused(p)) = &mut result {
                p.push_parent(ctx);
                if i + 1 < uids.len() { p.push_modifier_events(&uids[i + 1..], event_name); }
            }
            result?;
        }
        Ok(())
    }

    fn dispatch_single_modifier_event(
        &mut self,
        uid: u64,
        event_name: &str,
        callback: &mut LazyCell<ExecutionContext, impl FnOnce() -> ExecutionContext>,
        can_suspend: bool,
    ) -> RunResult {
        let need_raw_multi = self.oracle.v2_modifier_oracle_enabled;
        let Some((first_task, extra_tasks)) = self.modifier_engine.get_modifier(uid).and_then(|m| {
            let def = self.bundle.lookup_instance_modifier(
                m.def_id,
                &m.name,
                &m.reference_mod_name,
                &m.ability_name,
            )?;
            let cbs = def.callbacks_by_event.get(event_name)?;
            let (first, rest) = cbs.split_first()?;
            let first_pair = (
                first.cb_idx,
                std::sync::Arc::clone(&first.compiled_tasks),
                if need_raw_multi && first.tasks.len() >= 2 {
                    Some(std::sync::Arc::clone(&first.tasks))
                } else {
                    None
                },
            );
            let extra = if rest.is_empty() {
                Vec::new()
            } else {
                rest.iter()
                    .map(|c| {
                        (
                            c.cb_idx,
                            std::sync::Arc::clone(&c.compiled_tasks),
                            if need_raw_multi && c.tasks.len() >= 2 {
                                Some(std::sync::Arc::clone(&c.tasks))
                            } else {
                                None
                            },
                        )
                    })
                    .collect()
            };
            Some((first_pair, extra))
        }) else {
            return Ok(());
        };
        self.run_single_callbacks(std::iter::once(first_task).chain(extra_tasks), callback, can_suspend)
    }

    fn run_single_callbacks(
        &mut self,
        mut callbacks: impl Iterator<Item = SingleCallback>,
        ctx: &mut ExecutionContext,
        can_suspend: bool,
    ) -> RunResult {
        while let Some((cb_idx, compiled, raw)) = callbacks.next() {
            let previous = ctx.listener_site.replace((InsertListener::Callback(cb_idx), self.task_path.len()));
            let tasks = raw.as_deref().map(Tasks::Raw).unwrap_or(Tasks::Compiled(&compiled));
            let mut result = self.run_tasks(tasks, ctx, can_suspend, 0);
            if let Err(Stop::Paused(p)) = &mut result {
                p.push_callbacks(SingleCallbacks { previous, rest: callbacks.collect() });
                return result;
            }
            ctx.listener_site = previous;
            result?;
        }
        Ok(())
    }

    /// Pre-populate `last_apc_val` and `range_states` on all active modifiers after snapshot restore.
    pub fn seed_property_watches(&mut self) {
        self.sync_views();
        let uids = self.modifier_engine.all_active_uids();
        for uid in uids {
            let Some((owner_id, caster_id, mod_name, ability_name)) = self
                .modifier_engine
                .get_modifier(uid)
                .map(|m| (m.owner_id.clone(), m.caster_id.clone(), m.name.clone(), m.ability_name.clone()))
            else {
                continue;
            };
            let (apc_list, dvc_list) = match self.bundle.lookup_modifier(&mod_name, &ability_name) {
                Some(def) => (def.on_property_change.clone(), def.on_dynamic_value_change.clone()),
                None => continue,
            };
            let mut ctx = ExecutionContext::new(caster_id.clone(), ability_name.clone());
            ctx.modifier_owner_id = Some(owner_id.clone());
            ctx.modifier_uid = Some(uid);
            for (w_idx, watch) in apc_list.iter().enumerate() {
                let cur_val = self.read_property_mut(&owner_id, &watch.property);
                self.last_apc_val.insert((uid, w_idx), cur_val);
                for (r_idx, rng) in watch.ranges.iter().enumerate() {
                    let lo = rng.min.eval(|h| self.resolve_hash_value(h, &ctx), -1e18);
                    let hi = rng.max.eval(|h| self.resolve_hash_value(h, &ctx), 1e18);
                    let in_range = rng.contains(cur_val, lo, hi);
                    if let Some(m) = self.modifier_engine.get_modifier_mut_preserving_flags(uid) {
                        m.range_states.insert((RANGE_KEY_APC, w_idx, r_idx), in_range);
                    }
                }
            }
            for (w_idx, watch) in dvc_list.iter().enumerate() {
                let cur_val = if watch.scope_is_caster {
                    self.entity_dynamics
                        .get(&(caster_id.clone(), watch.key_hash))
                        .copied()
                        .unwrap_or(0.0)
                } else {
                    self.modifier_engine
                        .get_modifier(uid)
                        .and_then(|m| {
                            m.resolve_bound_value(watch.key_hash)
                                .or_else(|| m.dynamic_values.get(&watch.key_hash).copied())
                        })
                        .or_else(|| self.entity_dynamics.get(&(owner_id.clone(), watch.key_hash)).copied())
                        .unwrap_or(0.0)
                };
                for (r_idx, rng) in watch.ranges.iter().enumerate() {
                    let lo = rng.min.eval(|h| self.resolve_hash_value(h, &ctx), -1e18);
                    let hi = rng.max.eval(|h| self.resolve_hash_value(h, &ctx), 1e18);
                    let in_range = rng.contains(cur_val, lo, hi);
                    if let Some(m) = self.modifier_engine.get_modifier_mut_preserving_flags(uid) {
                        m.range_states.insert((RANGE_KEY_DVC, w_idx, r_idx), in_range);
                    }
                }
            }
        }
    }

    /// Check `OnAbilityPropertyChange` watchers when stats change (defers while `apc_defer_depth > 0`).
    pub fn check_property_changes(&mut self, changed_owner: Option<&str>) -> Result<(), String> {
        if self.apc_defer_depth > 0 {
            if let Some(co) = changed_owner {
                if !self.dirty_apc_entities.contains(co) {
                    self.dirty_apc_entities.insert(co.to_string());
                }
            } else {
                for e in &self.entities {
                    if !self.dirty_apc_entities.contains(&e.name) {
                        self.dirty_apc_entities.insert(e.name.clone());
                    }
                }
            }
            return Ok(());
        }
        self.check_property_changes_immediate(changed_owner)
    }

    /// Flush all entities whose `OnAbilityPropertyChange` checks were deferred.
    pub fn flush_dirty_apc(&mut self) -> Result<(), String> {
        self.run_dirty_apc(Vec::new(), false).map_err(Stop::error)
    }

    pub(in crate::vm) fn run_dirty_apc(&mut self, mut rest: Vec<String>, can_suspend: bool) -> RunResult {
        loop {
            while let Some(eid) = rest.pop() {
                let mut result = self.run_property_changes(Some(&eid), can_suspend);
                if let Err(Stop::Paused(p)) = &mut result {
                    p.push_dirty_apc(rest);
                    return result;
                }
                result?;
            }
            if self.dirty_apc_entities.is_empty() {
                return Ok(());
            }
            let mut batch: Vec<(usize, String)> = self
                .dirty_apc_entities
                .drain()
                .map(|eid| {
                    let idx = self
                        .entities
                        .iter()
                        .position(|e| e.name == eid)
                        .unwrap_or(usize::MAX);
                    (idx, eid)
                })
                .collect();
            batch.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            rest.extend(batch.into_iter().rev().map(|(_, eid)| eid));
        }
    }

    pub fn notify_clamped_property_change(
        &mut self,
        owner: &str,
        property: &str,
        raw_delta: f64,
    ) -> Result<(), String> {
        if raw_delta.abs() >= 1e-9 {
            *self
                .pending_clamped_prop_deltas
                .entry((owner.to_string(), property.to_string()))
                .or_insert(0.0) += raw_delta;
        }
        self.check_property_changes(Some(owner))
    }

    pub(crate) fn check_property_changes_immediate(&mut self, changed_owner: Option<&str>) -> Result<(), String> {
        self.run_property_changes(changed_owner, false).map_err(Stop::error)
    }

    fn run_property_changes(&mut self, changed_owner: Option<&str>, can_suspend: bool) -> RunResult {
        if !self.modifier_engine.has_apc_watchers() || self.watch_depth >= 8 {
            return Ok(());
        }
        let clamped_deltas: FxHashMap<(String, String), f64> =
            if self.pending_clamped_prop_deltas.is_empty() {
                FxHashMap::default()
            } else if let Some(co) = changed_owner {
                self.pending_clamped_prop_deltas
                    .extract_if(|(owner, _), _| owner == co)
                    .collect()
            } else {
                std::mem::take(&mut self.pending_clamped_prop_deltas)
            };
        let slice = match changed_owner {
            Some(co) => {
                if !self.modifier_engine.has_apc_watcher_for_owner(co) {
                    return Ok(());
                }
                self.modifier_engine.apc_watcher_slice_for_owner(co)
            }
            None => self.modifier_engine.apc_watcher_slice(),
        };
        let mut first_uid: Option<u64> = None;
        let mut extra_uids: Vec<u64> = Vec::new();
        for &uid in slice {
            if let Some(m) = self.modifier_engine.get_modifier(uid) {
                if changed_owner.is_some_and(|co| co != m.owner_id) {
                    continue;
                }
                if first_uid.is_none() {
                    first_uid = Some(uid);
                } else {
                    extra_uids.push(uid);
                }
            }
        }
        let Some(f_uid) = first_uid else {
            return Ok(());
        };
        self.watch_depth += 1;
        self.run_watches(std::iter::once(f_uid).chain(extra_uids), clamped_deltas, None, can_suspend)
    }

    fn run_watches(
        &mut self,
        mut uids: impl Iterator<Item = u64>,
        clamped: FxHashMap<(String, String), f64>,
        mut pending: Option<ActiveWatch>,
        can_suspend: bool,
    ) -> RunResult {
        let result = (|| {
            loop {
                let (uid, owner, watches, start, mut saved) = if let Some(w) = pending.take() {
                    (w.uid, w.owner, w.watches, w.index, Some(w.range))
                } else {
                    let Some(uid) = uids.next() else { break };
                    let Some(m) = self.modifier_engine.get_modifier(uid) else { continue };
                    let Some(def) = self.bundle.lookup_instance_modifier(
                        m.def_id, &m.name, &m.reference_mod_name, &m.ability_name,
                    ) else { continue };
                    (uid, m.owner_id.clone(), def.on_property_change.clone(), 0, None)
                };
                for (index, watch) in watches.iter().enumerate().skip(start) {
                    // A listener can change the stat or remove its own modifier. Resume the
                    // original range scan, not a fresh poll of the already-committed value.
                    let mut range = if let Some(range) = saved.take() {
                        range
                    } else {
                        let value = self.read_property_mut(&owner, &watch.property);
                        let prev = self.last_apc_val.insert((uid, index), value);
                        let delta = value - prev.unwrap_or(value);
                        let raw = if clamped.is_empty() { None } else {
                            clamped.get(&(owner.clone(), watch.property.clone())).copied()
                        };
                        let changed = prev.is_none() || delta.abs() >= 1e-9;
                        if !changed && !raw.is_some_and(|d| d.abs() >= 1e-9) { continue; }
                        WatchRange { value, delta, raw: raw.unwrap_or(delta), changed, next: 0 }
                    };
                    for (r, rng) in watch.ranges.iter().enumerate().skip(range.next) {
                        if !range.changed && !rng.trigger_clamped_change { continue; }
                        let make_ctx = |world: &BattleWorld| {
                            let mut ctx = world.modifier_engine.get_modifier(uid)
                                .map(|m| ExecutionContext::new(&m.caster_id, &m.ability_name))
                                .unwrap_or_default();
                            ctx.modifier_owner_id = Some(owner.clone());
                            ctx.modifier_uid = Some(uid);
                            ctx.param_entity_id = Some(owner.clone());
                            ctx.change_value = range.delta;
                            ctx.change_raw_delta = range.raw;
                            ctx.change_clamped_add = (range.raw - range.delta).max(0.0);
                            ctx.stack_property_force_refresh = true;
                            ctx
                        };
                        let mut ctx = None;
                        let (lo, hi) = match (rng.min.as_fixed(), rng.max.as_fixed()) {
                            (Some(lo), Some(hi)) => (lo, hi),
                            _ => {
                                let c = ctx.insert(make_ctx(self));
                                (rng.min.eval(|h| self.resolve_hash_value(h, c), -1e18),
                                 rng.max.eval(|h| self.resolve_hash_value(h, c), 1e18))
                            }
                        };
                        let inside = rng.contains(range.value, lo, hi);
                        let was = self.modifier_engine
                            .update_range_state(uid, (RANGE_KEY_APC, index, r), inside)
                            .unwrap_or(false);
                        let transition = if range.changed && inside != was {
                            if inside { &*rng.compiled_on_enter } else { &*rng.compiled_on_exit }
                        } else { &[] };
                        let change = if (range.changed && inside) || rng.trigger_clamped_change {
                            &*rng.compiled_on_change
                        } else { &[] };
                        if transition.is_empty() && change.is_empty() { continue; }
                        let mut ctx = ctx.unwrap_or_else(|| make_ctx(self));
                        let mut result = Ok(());
                        if !transition.is_empty() {
                            result = self.run_tasks(Tasks::Compiled(transition), &mut ctx, can_suspend, 0);
                        }
                        if !change.is_empty() {
                            if let Err(Stop::Paused(p)) = &mut result {
                                p.push_tasks(Tasks::Compiled(change), 0);
                            } else if result.is_ok() {
                                result = self.run_tasks(Tasks::Compiled(change), &mut ctx, can_suspend, 0);
                            }
                        }
                        if let Err(Stop::Paused(p)) = &mut result {
                            range.next = r + 1;
                            p.push_watches(WatchTail {
                                active: ActiveWatch { uid, owner, watches: watches.clone(), index, range },
                                rest: uids.collect(),
                                clamped,
                            });
                            return result;
                        }
                        result?;
                    }
                }
            }
            Ok(())
        })();
        if !matches!(result, Err(Stop::Paused(_))) {
            self.watch_depth = self.watch_depth.saturating_sub(1);
        }
        result
    }

    /// Check `OnDynamicValueChange` watchers when an entity or modifier dynamic value changes.
    pub fn check_dynamic_value_changes(
        &mut self,
        target_entity: Option<&str>,
        mod_uid: Option<u64>,
        key_hash: i32,
        old_val: f64,
        new_val: f64,
    ) -> Result<(), String> {
        self.run_dynamic_changes(target_entity, mod_uid, key_hash, old_val, new_val, false)
            .map_err(Stop::error)
    }

    pub(in crate::vm) fn run_dynamic_changes(
        &mut self,
        target_entity: Option<&str>,
        mod_uid: Option<u64>,
        key_hash: i32,
        old_val: f64,
        new_val: f64,
        can_suspend: bool,
    ) -> RunResult {
        if (new_val - old_val).abs() < 1e-12 || self.watch_depth >= 8 {
            return Ok(());
        }
        let mut first_uid: Option<u64> = None;
        let mut extra_uids: Vec<u64> = Vec::new();
        if let Some(u) = mod_uid {
            if let Some(m) = self.modifier_engine.get_modifier(u) {
                if let Some(def) = self.bundle.lookup_instance_modifier(
                    m.def_id,
                    &m.name,
                    &m.reference_mod_name,
                    &m.ability_name,
                ) {
                    let has_match = def.on_dynamic_value_change.iter().any(|w| {
                        w.key_hash == key_hash
                            && target_entity.is_none_or(|te| {
                                let expected = if w.scope_is_caster {
                                    m.caster_id.as_str()
                                } else {
                                    m.owner_id.as_str()
                                };
                                expected == te
                            })
                    });
                    if has_match {
                        first_uid = Some(u);
                    }
                }
            }
        } else {
            if !self.modifier_engine.has_dvc_watcher_for_key(key_hash) {
                return Ok(());
            }
            for &uid in self.modifier_engine.dvc_watcher_slice_for_key(key_hash) {
                if let Some(m) = self.modifier_engine.get_modifier(uid) {
                    if let Some(def) = self.bundle.lookup_instance_modifier(
                        m.def_id,
                        &m.name,
                        &m.reference_mod_name,
                        &m.ability_name,
                    ) {
                        let has_match = def.on_dynamic_value_change.iter().any(|w| {
                            w.key_hash == key_hash
                                && target_entity.is_none_or(|te| {
                                    let expected = if w.scope_is_caster {
                                        m.caster_id.as_str()
                                    } else {
                                        m.owner_id.as_str()
                                    };
                                    expected == te
                                })
                        });
                        if has_match {
                            if first_uid.is_none() {
                                first_uid = Some(uid);
                            } else {
                                extra_uids.push(uid);
                            }
                        }
                    }
                }
            }
        }
        let Some(f_uid) = first_uid else {
            return Ok(());
        };
        self.watch_depth += 1;
        self.run_dynamic_watches(
            std::iter::once(f_uid).chain(extra_uids), target_entity, key_hash,
            new_val, new_val - old_val, None, can_suspend,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn run_dynamic_watches(
        &mut self,
        mut uids: impl Iterator<Item = u64>,
        target: Option<&str>,
        key: i32,
        value: f64,
        delta: f64,
        mut active: Option<DynamicCursor>,
        can_suspend: bool,
    ) -> RunResult {
        let result = (|| {
            loop {
                let (uid, watches, start, mut range_start, mut meta) = if let Some(cursor) = active.take() {
                    (cursor.uid, cursor.watches, cursor.watch, cursor.range, Some(cursor.meta))
                } else {
                    let Some(uid) = uids.next() else { break };
                    let Some(m) = self.modifier_engine.get_modifier(uid) else { continue };
                    let Some(def) = self.bundle.lookup_instance_modifier(
                        m.def_id, &m.name, &m.reference_mod_name, &m.ability_name,
                    ) else { continue };
                    (uid, def.on_dynamic_value_change.clone(), 0, 0, None)
                };
                for (w, watch) in watches.iter().enumerate().skip(start) {
                    let first = std::mem::take(&mut range_start);
                    if watch.key_hash != key { continue; }
                    if first == 0 && target.is_some_and(|id| {
                        !self.modifier_engine.get_modifier(uid).is_some_and(|m| {
                            if watch.scope_is_caster { m.caster_id == id } else { m.owner_id == id }
                        })
                    }) { continue; }
                    for (r, rng) in watch.ranges.iter().enumerate().skip(first) {
                        let mut make_context = |world: &BattleWorld| {
                            let (owner, caster, ability) = meta.get_or_insert_with(|| {
                                world.modifier_engine.get_modifier(uid)
                                    .map(|m| (m.owner_id.clone(), m.caster_id.clone(), m.ability_name.clone()))
                                    .unwrap_or_default()
                            });
                            let mut ctx = ExecutionContext::new(caster.clone(), ability.clone());
                            ctx.modifier_owner_id = Some(owner.clone());
                            ctx.modifier_uid = Some(uid);
                            ctx.param_entity_id = Some(owner.clone());
                            ctx.change_value = delta;
                            ctx.change_raw_delta = delta;
                            ctx.change_clamped_add = delta;
                            ctx
                        };
                        let mut ctx = None;
                        let (lo, hi, fixed) = match (rng.min.as_fixed(), rng.max.as_fixed()) {
                            (Some(lo), Some(hi)) => (lo, hi, true),
                            _ => {
                                let c = ctx.insert(make_context(self));
                                (rng.min.eval(|h| self.resolve_hash_value(h, c), -1e18),
                                 rng.max.eval(|h| self.resolve_hash_value(h, c), 1e18), false)
                            }
                        };
                        let inside = rng.contains(value, lo, hi);
                        let was = self.modifier_engine
                            .update_range_state(uid, (RANGE_KEY_DVC, w, r), inside)
                            .unwrap_or(false);
                        let enter = !was && inside && !rng.compiled_on_enter.is_empty();
                        let exit = was && !inside && !rng.compiled_on_exit.is_empty();
                        // Fixed ranges suppress OnChange on entry; dynamic ranges may fire both.
                        let change = !(fixed && enter) && (inside || rng.trigger_clamped_change)
                            && !rng.compiled_on_change.is_empty();
                        if !enter && !exit && !change { continue; }
                        let mut ctx = ctx.unwrap_or_else(|| make_context(self));
                        let depth = self.task_path.len();
                        let site = |event| (InsertListener::DynamicValue { watch: w, range: r, event }, depth);
                        let mut result = Ok(());
                        if enter || exit {
                            let (event, tasks) = if enter {
                                (RangeEvent::OnEnterRange, &rng.compiled_on_enter)
                            } else {
                                (RangeEvent::OnExitRange, &rng.compiled_on_exit)
                            };
                            ctx.listener_site = Some(site(event));
                            result = self.run_tasks(Tasks::Compiled(tasks), &mut ctx, can_suspend, 0);
                        }
                        if change {
                            let site = site(RangeEvent::OnChange);
                            if let Err(Stop::Paused(p)) = &mut result {
                                p.push_dynamic_change(site, rng.compiled_on_change.clone());
                            } else if result.is_ok() {
                                ctx.listener_site = Some(site);
                                result = self.run_tasks(Tasks::Compiled(&rng.compiled_on_change), &mut ctx, can_suspend, 0);
                            }
                        }
                        if let Err(Stop::Paused(p)) = &mut result {
                            p.push_dynamic_watches(DynamicTail {
                                active: DynamicCursor {
                                    uid, watches: watches.clone(), watch: w, range: r + 1,
                                    meta: meta.expect("callback context"),
                                },
                                rest: uids.collect(), target: target.map(str::to_owned), key, value, delta,
                            });
                            return result;
                        }
                        result?;
                    }
                }
            }
            Ok(())
        })();
        if !matches!(result, Err(Stop::Paused(_))) {
            self.watch_depth = self.watch_depth.saturating_sub(1);
        }
        result
    }

    pub fn modify_elation_points(&mut self, value: f64, is_set: bool) -> Result<(), String> {
        let old_val = self.elation_points;
        let trunc_val = if value >= 0.0 {
            (value + 1e-9).floor()
        } else {
            (value - 1e-9).ceil()
        };
        let new_val = if is_set {
            trunc_val.max(0.0)
        } else {
            (old_val + trunc_val).max(0.0)
        };
        let actual_delta = new_val - old_val;
        self.elation_points = new_val;
        self.check_elation_point_changes(old_val, new_val, actual_delta)
    }

    pub fn check_elation_point_changes(
        &mut self,
        old_val: f64,
        new_val: f64,
        delta: f64,
    ) -> Result<(), String> {
        if !self.modifier_engine.has_epc_watchers() || self.watch_depth >= 8 {
            return Ok(());
        }
        let mut first_uid: Option<u64> = None;
        let mut extra_uids: Vec<u64> = Vec::new();
        for &uid in self.modifier_engine.epc_watcher_slice() {
            if self.modifier_engine.get_modifier(uid).is_some() {
                if first_uid.is_none() {
                    first_uid = Some(uid);
                } else {
                    extra_uids.push(uid);
                }
            }
        }
        let Some(f_uid) = first_uid else {
            return Ok(());
        };
        self.watch_depth += 1;
        let mut res = Ok(());
        for uid in std::iter::once(f_uid).chain(extra_uids) {
            if res.is_err() {
                break;
            }
            let epc_list = {
                let Some(m) = self.modifier_engine.get_modifier(uid) else {
                    continue;
                };
                match self.bundle.lookup_instance_modifier(
                    m.def_id,
                    &m.name,
                    &m.reference_mod_name,
                    &m.ability_name,
                ) {
                    Some(def) if !def.on_elation_point_change.is_empty() => {
                        std::sync::Arc::clone(&def.on_elation_point_change)
                    }
                    _ => continue,
                }
            };
            let mut cached_meta: Option<(String, String, String)> = None;
            for (r_idx, rng) in epc_list.iter().enumerate() {
                if res.is_err() {
                    break;
                }
                let key = (RANGE_KEY_EPC, 0, r_idx);
                if let (Some(lo), Some(hi)) = (rng.min.as_fixed(), rng.max.as_fixed()) {
                    let now_in = new_val >= lo - 1e-9 && new_val <= hi + 1e-9;
                    let default_was_in = old_val >= lo - 1e-9 && old_val <= hi + 1e-9;
                    let was_in = self
                        .modifier_engine
                        .update_range_state(uid, key, now_in)
                        .unwrap_or(default_was_in);
                    let fire_enter = now_in && !was_in && !rng.on_enter.is_empty();
                    let fire_change = now_in && !rng.on_change.is_empty();
                    let fire_exit = !now_in && was_in && !rng.on_exit.is_empty();
                    if !(fire_enter || fire_change || fire_exit) {
                        continue;
                    }
                    let (owner_id, caster_id, ability_name) = cached_meta.get_or_insert_with(|| {
                        self.modifier_engine
                            .get_modifier(uid)
                            .map(|m| (m.owner_id.clone(), m.caster_id.clone(), m.ability_name.clone()))
                            .unwrap_or_default()
                    });
                    let mut cb_ctx = ExecutionContext::new(caster_id.clone(), ability_name.clone());
                    cb_ctx.modifier_owner_id = Some(owner_id.clone());
                    cb_ctx.modifier_uid = Some(uid);
                    cb_ctx.param_entity_id = Some(owner_id.clone());
                    cb_ctx.change_value = delta;
                    cb_ctx.change_raw_delta = delta;
                    cb_ctx.change_clamped_add = delta;
                    if fire_enter {
                        res = self.execute_compiled_tasks(&rng.compiled_on_enter, &mut cb_ctx);
                    }
                    if res.is_ok() && fire_change {
                        res = self.execute_compiled_tasks(&rng.compiled_on_change, &mut cb_ctx);
                    }
                    if res.is_ok() && fire_exit {
                        res = self.execute_compiled_tasks(&rng.compiled_on_exit, &mut cb_ctx);
                    }
                } else {
                    let (owner_id, caster_id, ability_name) = cached_meta.get_or_insert_with(|| {
                        self.modifier_engine
                            .get_modifier(uid)
                            .map(|m| (m.owner_id.clone(), m.caster_id.clone(), m.ability_name.clone()))
                            .unwrap_or_default()
                    });
                    let mut cb_ctx = ExecutionContext::new(caster_id.clone(), ability_name.clone());
                    cb_ctx.modifier_owner_id = Some(owner_id.clone());
                    cb_ctx.modifier_uid = Some(uid);
                    cb_ctx.param_entity_id = Some(owner_id.clone());
                    cb_ctx.change_value = delta;
                    cb_ctx.change_raw_delta = delta;
                    cb_ctx.change_clamped_add = delta;
                    let lo = rng.min.eval(|h| self.resolve_hash_value(h, &cb_ctx), -1e18);
                    let hi = rng.max.eval(|h| self.resolve_hash_value(h, &cb_ctx), 1e18);
                    let now_in = new_val >= lo - 1e-9 && new_val <= hi + 1e-9;
                    let default_was_in = old_val >= lo - 1e-9 && old_val <= hi + 1e-9;
                    let was_in = self
                        .modifier_engine
                        .update_range_state(uid, key, now_in)
                        .unwrap_or(default_was_in);
                    if now_in && !was_in && !rng.compiled_on_enter.is_empty() {
                        res = self.execute_compiled_tasks(&rng.compiled_on_enter, &mut cb_ctx);
                    }
                    if res.is_ok() && now_in && !rng.compiled_on_change.is_empty() {
                        res = self.execute_compiled_tasks(&rng.compiled_on_change, &mut cb_ctx);
                    }
                    if res.is_ok() && !now_in && was_in && !rng.compiled_on_exit.is_empty() {
                        res = self.execute_compiled_tasks(&rng.compiled_on_exit, &mut cb_ctx);
                    }
                }
            }
        }
        self.watch_depth = self.watch_depth.saturating_sub(1);
        res
    }


    // 4.8 Mecha03_00:1318-1397: the resistance tail sets one caster flag; after
    // presentation pruning the paired failure predicate has no effectful branch.
    fn resistance_marker(&self, map: &serde_json::Map<String, Value>, ctx: &ExecutionContext) -> bool {
        let Some([write]) = map.get("ResistedTaskList").and_then(Value::as_array).map(Vec::as_slice) else {
            return false;
        };
        let key = "ResistedFlag";
        self.entity_dynamics.get(&(ctx.caster_id.clone(), dotnet_hash(key))) == Some(&0.0)
            && *write == serde_json::json!({"$type":"RPG.GameCore.DefineDynamicValue",
            "TargetType":{"$type":"RPG.GameCore.TargetAlias","Alias":"Caster"},
            "DynamicKey":{"Value":key}, "ContextScope":"TargetEntity",
            "ResetValue":{"IsDynamic":false,"FixedValue":{"Value":1}}})
            && map.get("FailTaskList") == Some(&serde_json::json!([{"$type":"RPG.GameCore.PredicateTaskList",
                "Predicate":{"$type":"RPG.GameCore.ByCompareDynamicValue", "DynamicKey":{"Value":key},
                    "ContextScope":"TargetEntity", "CompareType":"Equal",
                    "CompareValue":{"IsDynamic":false,"FixedValue":{"Value":0}}},
                "SuccessTaskList":[],"FailedTaskList":[]}]))
    }

    pub(crate) fn exec_arm_remodifier(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.sync_views_fast();
        let targets = resolve_target_type(self, map.get("TargetType"), ctx);
        let mname = str_val(map.get("ModifierName"));
        let mname_opt = if mname.is_empty() { None } else { Some(mname.as_str()) };
        let bf_filter: Vec<String> = map
            .get("BehaviorFlagFilter")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();
        let pred_filter = map.get("PredicateFilter");
        if let Some(Value::Array(tl)) = map.get("TaskList") {
            for tid in targets {
                let uids = self.modifier_engine.get_owner_modifier_uids(&tid, mname_opt);
                for uid in uids {
                    let Some((mod_name, mod_flags, mod_status)) = self
                        .modifier_engine
                        .get_modifier(uid)
                        .filter(|m| !m.destroyed)
                        .map(|m| {
                            (
                                m.name.clone(),
                                m.behavior_flags.iter().cloned().collect::<Vec<_>>(),
                                m.status_type.clone(),
                            )
                        })
                    else {
                        continue;
                    };
                    if !bf_filter.is_empty()
                        && !bf_filter.iter().any(|f| mod_flags.iter().any(|mf| mf == f))
                    {
                        continue;
                    }
                    let mut sub = ctx.clone();
                    sub.modifier_owner_id = Some(tid.clone());
                    sub.modifier_uid = Some(uid);
                    sub.param_entity_id = Some(tid.clone());
                    sub.callback_modifier_name = mod_name;
                    sub.callback_behavior_flags = mod_flags;
                    sub.callback_status_type = mod_status;
                    sub.callback_modifier_uid = Some(uid);
                    if let Some(pf) = pred_filter {
                        if !self.eval_filter_predicate(pf, &sub) {
                            continue;
                        }
                    }
                    self.execute_tasks(tl, &mut sub)?;
                }
            }
        }
        Ok(())
    }

    pub(in crate::vm) fn exec_arm_add_modifier(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
        can_suspend: bool,
    ) -> RunResult {
        self.sync_views_fast();
        let targets = self.task_targets(map.get("TargetType"), ctx, can_suspend, || {
            crate::vm::executor::TargetConsumer::Modifier(std::sync::Arc::new(map.clone()))
        })?;
        self.prepare_add_modifier(map, ctx, targets, can_suspend)
    }

    pub(in crate::vm) fn prepare_add_modifier(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
        targets: Vec<String>,
        can_suspend: bool,
    ) -> RunResult {
        let ref_name = str_val(map.get("ReferenceModifierName"));
        let mut mod_name = resolve_custom_str(map.get("ModifierName"), ctx);
        if mod_name.is_empty() {
            mod_name = ref_name.clone();
        }
        let life_time = map
            .get("LifeTime")
            .map(|v| self.eval_dynamic_value(Some(v), ctx, 1.0));
        let count = map
            .get("Count")
            .or_else(|| map.get("LayerAddWhenStack"))
            .map(|v| self.eval_dynamic_value(Some(v), ctx, 1.0).round_ties_even() as i32);
        let max_layer = map
            .get("MaxLayer")
            .map(|v| self.eval_dynamic_value(Some(v), ctx, 1.0).round_ties_even() as i32);
        let is_layer_add = map.contains_key("LayerAddWhenStack");

        let mut resolved_dyn = FxHashMap::default();
        if let Some(Value::Object(dmap)) = map.get("DynamicValues") {
            for (dk, dv) in dmap {
                let dh = dk.parse::<i32>().unwrap_or_else(|_| dotnet_hash(dk));
                resolved_dyn.insert(dh, self.eval_dynamic_value(Some(dv), ctx, 0.0));
            }
        }
        let mut custom_strings = FxHashMap::default();
        if let Some(Value::Object(smap)) = map.get("DynamicStrings") {
            for (sk, sv) in smap {
                custom_strings.insert(sk.clone(), resolve_custom_str(Some(sv), ctx));
            }
        }

        let chance_val = match map.get("Chance") {
            Some(spec) if self.free_run_rng_seed.is_some() => {
                use crate::vm::random::RandomKind::ModifierChance;
                if map.keys().any(|key| !matches!(key.as_str(), "$type" | "TaskEnabled"
                    | "TargetType" | "ModifierName" | "ReferenceModifierName"
                    | "Chance" | "LifeTime" | "LifeStepImmediately"
                    | "Count" | "MaxLayer" | "LayerAddWhenStack"
                    | "DynamicValues" | "DynamicStrings"
                    | "SuccessTaskList" | "FailTaskList" | "ResistedTaskList"
                    | "AliveOnly" | "StackingFlag"
                    // 4.8 RPG.GameCore.AddModifier pure UI/client presentation fields (0x84..0xB8).
                    | "IsShowUIMessageFromModel" | "IsShowUIMessageOnUpdate"
                    | "ShowUIMessageDelayTime" | "ShowUIMessageInternalTime"
                    | "ShowUIMessageCanMerge" | "CustomUIModelAttachPointName"
                    | "CustomOffset" | "ForceVisible" | "UseFixedPosition"
                    | "ScreenSpaceFloatMsg" | "RefreshBuffUIDelayTime"
                    | "InheritIconPosFromModifier"))
                    || (map.contains_key("Count") && map.contains_key("LayerAddWhenStack"))
                    || map.get("StackingFlag").is_some_and(|flag| flag != "CharacterSkill")
                    || ["TaskEnabled", "AliveOnly", "LifeStepImmediately"]
                        .iter()
                        .any(|k| map.get(*k).is_some_and(|v| v.as_bool().is_none()))
                    || map.get("ReferenceModifierName").is_some_and(|v| v.as_str().is_none())
                    || map.get("DynamicStrings").is_some_and(|v| v.as_object().is_none())
                    || ["SuccessTaskList", "FailTaskList"].iter().any(|k| map.get(*k).is_some_and(|v| !v.is_array()))
                    || (map.contains_key("ResistedTaskList") && !self.resistance_marker(map, ctx))
                {
                    return Err(self.random_gap(ctx, ModifierChance,
                        &format!("unsupported AddModifier chance options for {mod_name}: {:?}", map.keys())).into());
                }
                Some(self.random_number(ctx, ModifierChance, Some(spec))?)
            }
            Some(spec) => Some(self.eval_dynamic_value(Some(spec), ctx, 1.0)),
            None => None,
        };
        let prepared = PreparedModifier {
            targets,
            mod_name,
            ref_name,
            life_time,
            count,
            max_layer,
            is_layer_add,
            resolved_dyn,
            custom_strings,
            chance: chance_val,
        };
        self.run_modifier_targets(map, ctx, prepared, can_suspend, None)
    }

    pub(in crate::vm) fn run_modifier_targets(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
        prepared: PreparedModifier,
        can_suspend: bool,
        mut resumed: Option<ModifierStep>,
    ) -> RunResult {
        let inherit = map.get("InheritCaster").and_then(Value::as_str).unwrap_or("");
        let alive_only = map.get("AliveOnly").and_then(Value::as_bool).unwrap_or(true);
        let has_success_tasks = map
            .get("SuccessTaskList")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        let has_fail_tasks = map
            .get("FailTaskList")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        let start = match &resumed {
            Some(ModifierStep::Next(i)) => { let i = *i; resumed = None; i }
            Some(ModifierStep::Chance(i, _) | ModifierStep::Added(i, ..)) => *i,
            None => 0,
        };
        let mod_name = &prepared.mod_name;
        let chance_val = prepared.chance;
        for i in start..prepared.targets.len() {
            let tid = &prepared.targets[i];
            // A suspended target already passed the live filter and probability checks.
            if resumed.is_none() && alive_only && tid != "__LEVEL__" && tid != "__LIGHT_TEAM__" {
                let alive = self.get_entity(tid).is_some_and(|e| {
                    (e.current_hp > 0.0 || e.is_infinite_hp || e.in_servant_init)
                        && !e.vm_limbo_pending
                });
                if !alive {
                    continue;
                }
            }
            let (succeeded, hit_ok, add_caster, oracle_consumed) = if matches!(resumed, Some(ModifierStep::Added(..))) {
                let Some(ModifierStep::Added(_, caster, consumed)) = resumed.take() else { unreachable!() };
                (true, true, caster, consumed)
            } else {
                let prev_caster = if inherit == "TargetSelf" {
                    Some(std::mem::replace(&mut ctx.caster_id, tid.clone()))
                } else if inherit == "CasterSelf" {
                    ctx.modifier_owner_id
                        .clone()
                        .map(|oid| std::mem::replace(&mut ctx.caster_id, oid))
                } else {
                    None
                };
                let mut hit_ok = true;
                let mut oracle_consumed = false;
                if let Some(ModifierStep::Chance(_, hit)) = resumed.take() {
                    hit_ok = hit;
                } else if let Some(c) = chance_val {
                    if self.free_run_rng_seed.is_some() {
                        let Some(hit) = self.pick_modifier_chance(ctx, tid, mod_name, c, can_suspend)? else {
                            if let Some(previous) = prev_caster { ctx.caster_id = previous; }
                            return Err(Stop::pause_modifier(map, prepared, i, ctx));
                        };
                        hit_ok = hit;
                    } else if c <= 0.0 {
                        hit_ok = false;
                    } else {
                        let caster_is_enemy = self.get_entity(&ctx.caster_id).map(|e| e.is_enemy);
                        let tgt_is_enemy = self.get_entity(tid).map(|e| e.is_enemy);
                        if let (Some(c_enemy), Some(t_enemy)) = (caster_is_enemy, tgt_is_enemy) {
                            if c_enemy && !t_enemy {
                                if self.oracle.v2_modifier_oracle_enabled {
                                    hit_ok = self.check_v2_modifier_oracle(&ctx.caster_id, tid, mod_name, &ctx.ability_name);
                                    oracle_consumed = hit_ok;
                                } else {
                                    let eff_res = self.calculate_entity_stat(tid, StatType::EffectRes, false, None);
                                    let atk_ehr = self
                                        .get_entity(&ctx.caster_id)
                                        .map(|e| e.base_effect_hit_rate)
                                        .unwrap_or(0.0);
                                    if c * (1.0 + atk_ehr) * (1.0 - eff_res).max(0.0) < 0.5 {
                                        hit_ok = false;
                                    }
                                }
                            } else if t_enemy {
                                let atk_ehr = self.calculate_entity_stat(&ctx.caster_id, StatType::Ehr, false, None);
                                let eff_res = self.calculate_entity_stat(tid, StatType::EffectRes, false, None);
                                let eff_prob = c * (1.0 + atk_ehr) * (1.0 - eff_res).max(0.0);
                                if eff_prob <= 1e-9 {
                                    hit_ok = false;
                                } else if eff_prob < 1.0 - 1e-9 {
                                    if self.oracle.v2_modifier_oracle_enabled {
                                        hit_ok = self.check_v2_modifier_oracle(&ctx.caster_id, tid, mod_name, &ctx.ability_name);
                                        oracle_consumed = hit_ok;
                                    } else if has_success_tasks || has_fail_tasks {
                                        hit_ok = eff_prob >= 0.5;
                                    }
                                }
                            }
                        }
                    }
                }
                let mut add_res = if hit_ok {
                    self.run_add_modifier(
                        tid,
                        mod_name,
                        &prepared.ref_name,
                        prepared.life_time,
                        prepared.count,
                        prepared.max_layer,
                        prepared.is_layer_add,
                        None,
                        false,
                        prepared.resolved_dyn.clone(),
                        prepared.custom_strings.clone(),
                        map.get("LifeStepImmediately").and_then(Value::as_bool).unwrap_or(false),
                        ctx,
                        can_suspend,
                    )
                } else {
                    Ok(None)
                };
                let add_caster = if prev_caster.is_some() {
                    Some(std::mem::replace(&mut ctx.caster_id, prev_caster.unwrap()))
                } else {
                    None
                };
                if let Err(Stop::Paused(p)) = &mut add_res {
                    p.push_parent(ctx);
                    p.push_modifier_targets(map, prepared, ModifierStep::Added(i, add_caster, oracle_consumed));
                    return add_res.map(|_| ());
                }
                (add_res?.is_some(), hit_ok, add_caster, oracle_consumed)
            };
            if succeeded {
                if self.oracle.v2_modifier_oracle_enabled && !oracle_consumed {
                    let eff_c = add_caster.as_deref().unwrap_or(&ctx.caster_id);
                    if !self.oracle.v2_modifier_timeline.borrow().is_empty() {
                        self.consume_v2_mod_applied(eff_c, tid, mod_name);
                    } else {
                        let _ = self.check_v2_modifier_oracle(eff_c, tid, mod_name, &ctx.ability_name);
                    }
                }
            }
            let key = if succeeded { "SuccessTaskList" } else { "FailTaskList" };
            if let Some(Value::Array(tasks)) = map.get(key) {
                let resisted = map.get("ResistedTaskList").and_then(Value::as_array)
                    .filter(|_| self.free_run_rng_seed.is_some() && chance_val.is_some() && !hit_ok);
                let mut result = self.run_modifier_branch(tasks, resisted.map(Vec::as_slice), tid, ctx, can_suspend);
                if let Err(Stop::Paused(p)) = &mut result {
                    if i + 1 < prepared.targets.len() {
                        p.push_modifier_targets(map, prepared, ModifierStep::Next(i + 1));
                    }
                    return result;
                }
                result?;
            }
        }
        Ok(())
    }

    pub(crate) fn exec_arm_remove_modifier(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.sync_views_fast();
        let mod_name = resolve_custom_str(map.get("ModifierName"), ctx);
        let only_caster = map
            .get("OnlyRemoveCasterAdded")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let prev_limbo = self.include_limbo;
        let prev_phase_limbo = self.include_phase_limbo;
        self.include_limbo = true;
        self.include_phase_limbo = true;
        let targets = resolve_target_type(self, map.get("TargetType"), ctx);
        self.include_limbo = prev_limbo;
        self.include_phase_limbo = prev_phase_limbo;
        if mod_name == "ParamModifier" {
            if let Some(cb_uid) = ctx.callback_modifier_uid {
                let should_destroy = self
                    .modifier_engine
                    .get_modifier(cb_uid)
                    .is_some_and(|m| {
                        (!map.contains_key("TargetType")
                            || targets.iter().any(|t| t == &m.owner_id))
                            && (!only_caster || m.caster_id == ctx.caster_id)
                    });
                if should_destroy {
                    self.destroy_modifier_with_lifecycle(cb_uid)?;
                }
                return Ok(());
            }
        }
        for tid in targets {
            let uids: Vec<u64> = self
                .modifier_engine
                .owner_modifier_uids_slice(&tid, Some(&mod_name))
                .iter()
                .copied()
                .filter(|&uid| {
                    self.modifier_engine.get_modifier(uid).is_some_and(|m| {
                        !only_caster || m.caster_id == ctx.caster_id
                    })
                })
                .collect();
            for uid in uids {
                self.destroy_modifier_with_lifecycle(uid)?;
            }
        }
        Ok(())
    }

    pub(in crate::vm) fn infect_targets(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
        targets: Vec<String>,
    ) -> Result<(), String> {
        if !targets.is_empty() {
            let infect_type = map
                .get("InfectType")
                .and_then(Value::as_str)
                .unwrap_or("");
            let use_param = map
                .get("UseParamModifierToInfect")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut to_infect: Vec<(
                String,
                String,
                String,
                String,
                Option<f64>,
                i32,
                FxHashMap<i32, f64>,
                FxHashMap<String, String>,
            )> = Vec::new();
            if use_param {
                if let Some(cb_uid) = ctx.callback_modifier_uid {
                    if let Some(m) = self
                        .modifier_engine
                        .get_modifier(cb_uid)
                        .filter(|m| !m.destroyed)
                    {
                        to_infect.push((
                            m.owner_id.clone(),
                            m.caster_id.clone(),
                            m.name.clone(),
                            m.ability_name.clone(),
                            m.life_time,
                            m.layer,
                            m.dynamic_values.clone(),
                            m.custom_strings.clone(),
                        ));
                    }
                }
            } else {
                let sources = resolve_target_type(self, map.get("SourceType"), ctx);
                let want_name = str_val(map.get("ModifierName"));
                let want_st = map
                    .get("StatusType")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let st_list: Vec<String> = map
                    .get("StatusTypeListFilter")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(String::from)
                            .collect()
                    })
                    .unwrap_or_default();
                for sid in sources {
                    let uids = self.modifier_engine.get_owner_modifier_uids(&sid, None);
                    for uid in uids {
                        let Some(m) = self
                            .modifier_engine
                            .get_modifier(uid)
                            .filter(|m| !m.destroyed)
                        else {
                            continue;
                        };
                        if !want_name.is_empty() && m.name != want_name {
                            continue;
                        }
                        if !want_st.is_empty() && m.status_type != want_st {
                            continue;
                        }
                        if !st_list.is_empty()
                            && !st_list.iter().any(|s| s == &m.status_type)
                        {
                            continue;
                        }
                        to_infect.push((
                            sid.clone(),
                            m.caster_id.clone(),
                            m.name.clone(),
                            m.ability_name.clone(),
                            m.life_time,
                            m.layer,
                            m.dynamic_values.clone(),
                            m.custom_strings.clone(),
                        ));
                    }
                }
            }
            for (src_owner, caster_id, mod_name, ab_name, life_time, layer, dyn_vals, cstrings) in to_infect {
                for tid in &targets {
                    if tid == &src_owner {
                        continue;
                    }
                    if infect_type == "Override" {
                        let rem_uids = self
                            .modifier_engine
                            .get_owner_modifier_uids(tid, Some(&mod_name));
                        for ruid in rem_uids {
                            self.destroy_modifier_with_lifecycle(ruid)?;
                        }
                    }
                    let mut add_ctx = ExecutionContext::new(caster_id.clone(), ab_name.clone());
                    add_ctx.ability_target_ids = vec![tid.clone()];
                    self.add_modifier_with_lifecycle(
                        tid,
                        &mod_name,
                        "",
                        life_time,
                        Some(layer),
                        None,
                        false,
                        None,
        false,
        dyn_vals.clone(),
        cstrings.clone(),
        false,
        &add_ctx,
                    )?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn exec_arm_stack_or_modify_property(
        &mut self,
        t: &str,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        let prop_name = map.get("Property").and_then(Value::as_str).unwrap_or("");
        let val = self.eval_dynamic_value(
            map.get("ModifyValue")
                .or_else(|| map.get("PropertyValue"))
                .or_else(|| map.get("Value")),
            ctx,
            0.0,
        );
        if t == "RPG.GameCore.ModifyProperty" && prop_name == "CurExtraSpecialSP" {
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
            for tid in targets {
                if tid.is_empty() || tid == "__LEVEL__" {
                    continue;
                }
                let Some(cur_val) = self.get_entity(&tid).map(|e| e.extra_special_sp) else {
                    continue;
                };
                let raw_nxt = match mfunc {
                    "Set" => val,
                    "Sub" | "Minus" => cur_val - val,
                    _ => cur_val + val,
                };
                let max_extra = self
                    .modifier_engine
                    .get_modifier_property_sum(&tid, "MaxExtraSpecialSP");
                let nxt = if max_extra > 0.0 {
                    raw_nxt.clamp(0.0, max_extra)
                } else {
                    raw_nxt.max(0.0)
                };
                if let Some(e) = self.get_entity_mut(&tid) {
                    e.extra_special_sp = nxt;
                }
                self.check_property_changes(Some(&tid))?;
            }
            return Ok(());
        }
        let is_refresh = map.get("IsRefresh").and_then(Value::as_bool).unwrap_or(false)
            || t == "RPG.GameCore.ModifyProperty"
            || ctx.stack_property_force_refresh;
        let is_convert = prop_name.ends_with("Convert");
        if let Some(uid) = ctx.modifier_uid {
            let is_deferred = self.deferred_hp_sync_uids.contains(&uid);
            let owner_opt = self
                .modifier_engine
                .get_modifier(uid)
                .map(|m| m.owner_id.clone());
            if t == "RPG.GameCore.StackProperty"
                && map.get("AliveOnly").and_then(Value::as_bool).unwrap_or(true)
            {
                if let Some(oid) = owner_opt.as_deref() {
                    if oid != "__LEVEL__"
                        && oid != "__LIGHT_TEAM__"
                        && self.get_entity(oid).is_some_and(|e| e.vm_limbo_pending)
                    {
                        return Ok(());
                    }
                }
            }
            let old_max = if !is_deferred && is_max_hp_affecting_prop(prop_name) {
                owner_opt
                    .as_deref()
                    .map(|oid| self.calculate_entity_stat(oid, StatType::MaxHpPercent, false, None))
            } else {
                None
            };
            let property_trace_before = if self.internal_trace.is_enabled() {
                self.modifier_engine.get_modifier(uid).and_then(|m| {
                    (!m.destroyed).then(|| {
                        (
                            m.owner_id.clone(),
                            m.name.clone(),
                            m.properties.get(prop_name).copied(),
                        )
                    })
                })
            } else {
                None
            };
            self.modifier_engine
                .stack_property(uid, prop_name, val, is_convert, is_refresh);
            if let Some((owner, modifier, before)) = property_trace_before {
                let after = self
                    .modifier_engine
                    .get_modifier(uid)
                    .and_then(|m| m.properties.get(prop_name).copied());
                let (shadow_base, shadow_convert) =
                    if let Some(link) = crate::vm::verified_dynamic::official_base_convert_link(
                        prop_name,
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
                    t,
                    Some(owner.clone()),
                    &modifier,
                    uid,
                    prop_name,
                    after,
                    shadow_base,
                    shadow_convert,
                );
                self.internal_trace.record(
                    self.current_av,
                    crate::internal_trace::InternalEventKind::PropertyWrite {
                        site: t.to_string(),
                        owner: Some(owner),
                        modifier,
                        uid,
                        property: prop_name.to_string(),
                        requested: val,
                        is_refresh,
                        is_convert,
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
                    if prop_name == "DirtyHPRatio" {
                        self.recompute_dirty_hp_ratio(&oid)?;
                    } else if prop_name == "SpeedOverride" {
                        let cur_val = self
                            .modifier_engine
                            .get_modifier(uid)
                            .and_then(|m| m.properties.get("SpeedOverride").copied())
                            .unwrap_or(val);
                        self.apply_speed_override_side_effect(&oid, cur_val);
                    } else if prop_name == "BaseSpeed" {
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

    pub(crate) fn exec_arm_set_modifier_dynamic_value(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        let kh = map
            .get("DynamicKey")
            .or_else(|| map.get("Key"))
            .and_then(parse_hash_from_value)
            .unwrap_or(0);
        let val = self.eval_dynamic_value(
            map.get("NewValue").or_else(|| map.get("Value")),
            ctx,
            0.0,
        );
        let mfunc = map
            .get("ModifyFunction")
            .and_then(Value::as_str)
            .unwrap_or("Set");
        let mod_name = resolve_custom_str(map.get("ModifierName"), ctx);
        let mut target_uids: Vec<u64> = Vec::new();
        if !mod_name.is_empty() {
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
                target_uids.extend(
                    self.modifier_engine
                        .get_owner_modifier_uids(&tid, Some(&mod_name)),
                );
            }
        } else if let Some(uid) = ctx.modifier_uid {
            target_uids.push(uid);
        }
        for uid in target_uids {
            let (old_val, new_val) = self.modifier_engine.update_dynamic_value(uid, kh, |old| {
                match mfunc {
                    "Add" => old + val,
                    "Sub" | "Minus" => old - val,
                    "Multiply" | "Mul" => old * val,
                    "MaxSet" => old.max(val),
                    "MinSet" => old.min(val),
                    _ => val,
                }
            });
            if (new_val - old_val).abs() > 1e-12 {
                self.check_dynamic_value_changes(None, Some(uid), kh, old_val, new_val)?;
            }
        }
        Ok(())
    }

    pub(crate) fn exec_arm_dispel_status(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.sync_views_fast();
        let targets = resolve_target_type(self, map.get("TargetType"), ctx);
        let limit = self
            .eval_dynamic_value(map.get("Numbers"), ctx, 99.0)
            .round_ties_even()
            .max(0.0) as usize;
        let req_flags: FxHashSet<String> = map
            .get("BehaviorFlags")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let last_added = map
            .get("Order")
            .and_then(Value::as_str)
            .unwrap_or("LastAdded")
            == "LastAdded";
        let only_alive = map
            .get("OnlyAlive")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        for tid in targets {
            if only_alive
                && tid != "__LEVEL__"
                && !self
                    .get_entity(&tid)
                    .is_some_and(|e| e.death_state() == crate::entity::DeathState::Alive)
            {
                continue;
            }
            let uids = self.modifier_engine.get_owner_modifier_uids(&tid, None);
            let mut cands: Vec<(bool, u64)> = Vec::new();
            for uid in uids {
                let Some(m) = self.modifier_engine.get_modifier(uid) else {
                    continue;
                };
                let def_opt = self.bundle.lookup_modifier_with_ref(
                    &m.name,
                    &m.reference_mod_name,
                    &m.ability_name,
                );
                let dispellable = self.bundle.can_dispel_modifier_for_name(
                    &m.name,
                    def_opt,
                    &m.behavior_flags,
                );
                if m.halo_parent_uid.is_some() || !dispellable {
                    continue;
                }
                let matched = if !req_flags.is_empty() {
                    m.behavior_flags.iter().any(|f| req_flags.contains(f))
                } else {
                    m.status_type == "Debuff"
                        || m.behavior_flags.contains("STAT_CTRL")
                        || m.behavior_flags.contains("DisableAction")
                        || m.properties
                            .get("AllDamageTypeTakenRatio")
                            .copied()
                            .unwrap_or(0.0)
                            > 0.0
                };
                if matched {
                    let hi = m.behavior_flags.contains("DispelPriorityHigh");
                    cands.push((hi, uid));
                }
            }
            if last_added {
                cands.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
            } else {
                cands.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            }
            for (_, uid) in cands.into_iter().take(limit) {
                let need_dispel_event = self
                    .modifier_engine
                    .has_event_listeners("OnModifierDispel", Some(&tid))
                    || self
                        .modifier_engine
                        .has_event_listeners("OnListenModifierDispel", None);
                let dispel_meta = if need_dispel_event {
                    self.modifier_engine.get_modifier(uid).map(|m| {
                        (
                            m.name.clone(),
                            m.behavior_flags.iter().cloned().collect::<Vec<_>>(),
                            m.status_type.clone(),
                        )
                    })
                } else {
                    None
                };
                self.destroy_modifier_with_lifecycle(uid)?;
                if let Some((mod_name, mod_flags, mod_status)) = dispel_meta {
                    let mut dispel_ctx = ExecutionContext::new(&ctx.caster_id, &ctx.ability_name);
                    dispel_ctx.param_entity_id = Some(tid.clone());
                    dispel_ctx.param_entity2_id = Some(ctx.caster_id.clone());
                    dispel_ctx.callback_modifier_name = mod_name;
                    dispel_ctx.callback_behavior_flags = mod_flags;
                    dispel_ctx.callback_status_type = mod_status;
                    dispel_ctx.callback_modifier_uid = Some(uid);
                    self.dispatch_event_ex("OnModifierDispel", Some(&tid), None, &mut dispel_ctx)?;
                    self.dispatch_event_ex("OnListenModifierDispel", None, None, &mut dispel_ctx)?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn exec_arm_add_behavior_flag_for_modifier(
        &mut self,
        t: &str,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.sync_views_fast();
        let is_add = t == "RPG.GameCore.AddBehaviorFlagForModifier";
        let targets = resolve_target_type(self, map.get("TargetType"), ctx);
        let mname = str_val(map.get("ModifierName"));
        let raw_key = if is_add {
            "AddBehaviorFlags"
        } else {
            "RemoveBehaviorFlags"
        };
        let flags: Vec<String> = map
            .get(raw_key)
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if !flags.is_empty() {
            let caster_filter: Option<FxHashSet<String>> = map
                .get("CasterFilter")
                .map(|cf| resolve_target_type(self, Some(cf), ctx).into_iter().collect());
            for tid in targets {
                let uids = self.modifier_engine.get_owner_modifier_uids(
                    &tid,
                    if mname.is_empty() { None } else { Some(mname.as_str()) },
                );
                for uid in uids {
                    let mut tb_delta: isize = 0;
                    if let Some(m) = self.modifier_engine.get_modifier_mut(uid) {
                        if caster_filter
                            .as_ref()
                            .is_some_and(|cf| !cf.contains(&m.caster_id))
                        {
                            continue;
                        }
                        for fl in &flags {
                            if is_add {
                                if m.behavior_flags.insert(fl.clone()) && fl == "TeamBlock" {
                                    tb_delta += 1;
                                }
                            } else if m.behavior_flags.remove(fl) && fl == "TeamBlock" {
                                tb_delta -= 1;
                            }
                        }
                    }
                    if tb_delta > 0 {
                        self.modifier_engine.record_team_block_uid(uid);
                    } else if tb_delta < 0 {
                        self.modifier_engine.remove_team_block_uid(uid);
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn exec_arm_set_modifier_value(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
        by_flag: bool,
    ) -> Result<(), String> {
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
        let mname = str_val(map.get("ModifierName"));
        let value_type_present = map.contains_key("ValueType");
        let modify_function_present = map.contains_key("ModifyFunction");
        let modify_function_is_string = map
            .get("ModifyFunction")
            .is_some_and(Value::is_string);
        let value_present = map.contains_key("Value");
        let mfunc = map
            .get("ModifyFunction")
            .and_then(Value::as_str)
            .unwrap_or("Set");
        // 4.8.0 verified runtime behavior:
        // all 5 hotfix gates stayed `0x00` in battle, and omitted `ValueType`
        // resolved to `ModifierValueType::Count (0)` on both
        // `MAvatar_Evernight_00_UltraMode_Energy` (`count 4->3->2, layer=0`) and
        // `MCommon_FastAction` (`operand=1, count 1->1, layer=0`).
        let vtype = map
            .get("ValueType")
            .and_then(Value::as_str)
            .unwrap_or("Count");
        let def_val = if mfunc == "Add" { -1.0 } else { 0.0 };
        let val = self.eval_dynamic_value(map.get("Value"), ctx, def_val);
        let lifetime_shadow_op = if !modify_function_present || modify_function_is_string {
            match mfunc {
                // PropertyModifyFunction discriminants from r6 metadata.
                "Set" => Some(1),
                "Add" => Some(2),
                "Mul" => Some(3),
                _ => None,
            }
        } else {
            // A present-but-non-string field is malformed for the shadow;
            // do not treat it as an omitted constructor-default Set.
            None
        };
        let reference_default_value_type = if value_type_present {
            vtype.to_string()
        } else {
            "Count".to_string()
        };
        let reference_default_modify_function = if modify_function_present {
            mfunc.to_string()
        } else {
            "Set".to_string()
        };
        let reference_default_value = if value_present { val } else { -1.0 };
        let mut uids_to_modify: Vec<u64> = Vec::new();
        if by_flag {
            let flags = map.get("ModifierBehaviorFlags").and_then(Value::as_array)
                .ok_or_else(|| "SetModifierValueByBehaviorFlag requires ModifierBehaviorFlags".to_owned())?;
            for tid in &targets {
                for uid in self.modifier_engine.get_owner_modifier_uids(tid, None) {
                    if self.modifier_engine.get_modifier(uid).is_some_and(|m| {
                        flags.iter().filter_map(Value::as_str).any(|f| m.behavior_flags.contains(f))
                    }) {
                        uids_to_modify.push(uid);
                    }
                }
            }
        } else if mname == "ParamModifier" {
            if let Some(cb_uid) = ctx.callback_modifier_uid {
                uids_to_modify.push(cb_uid);
            }
        } else if mname.is_empty() {
            if let Some(u) = ctx.modifier_uid {
                uids_to_modify.push(u);
            }
        } else {
            for tid in &targets {
                uids_to_modify.extend(
                    self.modifier_engine
                        .get_owner_modifier_uids(tid, Some(&mname)),
                );
            }
        }
        let mut to_destroy: Vec<u64> = Vec::new();
        let trace_enabled = self.internal_trace.is_enabled();
        let site = if by_flag { "task.SetModifierValueByBehaviorFlag" } else { "task.SetModifierValue" };
        let mut value_trace_events = Vec::new();
        let mut lifetime_shadow_events = Vec::new();
        for uid in uids_to_modify {
            if let Some(m) = self.modifier_engine.by_uid.get_mut(&uid) {
                let trace_before = trace_enabled.then(|| {
                    (
                        m.owner_id.clone(),
                        m.name.clone(),
                        m.layer,
                        m.life_time,
                    )
                });
                let mut destroy_requested = false;
                if vtype == "LifeTime" {
                    if let Some(cur) = m.life_time {
                        match mfunc {
                            "Add" => {
                                let next = cur + val;
                                m.life_time = Some(next);
                                if next <= 0.0 {
                                    to_destroy.push(uid);
                                    destroy_requested = true;
                                }
                            }
                            "Sub" | "Minus" => {
                                let next = (cur - val).max(0.0);
                                m.life_time = Some(next);
                                if next <= 0.0 {
                                    to_destroy.push(uid);
                                    destroy_requested = true;
                                }
                            }
                            "Mul" => {
                                let next = cur * val;
                                m.life_time = Some(next);
                                if next <= 0.0 {
                                    to_destroy.push(uid);
                                    destroy_requested = true;
                                }
                            }
                            _ => {
                                if val < 0.0 {
                                    m.life_time = None;
                                } else {
                                    m.life_time = Some(val);
                                    if val <= 0.0 {
                                        to_destroy.push(uid);
                                        destroy_requested = true;
                                    }
                                }
                            }
                        }
                    }
                } else if vtype == "Count" {
                    // Official `ModifierValueType::Count = 0` (`BaseModifierInstance._Count +0x80`):
                    // clamp to `max(0, new)` and destroy with `CountZero (9)` whenever `<= 0`
                    // without `RetainCountZero (0x3F)`, regardless of `ModifyFunction`.
                    let cur_count = if m.count >= 0 { m.count } else { m.layer };
                    let new_count = match mfunc {
                        "Add" => (cur_count as f64 + val).round().max(0.0) as i32,
                        "Sub" | "Minus" => (cur_count as f64 - val).round().max(0.0) as i32,
                        "Mul" => (cur_count as f64 * val).round().max(0.0) as i32,
                        _ => val.round().max(0.0) as i32,
                    };
                    m.count = new_count;
                    m.layer = new_count;
                    if m.count <= 0 && !m.behavior_flags.contains("RetainCountZero") {
                        to_destroy.push(uid);
                        destroy_requested = true;
                    }
                } else if vtype == "Layer" {
                    // Official `ModifierValueType::Layer = 1` (`TurnBasedModifierInstance._Layer +0x250`):
                    // updating Layer to 0 does NOT trigger `Destroy(CountZero = 9)`.
                    let new_layer = match mfunc {
                        "Add" => (m.layer as f64 + val).round().max(0.0) as i32,
                        "Sub" | "Minus" => (m.layer as f64 - val).round().max(0.0) as i32,
                        "Mul" => (m.layer as f64 * val).round().max(0.0) as i32,
                        _ => val.round().max(0.0) as i32,
                    };
                    m.layer = new_layer;
                }
                if let Some((owner, modifier, before_layer, before_life_time)) = trace_before {
                    if value_type_present && value_present && vtype == "LifeTime" {
                        if let Some(op_type) = lifetime_shadow_op {
                            if let Some(shadow) =
                                crate::vm::verified_modifier::shadow_explicit_lifetime_set(
                                    before_life_time,
                                    val,
                                    op_type,
                                    m.life_time,
                                    destroy_requested,
                                )
                            {
                                lifetime_shadow_events.push(
                                    crate::internal_trace::InternalEventKind::ModifierValueSetLifetimeShadow {
                                        site: site.to_owned(),
                                        owner: owner.clone(),
                                        modifier: modifier.clone(),
                                        uid,
                                        modify_function: mfunc.to_string(),
                                        modify_function_present,
                                        requested: val,
                                        before_life_time,
                                        legacy_after_life_time: m.life_time,
                                        legacy_destroy_requested: destroy_requested,
                                        modeled_before_current_life: shadow.before_current_life,
                                        modeled_before_init_life_time: shadow.before_init_life_time,
                                        modeled_operand: shadow.operand,
                                        modeled_after_current_life: shadow.after_current_life,
                                        modeled_after_init_life_time: shadow.after_init_life_time,
                                        modeled_after_life_time: shadow.modeled_after_life_time,
                                        modeled_value_change_notifications: shadow
                                            .modeled_value_change_notifications,
                                        modeled_remove_requests: shadow.modeled_remove_requests,
                                        value_matched: shadow.value_matched,
                                        destroy_matched: shadow.destroy_matched,
                                        matched: shadow.matched,
                                    },
                                );
                            }
                        }
                    }
                    value_trace_events.push(crate::internal_trace::InternalEventKind::ModifierValueSet {
                        site: site.to_owned(),
                        owner,
                        modifier,
                        uid,
                        value_type: vtype.to_string(),
                        modify_function: mfunc.to_string(),
                        requested: val,
                        before_layer,
                        after_layer: m.layer,
                        before_life_time,
                        after_life_time: m.life_time,
                        destroy_requested,
                        config_value_type_present: value_type_present,
                        config_modify_function_present: modify_function_present,
                        config_value_present: value_present,
                        reference_default_value_type: reference_default_value_type.clone(),
                        reference_default_modify_function: reference_default_modify_function.clone(),
                        reference_default_value,
                    });
                }
            }
        }
        for event in value_trace_events {
            self.internal_trace.record(self.current_av, event);
        }
        for event in lifetime_shadow_events {
            self.internal_trace.record(self.current_av, event);
        }
        let destroy_source = if vtype == "LifeTime" {
            ModifierDeathSource::LifeStep
        } else {
            ModifierDeathSource::CountZero
        };
        for uid in to_destroy {
            self.destroy_modifier_with_source(uid, destroy_source)?;
        }
        Ok(())
    }

    pub(crate) fn exec_arm_modify_add_modifier_bind_value(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        let unique_key = str_val(map.get("UniqueKey"));
        let target_behavior_flags: Vec<String> = map
            .get("TargetBehaviorFlagList")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let life_time_delta = self.eval_dynamic_value(map.get("LifeTimeDelta"), ctx, 0.0);
        if target_behavior_flags.is_empty() || life_time_delta == 0.0 {
            return Ok(());
        }
        self.modifier_engine
            .set_bind_value_delta(crate::vm::modifier_engine::ModifierBindValueDelta {
                owner_id: ctx
                    .modifier_owner_id
                    .clone()
                    .unwrap_or_else(|| ctx.caster_id.clone()),
                unique_key,
                target_behavior_flags,
                life_time_delta,
                source_modifier_uid: ctx.modifier_uid,
            });
        Ok(())
    }

}
