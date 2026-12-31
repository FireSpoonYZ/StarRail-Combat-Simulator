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

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub(in crate::vm) enum DynamicWrite {
    Set(f64),
    Add { delta: f64, lo: Option<f64>, hi: Option<f64> },
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(in crate::vm) struct DynamicTargets {
    map: serde_json::Map<String, Value>,
    key: i32,
    write: DynamicWrite,
    targets: Vec<String>,
}

impl DynamicTargets {
    pub(in crate::vm) fn resume(self, world: &mut BattleWorld, ctx: &mut ExecutionContext) -> RunResult {
        world.run_dynamic_targets(&self.map, ctx, self.key, self.write, self.targets, true)
    }
}

impl BattleWorld {
    pub fn read_property(&self, entity_name: &str, prop_name: &str) -> f64 {
        if prop_name == "AdditionalBP" {
            return self.entity_boost_points.get(entity_name).copied().unwrap_or(0.0);
        }
        if prop_name == "Shield" && entity_name == "__LIGHT_TEAM__" {
            return self
                .modifier_engine
                .owner_modifier_uids_slice("__LIGHT_TEAM__", None)
                .iter()
                .filter_map(|&uid| {
                    let m = self.modifier_engine.get_modifier(uid)?;
                    if m.destroyed || m.shield_value <= 0.0 {
                        None
                    } else {
                        Some(m.shield_value)
                    }
                })
                .fold(0.0_f64, f64::max);
        }
        let Some(idx) = self.entities.iter().position(|e| e.name == entity_name) else {
            return 0.0;
        };
        match prop_name {
            "Shield" => self.entities[idx].shield,
            "CurrentHP" => self.entities[idx].current_hp,
            "NegativeHP" => self.entities[idx].negative_hp,
            "MaxHP" => self.calculate_entity_stat_ref(entity_name, StatType::MaxHpPercent, false, None),
            "BaseHP" => {
                let e = &self.entities[idx];
                if e.base_white_hp > 0.0 { e.base_white_hp } else { e.base_max_hp }
            }
            "HPRatio" => {
                let max_hp = self.calculate_entity_stat_ref(entity_name, StatType::MaxHpPercent, false, None);
                if max_hp > 0.0 { self.entities[idx].current_hp / max_hp } else { 1.0 }
            }
            "Attack" | "AttackDelta" | "AttackAddedRatio" => {
                self.calculate_entity_stat_ref(entity_name, StatType::AtkBase, false, None)
            }
            "BaseAttack" => {
                let e = &self.entities[idx];
                if e.base_white_atk > 0.0 { e.base_white_atk } else { e.base_atk }
            }
            "Defence" | "DefenceDelta" | "DefenceAddedRatio" => {
                self.calculate_entity_stat_ref(entity_name, StatType::Def, false, None)
            }
            "BaseDefence" => {
                let e = &self.entities[idx];
                if e.base_white_def > 0.0 { e.base_white_def } else { e.base_def }
            }
            "Speed" => self.calculate_entity_stat_ref(entity_name, StatType::Speed, false, None),
            "BaseSpeed" => {
                let e = &self.entities[idx];
                if e.base_white_speed > 0.0 { e.base_white_speed } else { e.base_speed }
            }
            "CriticalChanceBase" | "CriticalChance" => {
                self.calculate_entity_stat_ref(entity_name, StatType::CritRate, false, None)
            }
            "CriticalDamageBase" | "CriticalDamage" => {
                self.calculate_entity_stat_ref(entity_name, StatType::CritDmg, false, None)
            }
            "AllDamageTypeAddedRatio" => {
                self.calculate_entity_stat_ref(entity_name, StatType::DmgBoost, false, None)
            }
            "BreakDamageAddedRatioBase" => {
                let mut val = self.calculate_entity_stat_ref(entity_name, StatType::BreakEffect, true, None);
                if self.entities[idx].is_memosprite {
                    if let Some(master) = self.entities[idx].master_name.as_deref() {
                        val = val.max(self.calculate_entity_stat_ref(master, StatType::BreakEffect, true, None));
                    }
                }
                val
            }
            "BreakDamageAddedRatio" => {
                let mut val = self.calculate_entity_stat_ref(entity_name, StatType::BreakEffect, false, None);
                if self.entities[idx].is_memosprite {
                    if let Some(master) = self.entities[idx].master_name.as_deref() {
                        val = val.max(self.calculate_entity_stat_ref(master, StatType::BreakEffect, false, None));
                    }
                }
                val
            }
            "HealRatioBase" => self.calculate_entity_stat_ref(entity_name, StatType::OutgoingHealing, false, None),
            "StatusProbabilityBase" | "StatusProbability" => {
                self.calculate_entity_stat_ref(entity_name, StatType::Ehr, false, None)
            }
            "StatusResistanceBase" | "StatusResistance" => {
                self.calculate_entity_stat_ref(entity_name, StatType::EffectRes, false, None)
            }
            "SPRatioBase" => self.calculate_entity_stat_ref(entity_name, StatType::Err, false, None),
            "StanceBreakAddedRatio" => {
                self.calculate_entity_stat_ref(entity_name, StatType::BreakEfficiency, false, None)
            }
            "Level" => self.entities[idx].level as f64,
            "ElationDamageAddedRatioBase" => {
                self.calculate_entity_stat_ref(entity_name, StatType::Elation, true, None)
            }
            "ElationDamageAddedRatio" => {
                self.calculate_entity_stat_ref(entity_name, StatType::Elation, false, None)
            }
            "ElationDamageExtraAddedRatio" => {
                self.calculate_entity_stat_ref(entity_name, StatType::ElationExtra, false, None)
            }
            "CurrentSP" | "CurrentSpecialSP" => self.entities[idx].energy,
            "MaxSP" | "MaxSpecialSP" => self.entities[idx].max_energy,
            "CurExtraSpecialSP" => self.entities[idx].extra_special_sp,
            "MaxExtraSpecialSP" => self
                .modifier_engine
                .get_modifier_property_sum(entity_name, "MaxExtraSpecialSP"),
            "SPRatio" => {
                let e = &self.entities[idx];
                if e.max_energy > 0.0 { e.energy / e.max_energy } else { 0.0 }
            }
            "CurrentStance" => {
                let cur_t = self.entities[idx].current_toughness;
                if cur_t <= 0.0 && self.entities[idx].red_stance_active {
                    self.entities[idx].current_red_stance
                } else {
                    cur_t
                }
            }
            "MaxStance" => self.entities[idx].max_toughness,
            "ActionDelay" => {
                let spd = self.calculate_entity_stat_ref(entity_name, StatType::Speed, false, None);
                self.entities[idx].remaining_av(spd) / 10.0
            }
            "RallyHP" => self
                .modifier_engine
                .owner_prop_uids_slice(entity_name)
                .iter()
                .filter_map(|&uid| self.modifier_engine.get_modifier(uid))
                .filter(|m| !m.stats_detached)
                .map(|m| m.properties.get("RallyHP").copied().unwrap_or(0.0))
                .sum(),
            _ => {
                if let Some(base_prop) = convert_property_pair(prop_name) {
                    self.modifier_engine
                        .sum_convert_property(entity_name, prop_name, base_prop)
                } else {
                    self.modifier_engine
                        .get_modifier_property_sum(entity_name, prop_name)
                }
            }
        }
    }

    pub fn read_property_mut(&mut self, entity_name: &str, prop_name: &str) -> f64 {
        if prop_name == "Shield" && entity_name == "__LIGHT_TEAM__" {
            return self
                .modifier_engine
                .owner_modifier_uids_slice("__LIGHT_TEAM__", None)
                .iter()
                .filter_map(|&uid| {
                    let m = self.modifier_engine.get_modifier(uid)?;
                    if m.destroyed || m.shield_value <= 0.0 {
                        None
                    } else {
                        Some(m.shield_value)
                    }
                })
                .fold(0.0_f64, f64::max);
        }
        let Some(idx) = self.entities.iter().position(|e| e.name == entity_name) else {
            return 0.0;
        };
        match prop_name {
            "Shield" => self.entities[idx].shield,
            "CurrentHP" => self.entities[idx].current_hp,
            "NegativeHP" => self.entities[idx].negative_hp,
            "MaxHP" => self.calculate_entity_stat(entity_name, StatType::MaxHpPercent, false, None),
            "BaseHP" => {
                let e = &self.entities[idx];
                if e.base_white_hp > 0.0 { e.base_white_hp } else { e.base_max_hp }
            }
            "HPRatio" => {
                let max_hp =
                    self.calculate_entity_stat(entity_name, StatType::MaxHpPercent, false, None);
                if max_hp > 0.0 {
                    self.entities[idx].current_hp / max_hp
                } else {
                    1.0
                }
            }
            "Attack" | "AttackDelta" | "AttackAddedRatio" => {
                self.calculate_entity_stat(entity_name, StatType::AtkBase, false, None)
            }
            "BaseAttack" => {
                let e = &self.entities[idx];
                if e.base_white_atk > 0.0 { e.base_white_atk } else { e.base_atk }
            }
            "Defence" | "DefenceDelta" | "DefenceAddedRatio" => {
                self.calculate_entity_stat(entity_name, StatType::Def, false, None)
            }
            "BaseDefence" => {
                let e = &self.entities[idx];
                if e.base_white_def > 0.0 { e.base_white_def } else { e.base_def }
            }
            "Speed" => self.calculate_entity_stat(entity_name, StatType::Speed, false, None),
            "BaseSpeed" => {
                let e = &self.entities[idx];
                if e.base_white_speed > 0.0 { e.base_white_speed } else { e.base_speed }
            }
            "CriticalChanceBase" | "CriticalChance" => {
                self.calculate_entity_stat(entity_name, StatType::CritRate, false, None)
            }
            "CriticalDamageBase" | "CriticalDamage" => {
                self.calculate_entity_stat(entity_name, StatType::CritDmg, false, None)
            }
            "AllDamageTypeAddedRatio" => {
                self.calculate_entity_stat(entity_name, StatType::DmgBoost, false, None)
            }
            "BreakDamageAddedRatioBase" => {
                let mut val = self.calculate_entity_stat(entity_name, StatType::BreakEffect, true, None);
                if self.entities[idx].is_memosprite {
                    if let Some(master) = self.entities[idx].master_name.clone() {
                        val = val.max(self.calculate_entity_stat(&master, StatType::BreakEffect, true, None));
                    }
                }
                val
            }
            "BreakDamageAddedRatio" => {
                let mut val = self.calculate_entity_stat(entity_name, StatType::BreakEffect, false, None);
                if self.entities[idx].is_memosprite {
                    if let Some(master) = self.entities[idx].master_name.clone() {
                        val = val.max(self.calculate_entity_stat(&master, StatType::BreakEffect, false, None));
                    }
                }
                val
            }
            "HealRatioBase" => {
                self.calculate_entity_stat(entity_name, StatType::OutgoingHealing, false, None)
            }
            "StatusProbabilityBase" | "StatusProbability" => {
                self.calculate_entity_stat(entity_name, StatType::Ehr, false, None)
            }
            "StatusResistanceBase" | "StatusResistance" => {
                self.calculate_entity_stat(entity_name, StatType::EffectRes, false, None)
            }
            "SPRatioBase" => {
                self.calculate_entity_stat(entity_name, StatType::Err, false, None)
            }
            "StanceBreakAddedRatio" => {
                self.calculate_entity_stat(entity_name, StatType::BreakEfficiency, false, None)
            }
            "Level" => self.entities[idx].level as f64,
            "ElationDamageAddedRatioBase" => {
                self.calculate_entity_stat(entity_name, StatType::Elation, true, None)
            }
            "ElationDamageAddedRatio" => {
                self.calculate_entity_stat(entity_name, StatType::Elation, false, None)
            }
            "ElationDamageExtraAddedRatio" => {
                self.calculate_entity_stat(entity_name, StatType::ElationExtra, false, None)
            }
            "CurrentSP" | "CurrentSpecialSP" => self.entities[idx].energy,
            "MaxSP" | "MaxSpecialSP" => self.entities[idx].max_energy,
            "CurExtraSpecialSP" => self.entities[idx].extra_special_sp,
            "MaxExtraSpecialSP" => self
                .modifier_engine
                .get_modifier_property_sum(entity_name, "MaxExtraSpecialSP"),
            "SPRatio" => {
                let e = &self.entities[idx];
                if e.max_energy > 0.0 { e.energy / e.max_energy } else { 0.0 }
            }
            "CurrentStance" => {
                let cur_t = self.entities[idx].current_toughness;
                if cur_t <= 0.0 && self.entities[idx].red_stance_active {
                    self.entities[idx].current_red_stance
                } else {
                    cur_t
                }
            }
            "MaxStance" => self.entities[idx].max_toughness,
            "ActionDelay" => {
                let spd = self.calculate_entity_stat(entity_name, StatType::Speed, false, None);
                self.entities[idx].remaining_av(spd) / 10.0
            }
            "AdditionalBP" => self.entity_boost_points.get(entity_name).copied().unwrap_or(0.0),
            "RallyHP" => self
                .modifier_engine
                .owner_prop_uids_slice(entity_name)
                .iter()
                .filter_map(|&uid| self.modifier_engine.get_modifier(uid))
                .filter(|m| !m.stats_detached)
                .map(|m| m.properties.get("RallyHP").copied().unwrap_or(0.0))
                .sum(),
            _ => {
                if let Some(base_prop) = convert_property_pair(prop_name) {
                    self.modifier_engine
                        .sum_convert_property(entity_name, prop_name, base_prop)
                } else {
                    self.modifier_engine
                        .get_modifier_property_sum(entity_name, prop_name)
                }
            }
        }
    }

    #[inline]
    pub fn get_equip_dynamic(&self, owner: &str, ability: &str, key_hash: i32) -> Option<f64> {
        let entries = self.equip_dynamics.get(&key_hash)?;
        for (o, a, v) in entries {
            if o == owner && a == ability {
                return Some(*v);
            }
        }
        None
    }

    #[inline]
    pub fn set_equip_dynamic(&mut self, owner: String, ability: String, key_hash: i32, val: f64) {
        let entries = self.equip_dynamics.entry(key_hash).or_default();
        let mut previous = None;
        let mut found = false;
        for (o, a, v) in entries.iter_mut() {
            if *o == owner && *a == ability {
                previous = Some(*v);
                *v = val;
                found = true;
                break;
            }
        }
        if !found {
            entries.push((owner.clone(), ability.clone(), val));
        }
        if self.internal_trace.is_enabled() {
            self.internal_trace.record(
                self.current_av,
                crate::internal_trace::dynamic_write_event(
                    "world.set_equip_dynamic",
                    "equip_dynamic",
                    Some(owner),
                    None,
                    key_hash,
                    previous,
                    val,
                    val,
                ),
            );
        }
    }

    pub fn resolve_hash_value(&self, key_hash: i32, ctx: &ExecutionContext) -> f64 {
        self.resolve_hash_value_or(key_hash, ctx, 0.0)
    }

    pub(crate) fn resolve_hash_value_or(&self, key_hash: i32, ctx: &ExecutionContext, missing: f64) -> f64 {
        if let Some(td) = &ctx.template_dynamics {
            if let Some(&v) = td.get(&key_hash) {
                return v;
            }
        }
        if let Some(&v) = ctx.local_dynamics.get(&key_hash) {
            return v;
        }
        let mut mod_caster: Option<&str> = None;
        let mut mod_ability: Option<&str> = None;
        if let Some(uid) = ctx.modifier_uid {
            if let Some(m) = self.modifier_engine.get_modifier(uid) {
                if let Some(bv) = m.resolve_bound_value(key_hash) {
                    return bv;
                }
                if let Some(&v) = m.dynamic_values.get(&key_hash) {
                    return v;
                }
                mod_caster = Some(m.caster_id.as_str());
                if !m.ability_name.is_empty() {
                    mod_ability = Some(m.ability_name.as_str());
                }
            } else if let Some((mc, ma, dmap)) = self.modifier_engine.destroyed_dyn_cache.get(&uid) {
                if let Some(&v) = dmap.get(&key_hash) {
                    return v;
                }
                mod_caster = Some(mc.as_str());
                if !ma.is_empty() {
                    mod_ability = Some(ma.as_str());
                }
            }
        }
        let eff_ab = if !ctx.ability_name.is_empty() {
            ctx.ability_name.as_str()
        } else {
            mod_ability.unwrap_or("")
        };
        if !eff_ab.is_empty() {
            if let Some(entries) = self.equip_dynamics.get(&key_hash) {
                let oid_str = ctx.modifier_owner_id.as_deref();
                let cid_str = ctx.caster_id.as_str();
                if let Some(oid) = oid_str {
                    if let Some((_, _, v)) = entries.iter().find(|(o, a, _)| o == oid && a == eff_ab) {
                        return *v;
                    }
                }
                if oid_str != Some(cid_str) {
                    if let Some((_, _, v)) = entries.iter().find(|(o, a, _)| o == cid_str && a == eff_ab) {
                        return *v;
                    }
                }
                if let Some(mc) = mod_caster {
                    if mc != cid_str && oid_str != Some(mc) {
                        if let Some((_, _, v)) = entries.iter().find(|(o, a, _)| o == mc && a == eff_ab) {
                            return *v;
                        }
                    }
                }
                if let Some(master) = self.get_entity(cid_str).and_then(|e| e.master_name.as_deref()) {
                    if let Some((_, _, v)) = entries.iter().find(|(o, a, _)| o == master && a == eff_ab) {
                        return *v;
                    }
                }
            }
        }
        if let Some(entries) = self.entity_dynamics.get_hash_entries(key_hash) {
            let oid_str = ctx.modifier_owner_id.as_deref();
            let cid_str = ctx.caster_id.as_str();
            if entries.len() == 1 {
                let (ref o, v) = entries[0];
                let os = o.as_str();
                if oid_str == Some(os) || os == cid_str || mod_caster == Some(os) || os == "__LEVEL__" {
                    return v;
                }
                if self.get_entity(cid_str).and_then(|e| e.master_name.as_deref()) == Some(os) {
                    return v;
                }
            } else {
                if let Some(oid) = oid_str {
                    if let Some((_, v)) = entries.iter().find(|(o, _)| o == oid) {
                        return *v;
                    }
                }
                if oid_str != Some(cid_str) {
                    if let Some((_, v)) = entries.iter().find(|(o, _)| o == cid_str) {
                        return *v;
                    }
                }
                if let Some(mc) = mod_caster {
                    if mc != cid_str && oid_str != Some(mc) {
                        if let Some((_, v)) = entries.iter().find(|(o, _)| o == mc) {
                            return *v;
                        }
                    }
                }
                if let Some(master) = self.get_entity(cid_str).and_then(|e| e.master_name.as_deref()) {
                    if let Some((_, v)) = entries.iter().find(|(o, _)| o == master) {
                        return *v;
                    }
                }
                if let Some((_, v)) = entries.iter().find(|(o, _)| o == "__LEVEL__") {
                    return *v;
                }
            }
        }
        match key_hash {
            -1411713971 => ctx.change_value,
            -1309888788 => {
                let oid = ctx.modifier_owner_id.as_deref().unwrap_or(&ctx.caster_id);
                self.entity_views
                    .iter()
                    .find(|v| v.name == oid)
                    .map(|v| v.max_hp)
                    .or_else(|| self.get_entity(oid).map(|e| e.base_max_hp))
                    .unwrap_or(missing)
            }
            -1000084691 => {
                let oid = ctx.modifier_owner_id.as_deref().unwrap_or(&ctx.caster_id);
                self.get_entity(oid).map(|e| e.current_hp).unwrap_or(missing)
            }
            _ => missing,
        }
    }

    pub fn eval_dynamic_value(&self, spec: Option<&Value>, ctx: &ExecutionContext, default: f64) -> f64 {
        let Some(v) = spec else {
            return default;
        };
        match v {
            Value::Null => default,
            Value::Number(n) => n.as_f64().unwrap_or(default),
            Value::Bool(b) => if *b { 1.0 } else { 0.0 },
            Value::String(s) => s.parse::<f64>().unwrap_or(default),
            Value::Object(map) => {
                // Single pass over the BTreeMap avoids up to 5 separate tree descents.
                let mut is_dyn = false;
                let mut pe_val: Option<&Value> = None;
                let mut dk_val: Option<&Value> = None;
                let mut fv_val: Option<&Value> = None;
                let mut val_val: Option<&Value> = None;
                for (k, item) in map {
                    let kb = k.as_bytes();
                    match (kb.len(), kb.first().copied()) {
                        (9, Some(b'I')) if kb == b"IsDynamic" => {
                            is_dyn = item.as_bool().unwrap_or(false)
                        }
                        (11, Some(b'P')) if kb == b"PostfixExpr" => pe_val = Some(item),
                        (10, Some(b'D')) if kb == b"DynamicKey" => dk_val = Some(item),
                        (10, Some(b'F')) if kb == b"FixedValue" => fv_val = Some(item),
                        (5, Some(b'V')) if kb == b"Value" => val_val = Some(item),
                        _ => {}
                    }
                }
                let cached = |expr| self.bundle.with_postfix(expr, |pe| {
                    eval_compiled_expr(pe, &mut |h| self.resolve_hash_value(h, ctx)).unwrap_or(default)
                });
                if is_dyn {
                    if let Some(pe_v) = pe_val {
                        if let Some(value) = cached(pe_v) {
                            return value;
                        }
                        if let Ok(pe) = parse_postfix_expr(pe_v) {
                            return eval_compiled_expr(&pe, &mut |h| self.resolve_hash_value(h, ctx))
                                .unwrap_or(default);
                        }
                    }
                    if let Some(dk) = dk_val {
                        if let Some(h) = parse_hash_from_value(dk) {
                            return self.resolve_hash_value(h, ctx);
                        }
                    }
                }
                if let Some(fv) = fv_val {
                    if let Some(f) = fv.as_f64() {
                        return f;
                    }
                }
                if let Some(val) = val_val {
                    if let Some(f) = val.as_f64() {
                        return f;
                    }
                }
                if let Some(value) = pe_val.and_then(cached) {
                    return value;
                }
                let parsed = DynamicFloatSpec::from_json(v, default);
                parsed.eval(|h| self.resolve_hash_value(h, ctx), default)
            }
            _ => default,
        }
    }


    pub(crate) fn dyn_scope_entities(
        &self,
        map: &serde_json::Map<String, Value>,
        ctx: &ExecutionContext,
    ) -> Vec<String> {
        let scope = map.get("ContextScope").and_then(Value::as_str).unwrap_or("");
        if scope == "SummonerEntity" {
            let spec = map.get("TargetType");
            let default_spec = serde_json::json!({"Alias": "CasterSummoner"});
            let t = resolve_target_type(self, spec.or(Some(&default_spec)), ctx);
            return if let Some(first) = t.into_iter().next() {
                vec![first]
            } else {
                vec![ctx.caster_id.clone()]
            };
        }
        if scope == "TargetEntity" {
            if let Some(tt_spec) = map.get("TargetType") {
                return resolve_target_type(self, Some(tt_spec), ctx);
            }
            let tid = ctx
                .modifier_owner_id
                .clone()
                .unwrap_or_else(|| ctx.caster_id.clone());
            return vec![tid];
        }
        if let Some(tt_spec) = map.get("TargetType") {
            let t = resolve_target_type(self, Some(tt_spec), ctx);
            if !t.is_empty() {
                return t;
            }
        }
        if matches!(scope, "Modifier" | "ContextOwner") {
            let tid = ctx
                .modifier_owner_id
                .clone()
                .unwrap_or_else(|| ctx.caster_id.clone());
            return vec![tid];
        }
        vec![ctx.caster_id.clone()]
    }

    pub(crate) fn write_dynamic_to_target(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
        target_id: Option<&str>,
        kh: i32,
        val: f64,
    ) -> Result<(), String> {
        self.run_dynamic_target(map, ctx, target_id, kh, val, false).map_err(Stop::error)
    }

    pub(in crate::vm) fn run_dynamic_target(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
        target_id: Option<&str>,
        kh: i32,
        val: f64,
        can_suspend: bool,
    ) -> RunResult {
        let target_id = target_id.unwrap_or(&ctx.caster_id);
        if target_id.is_empty() {
            return Ok(());
        }
        let scope = map
            .get("TargetContextScope")
            .or_else(|| map.get("ContextScope"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let has_target_spec = map.contains_key("TargetType") || map.contains_key("ToTargetType");
        let mut mod_target: Option<u64> = None;
        if let Some(uid) = ctx.modifier_uid {
            if scope == "Modifier" || scope == "ContextModifier" {
                mod_target = Some(uid);
            } else if !matches!(
                scope,
                "ContextAbility"
                    | "ContextCaster"
                    | "ContextOwner"
                    | "SummonerEntity"
                    | "TargetEntity"
            ) {
                let belongs_to_mod = self.modifier_engine.get_modifier(uid).is_some_and(|m| {
                    let owner_ok = !has_target_spec || target_id == m.owner_id;
                    if !owner_ok {
                        return false;
                    }
                    m.dynamic_values.contains_key(&kh)
                        || self
                            .bundle
                            .lookup_modifier_with_ref(&m.name, &m.reference_mod_name, &m.ability_name)
                            .is_some_and(|def| def.dynamic_float_keys.contains(&kh))
                });
                if belongs_to_mod {
                    mod_target = Some(uid);
                }
            }
        }
        if (scope == "ContextAbility"
            || (scope.is_empty()
                && ctx.local_dynamics.contains_key(&kh)
                && (!has_target_spec || target_id == ctx.caster_id)))
            && mod_target.is_none()
        {
            let previous = ctx.local_dynamics.get(&kh).copied();
            ctx.local_dynamics.insert(kh, val);
            if self.internal_trace.is_enabled() {
                self.internal_trace.record(
                    self.current_av,
                    crate::internal_trace::dynamic_write_event(
                        "world.write_dynamic_to_target.local",
                        scope,
                        None,
                        None,
                        kh,
                        previous,
                        val,
                        val,
                    ),
                );
            }
        }
        if let Some(uid) = mod_target {
            let previous = self
                .modifier_engine
                .get_modifier(uid)
                .and_then(|m| m.dynamic_values.get(&kh).copied());
            let (old_val, _) = self.modifier_engine.update_dynamic_value(uid, kh, |_| val);
            if self.internal_trace.is_enabled() {
                self.internal_trace.record(
                    self.current_av,
                    crate::internal_trace::dynamic_write_event(
                        "world.write_dynamic_to_target.modifier",
                        scope,
                        Some(target_id.to_string()),
                        Some(uid),
                        kh,
                        previous,
                        val,
                        val,
                    ),
                );
            }
            self.run_dynamic_changes(None, Some(uid), kh, old_val, val, can_suspend)
        } else {
            if matches!(scope, "ContextModifier" | "Modifier") {
                return Ok(());
            }
            let eff_ab = if !ctx.ability_name.is_empty() {
                ctx.ability_name.as_str()
            } else if let Some(uid) = ctx.modifier_uid {
                self.modifier_engine
                    .get_modifier(uid)
                    .map(|m| m.ability_name.as_str())
                    .unwrap_or_default()
            } else {
                ""
            };
            if scope == "ContextAbility" {
                if !eff_ab.is_empty() {
                    let old_val = self
                        .get_equip_dynamic(target_id, eff_ab, kh)
                        .or_else(|| self.entity_dynamics.get_str(target_id, kh))
                        .unwrap_or(0.0);
                    self.set_equip_dynamic(target_id.to_string(), eff_ab.to_owned(), kh, val);
                    return self.run_dynamic_changes(
                        Some(target_id),
                        None,
                        kh,
                        old_val,
                        val,
                        can_suspend,
                    );
                }
                return Ok(());
            }
            if !eff_ab.is_empty() {
                // Probe immutably: even a failed get_mut would detach the fork's whole index.
                let slot = self.equip_dynamics.get(&kh).and_then(|entries| {
                    entries.iter().enumerate().find_map(|(i, (o, a, old))| {
                        (o == target_id && a == eff_ab).then_some((i, *old))
                    })
                });
                if let Some((i, old_val)) = slot {
                    if old_val.to_bits() != val.to_bits() {
                        self.equip_dynamics.get_mut(&kh).unwrap()[i].2 = val;
                    }
                    if self.internal_trace.is_enabled() {
                        self.internal_trace.record(
                            self.current_av,
                            crate::internal_trace::dynamic_write_event(
                                "world.write_dynamic_to_target.equip_existing",
                                scope,
                                Some(target_id.to_string()),
                                None,
                                kh,
                                Some(old_val),
                                val,
                                val,
                            ),
                        );
                    }
                    if target_id == "__LEVEL__" {
                        return self.run_dynamic_changes(Some(target_id), None, kh, old_val, val, can_suspend);
                    }
                }
            }
            self.run_entity_dynamic(target_id, kh, val, can_suspend)
        }
    }


    pub(crate) fn write_dynamic_scoped(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
        kh: i32,
        val: f64,
    ) -> Result<(), String> {
        self.run_dynamic_scoped(map, ctx, kh, val, false).map_err(Stop::error)
    }

    pub(in crate::vm) fn run_dynamic_scoped(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
        kh: i32,
        val: f64,
        can_suspend: bool,
    ) -> RunResult {
        let scope = map.get("ContextScope").and_then(Value::as_str).unwrap_or("");
        if scope == "ContextTaskTemplate"
            || (scope.is_empty()
                && ctx
                    .template_dynamics
                    .as_ref()
                    .is_some_and(|td| td.contains_key(&kh)))
        {
            let (previous, used_template) =
                if let Some(td) = ctx.template_dynamics.as_mut().map(std::sync::Arc::make_mut) {
                    let previous = td.get(&kh).copied();
                    td.insert(kh, val);
                    (previous, true)
                } else {
                    let previous = ctx.local_dynamics.get(&kh).copied();
                    ctx.local_dynamics.insert(kh, val);
                    (previous, false)
                };
            if self.internal_trace.is_enabled() {
                self.internal_trace.record(
                    self.current_av,
                    crate::internal_trace::dynamic_write_event(
                        if used_template {
                            "world.write_dynamic_scoped.template_dynamic"
                        } else {
                            "world.write_dynamic_scoped.local"
                        },
                        scope,
                        None,
                        None,
                        kh,
                        previous,
                        val,
                        val,
                    ),
                );
            }
            return Ok(());
        }
        if scope.is_empty() && !map.contains_key("TargetType") {
            let mut result = self.run_dynamic_target(map, ctx, None, kh, val, can_suspend);
            if let Err(Stop::Paused(p)) = &mut result { p.push_parent(ctx); }
            return result;
        }
        let targets = self.dyn_scope_entities(map, ctx);
        self.run_dynamic_targets(map, ctx, kh, DynamicWrite::Set(val), targets, can_suspend)
    }

    pub(in crate::vm) fn run_dynamic_targets(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
        kh: i32,
        write: DynamicWrite,
        targets: Vec<String>,
        can_suspend: bool,
    ) -> RunResult {
        let scope = map
            .get("TargetContextScope")
            .or_else(|| map.get("ContextScope"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let has_target_spec = map.contains_key("TargetType") || map.contains_key("ToTargetType");
        let mut targets = targets.into_iter();
        while let Some(tid) = targets.next() {
            let value = match write {
                DynamicWrite::Set(value) => value,
                DynamicWrite::Add { delta, lo, hi } => {
                    let mod_cur = if let Some(uid) = ctx.modifier_uid {
                        if scope == "Modifier" || scope == "ContextModifier" {
                            self.modifier_engine
                                .get_modifier(uid)
                                .and_then(|m| m.dynamic_values.get(&kh).copied())
                        } else if !matches!(
                            scope,
                            "ContextAbility"
                                | "ContextCaster"
                                | "ContextOwner"
                                | "SummonerEntity"
                                | "TargetEntity"
                        ) {
                            self.modifier_engine.get_modifier(uid).and_then(|m| {
                                let owner_ok = !has_target_spec || tid == m.owner_id;
                                let belongs = owner_ok
                                    && (m.dynamic_values.contains_key(&kh)
                                        || self
                                            .bundle
                                            .lookup_modifier_with_ref(
                                                &m.name,
                                                &m.reference_mod_name,
                                                &m.ability_name,
                                            )
                                            .is_some_and(|def| {
                                                def.dynamic_float_keys.contains(&kh)
                                            }));
                                if belongs {
                                    m.dynamic_values.get(&kh).copied()
                                } else {
                                    None
                                }
                            })
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    // A new target must not inherit the previous target's just-written counter.
                    let cur = if scope == "ContextAbility" {
                        ctx.local_dynamics
                            .get(&kh)
                            .copied()
                            .or_else(|| {
                                let eff_ab = self.effective_ability_name(ctx);
                                (!eff_ab.is_empty())
                                    .then(|| self.get_equip_dynamic(&tid, eff_ab, kh))
                                    .flatten()
                            })
                            .unwrap_or(0.0)
                    } else if scope == "ContextOwner" {
                        self.entity_dynamics.get_str(&tid, kh).unwrap_or(0.0)
                    } else {
                        mod_cur
                            .or_else(|| self.entity_dynamics.get_str(&tid, kh))
                            .unwrap_or_else(|| {
                                if tid != ctx.caster_id
                                    && (has_target_spec || scope == "TargetEntity")
                                {
                                    self.get_equip_dynamic(&tid, &ctx.ability_name, kh)
                                        .unwrap_or_default()
                                } else {
                                    self.resolve_hash_value(kh, ctx)
                                }
                            })
                    };
                    let mut nxt = cur + delta;
                    if let Some(mv) = lo {
                        nxt = nxt.max(mv);
                    }
                    if let Some(mv) = hi {
                        nxt = nxt.min(mv);
                    }
                    nxt
                }
            };
            let mut result = self.run_dynamic_target(map, ctx, Some(&tid), kh, value, can_suspend);
            if let Err(Stop::Paused(p)) = &mut result {
                p.push_parent(ctx);
                if targets.len() != 0 {
                    p.push_dynamic_targets(DynamicTargets {
                        map: map.clone(), key: kh, write, targets: targets.collect(),
                    });
                }
                return result;
            }
            result?;
        }
        Ok(())
    }

    pub(crate) fn set_entity_dynamic_and_notify(
        &mut self,
        entity_id: &str,
        key_hash: i32,
        new_val: f64,
    ) -> Result<(), String> {
        self.run_entity_dynamic(entity_id, key_hash, new_val, false).map_err(Stop::error)
    }

    pub(in crate::vm) fn run_entity_dynamic(
        &mut self,
        entity_id: &str,
        key_hash: i32,
        new_val: f64,
        can_suspend: bool,
    ) -> RunResult {
        let previous = self.entity_dynamics.insert_str(entity_id, key_hash, new_val);
        let old_val = previous.unwrap_or(0.0);
        if self.internal_trace.is_enabled() {
            self.internal_trace.record(
                self.current_av,
                crate::internal_trace::dynamic_write_event(
                    "world.set_entity_dynamic_and_notify",
                    "entity_dynamic",
                    Some(entity_id.to_string()),
                    None,
                    key_hash,
                    previous,
                    new_val,
                    new_val,
                ),
            );
        }
        let mut result = self.run_dynamic_changes(Some(entity_id), None, key_hash, old_val, new_val, can_suspend);
        if let Err(Stop::Paused(p)) = &mut result {
            p.push_derived(entity_id, key_hash, new_val, 0);
        }
        result?;
        self.run_derived(entity_id, key_hash, new_val, 0, can_suspend)
    }

    pub(in crate::vm) fn run_derived(
        &mut self, entity_id: &str, key: i32, value: f64, start: usize, can_suspend: bool,
    ) -> RunResult {
        let rules = hsr_data::character::DERIVED_ADDITIVE_DYNAMIC_RULES;
        for (index, rule) in rules.iter().enumerate().skip(start) {
            if !rule.propagate_at_runtime { continue; }
            let derived = if key == rule.bonus_hash {
                let Some(base) = self.entity_dynamics.get_str(entity_id, rule.base_hash) else { continue };
                base + value
            } else if key == rule.base_hash {
                value + self.entity_dynamics.get_str(entity_id, rule.bonus_hash).unwrap_or(0.0)
            } else {
                continue;
            };
            if self.entity_dynamics.get_str(entity_id, rule.derived_hash).is_none() { continue; }
            let mut result = self.run_entity_dynamic(entity_id, rule.derived_hash, derived, can_suspend);
            if let Err(Stop::Paused(p)) = &mut result {
                p.push_derived(entity_id, key, value, index + 1);
            }
            result?;
        }
        Ok(())
    }

    /// Trace-only observation for context-local/template dynamic writes that do
    /// not pass through `write_dynamic_target`. No production state is changed.
    pub(crate) fn trace_context_dynamic_write(
        &self,
        site: &str,
        scope: &str,
        key_hash: i32,
        previous: Option<f64>,
        value: f64,
    ) {
        if self.internal_trace.is_enabled() {
            self.internal_trace.record(
                self.current_av,
                crate::internal_trace::dynamic_write_event(
                    site,
                    scope,
                    None,
                    None,
                    key_hash,
                    previous,
                    value,
                    value,
                ),
            );
        }
    }

    /// Trace-only observation for entity dynamic writes that bypass
    /// `set_entity_dynamic_and_notify` (initialization, rename, special tasks).
    pub(crate) fn trace_direct_entity_dynamic_write(
        &self,
        site: &str,
        entity_id: &str,
        key_hash: i32,
        previous: Option<f64>,
        value: f64,
    ) {
        if self.internal_trace.is_enabled() {
            self.internal_trace.record(
                self.current_av,
                crate::internal_trace::dynamic_write_event(
                    site,
                    "entity_dynamic_direct",
                    Some(entity_id.to_string()),
                    None,
                    key_hash,
                    previous,
                    value,
                    value,
                ),
            );
        }
    }


    pub(in crate::vm) fn exec_arm_set_dynamic_value_by_add_value(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
        can_suspend: bool,
    ) -> RunResult {
        self.sync_views_fast();
        let kh = map
            .get("DynamicKey")
            .or_else(|| map.get("Key"))
            .and_then(parse_hash_from_value)
            .unwrap_or(0);
        let delta = self.eval_dynamic_value(
            map.get("AddValue").or_else(|| map.get("Value")),
            ctx,
            0.0,
        );
        let lo = map.get("Min").map(|v| self.eval_dynamic_value(Some(v), ctx, -1e18));
        let hi = map.get("Max").map(|v| self.eval_dynamic_value(Some(v), ctx, 1e18));
        let scope = map.get("ContextScope").and_then(Value::as_str).unwrap_or("");
        if scope == "ContextTaskTemplate"
            || (scope.is_empty()
                && ctx
                    .template_dynamics
                    .as_ref()
                    .is_some_and(|td| td.contains_key(&kh)))
        {
            let cur = self.resolve_hash_value(kh, ctx);
            let mut nxt = cur + delta;
            if let Some(min_v) = lo {
                nxt = nxt.max(min_v);
            }
            if let Some(max_v) = hi {
                nxt = nxt.min(max_v);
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
            if self.internal_trace.is_enabled() {
                self.internal_trace.record(
                    self.current_av,
                    crate::internal_trace::dynamic_write_event(
                        if used_template {
                            "world.exec_arm_set_dynamic_value_by_add_value.template_dynamic"
                        } else {
                            "world.exec_arm_set_dynamic_value_by_add_value.local"
                        },
                        scope,
                        None,
                        None,
                        kh,
                        previous,
                        nxt,
                        nxt,
                    ),
                );
            }
        } else {
            let targets = self.dyn_scope_entities(map, ctx);
            self.run_dynamic_targets(map, ctx, kh, DynamicWrite::Add { delta, lo, hi }, targets, can_suspend)?;
        }
        Ok(())
    }

    pub(crate) fn exec_arm_set_dynamic_value_by_count_of_base_type(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.sync_views_fast();
        let kh = map
            .get("DynamicKey")
            .or_else(|| map.get("Key"))
            .and_then(parse_hash_from_value)
            .unwrap_or(0);
        let default_spec = serde_json::json!({"Alias": "AllLightTeamIgnoreServant"});
        let tspec = map
            .get("TargetType")
            .or_else(|| map.get("ReadTargetType"))
            .unwrap_or(&default_spec);
        let targets = resolve_target_type(self, Some(tspec), ctx);
        let canon_path = |s: &str| -> String {
            match s.trim().to_ascii_lowercase().as_str() {
                "warrior" | "destruction" | "毁灭" => "destruction".to_string(),
                "rogue" | "hunt" | "巡猎" => "hunt".to_string(),
                "mage" | "erudition" | "智识" => "erudition".to_string(),
                "shaman" | "harmony" | "同谐" => "harmony".to_string(),
                "warlock" | "nihility" | "虚无" => "nihility".to_string(),
                "knight" | "preservation" | "存护" => "preservation".to_string(),
                "priest" | "abundance" | "丰饶" => "abundance".to_string(),
                "memory" | "remembrance" | "记忆" => "remembrance".to_string(),
                "elation" | "joy" | "欢愉" => "elation".to_string(),
                other => other.to_string(),
            }
        };
        let want: Vec<String> = map
            .get("BaseTypeList")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(canon_path)
                    .collect()
            })
            .unwrap_or_default();
        let cnt = targets
            .iter()
            .filter(|tid| {
                self.get_entity(tid).is_some_and(|e| {
                    let bt = canon_path(&e.avatar_base_type);
                    !bt.is_empty() && (want.is_empty() || want.contains(&bt))
                })
            })
            .count() as f64;
        self.write_dynamic_scoped(map, ctx, kh, cnt)?;
        Ok(())
    }

    pub(crate) fn exec_arm_set_dynamic_value_by_property(
        &mut self,
        t: &str,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.sync_views_fast();
        let kh = map
            .get("DynamicKey")
            .or_else(|| map.get("Key"))
            .and_then(parse_hash_from_value)
            .unwrap_or(0);
        let prop = if t == "RPG.GameCore.SetDynamicValueByHPRatio" {
            "HPRatio"
        } else {
            map.get("Property")
                .or_else(|| map.get("Value"))
                .and_then(Value::as_str)
                .unwrap_or("")
        };
        let is_snap_alias = map
            .get("ReadTargetType")
            .and_then(Value::as_object)
            .and_then(|o| o.get("Alias"))
            .and_then(Value::as_str)
            == Some("SnapshotPropertyEntity");
        let mut snap_val: Option<f64> = None;
        if is_snap_alias {
            if let Some(uid) = ctx.modifier_uid {
                if let Some(m) = self.modifier_engine.get_modifier(uid) {
                    let live_alive = self
                        .get_entity(&m.caster_id)
                        .map(|e| e.current_hp > 0.0)
                        .unwrap_or(false);
                    if !live_alive {
                        if let Some(snap) = &m.caster_snapshot {
                            snap_val = snap.read_property(prop);
                        }
                    }
                }
            }
        }
        let val = if let Some(sv) = snap_val {
            sv
        } else {
            let read_tid = if map.contains_key("ReadTargetType") {
                resolve_target_type(self, map.get("ReadTargetType"), ctx)
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| {
                        ctx.modifier_owner_id
                            .clone()
                            .unwrap_or_else(|| ctx.caster_id.clone())
                    })
            } else {
                ctx.modifier_owner_id
                    .clone()
                    .unwrap_or_else(|| ctx.caster_id.clone())
            };
            self.read_property_mut(&read_tid, prop)
        };
        self.write_dynamic_scoped(map, ctx, kh, val)?;
        Ok(())
    }

    pub(crate) fn exec_arm_set_dynamic_value_by_modifier_value(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.sync_views_fast();
        let kh = map
            .get("DynamicKey")
            .and_then(parse_hash_from_value)
            .unwrap_or(0);
        let mname = resolve_custom_str(map.get("ModifierName"), ctx);
        let vtype = map.get("ValueType").and_then(Value::as_str).unwrap_or("Layer");
        let has_read_target = map.contains_key("ReadTargetType");
        let read_spec = map.get("ReadTargetType").or_else(|| map.get("TargetType"));
        let read_tid = if let Some(spec) = read_spec {
            resolve_target_type(self, Some(spec), ctx)
                .into_iter()
                .next()
                .unwrap_or_else(|| {
                    ctx.modifier_owner_id
                        .clone()
                        .unwrap_or_else(|| ctx.caster_id.clone())
                })
        } else {
            ctx.modifier_owner_id
                .clone()
                .unwrap_or_else(|| ctx.caster_id.clone())
        };
        let ctx_mod_val = ctx.modifier_uid.and_then(|u| {
            let m = self.modifier_engine.get_modifier(u)?;
            if (mname.is_empty() || m.name == mname)
                && (!has_read_target || m.owner_id == read_tid)
            {
                Some(m.read_value(vtype))
            } else {
                None
            }
        });
        let val = ctx_mod_val
            .or_else(|| {
                // A halo sub-modifier often reads a stack counter from its
                // parent halo (which lives on the caster, not on this
                // sub-modifier's owner). Prefer an explicitly named/read
                // target, then the parent link recorded at attachment.
                if !has_read_target {
                    if let Some(parent_uid) = ctx
                        .modifier_uid
                        .and_then(|u| self.modifier_engine.get_modifier(u))
                        .and_then(|m| m.halo_parent_uid)
                    {
                        if let Some(parent) = self.modifier_engine.get_modifier(parent_uid) {
                            if !parent.destroyed
                                && (mname.is_empty() || parent.name == mname)
                            {
                                return Some(parent.read_value(vtype));
                            }
                        }
                    }
                }
                None
            })
            .or_else(|| self.read_modifier_value(&read_tid, &mname, vtype, ctx.modifier_uid))
            .unwrap_or(0.0);
        self.write_dynamic_scoped(map, ctx, kh, val)?;
        Ok(())
    }

    pub(crate) fn exec_arm_set_dynamic_value_by_skill_property(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        // 对齐 `dynamic_ops.py::_op_set_dynamic_value_by_skill_property`：
        // 从读目标单位指定 SkillTriggerKey 的技能行读取属性（常见为 BPNeed/SPNeed），
        // 再叠加 `skill_property_overrides` 的 Set/Mul/Add。
        self.sync_views_fast();
        let read_tid = if map.contains_key("ReadTargetType") {
            resolve_target_type(self, map.get("ReadTargetType"), ctx)
                .into_iter()
                .next()
                .unwrap_or_else(|| ctx.caster_id.clone())
        } else {
            ctx.caster_id.clone()
        };
        let get_current = map
            .get("GetCurrentSkill")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let sk_key = if get_current {
            self.current_skill_name.clone()
        } else {
            str_val(
                map.get("SkillTriggerKey")
                    .or_else(|| map.get("SkillName")),
            )
        };
        let prop_type = str_val(map.get("PropertyType"));
        let mut val = 0.0f64;
        if prop_type == "SkillIndex" {
            let mut found = false;
            if let Some(sk_list) = self.entity_elation_skills.get(&read_tid) {
                if let Some(pos) = sk_list.iter().position(|s| s.sk_name == sk_key) {
                    val = pos as f64;
                    found = true;
                }
            }
            if !found {
                if let Some(slist) = self.entity_skill_lists.get(&read_tid) {
                    if let Some(pos) = slist.iter().position(|(ab, _)| ab == &sk_key) {
                        val = pos as f64;
                    }
                }
            }
        } else if let Some(row) = self
            .entity_skill_props
            .get(&(read_tid.clone(), sk_key.clone()))
        {
            if let Some(v) = row.get(&prop_type) {
                val = *v;
            }
        }
        if matches!(prop_type.as_str(), "BPNeed" | "BPAdd" | "SPBase") && val < 0.0 {
            val = 0.0;
        }
        if prop_type == "SPNeed" {
            if let Some(&ov_sp) = self
                .skill_row_sp_need_overrides
                .get(&(read_tid.clone(), sk_key.clone()))
            {
                val = ov_sp;
            } else if sk_key == "Skill03" {
                if let Some(&ov_sp) = self.character_row_sp_need_overrides.get(&read_tid) {
                    val = ov_sp;
                }
            }
        }
        if let Some(ovs) = self.skill_property_overrides.get(&read_tid) {
            for ov in ovs {
                if ov.property_type == prop_type
                    && (ov.skill_name.is_empty() || ov.skill_name == sk_key)
                {
                    val = match ov.operator_type.as_str() {
                        "Mul" => val * ov.value,
                        "Add" => val + ov.value,
                        _ => ov.value,
                    };
                }
            }
        }
        let kh = map
            .get("DynamicKey")
            .or_else(|| map.get("Key"))
            .and_then(parse_hash_from_value)
            .unwrap_or(0);
        self.write_dynamic_scoped(map, ctx, kh, val)?;
        Ok(())
    }

    pub(crate) fn exec_arm_set_dynamic_value_by_variate_type(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.sync_views_fast();
        let kh = map
            .get("DynamicKey")
            .or_else(|| map.get("Key"))
            .and_then(parse_hash_from_value)
            .unwrap_or(0);
        let vtype = map.get("VariateType").and_then(Value::as_str).unwrap_or("");
        let owner_or_caster = || {
            ctx.modifier_owner_id
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(&ctx.caster_id)
                .to_string()
        };
        let read_tid = if map.contains_key("ReadTargetType") {
            resolve_target_type(self, map.get("ReadTargetType"), ctx)
                .into_iter()
                .next()
                .unwrap_or_else(owner_or_caster)
        } else if vtype == "TargetCharacterID" && map.contains_key("TargetType") {
            resolve_target_type(self, map.get("TargetType"), ctx)
                .into_iter()
                .next()
                .unwrap_or_else(owner_or_caster)
        } else {
            owner_or_caster()
        };
        let val = match vtype {
            "ParamValue" => ctx.change_value,
            "ParamValue2" => ctx.change_value2,
            "MaxMonsterPhase" => self
                .get_entity(&read_tid)
                .map(|e| e.max_phase.max(1) as f64)
                .unwrap_or(1.0),
            "TargetCharacterID" => self
                .get_entity(&read_tid)
                .map(|e| {
                    if e.is_enemy && e.monster_id > 0 {
                        e.monster_id as f64
                    } else {
                        e.avatar_id as f64
                    }
                })
                .unwrap_or(0.0),
            "CurrentActionSkillIndex" => {
                let cur_ab = if !self.current_skill_name.is_empty() {
                    self.current_skill_name.as_str()
                } else {
                    ctx.ability_name.as_str()
                };
                let mut idx_found: i32 = -1;
                if let Some(slist) = self.entity_skill_lists.get(&read_tid) {
                    if let Some(pos) = slist.iter().position(|(ab, _)| ab == cur_ab) {
                        idx_found = pos as i32;
                    } else if let Some(by_key) = self.entity_skills_by_key.get(&read_tid) {
                        if let Some((entry_ab, _)) = by_key.get(cur_ab) {
                            if let Some(pos) = slist.iter().position(|(ab, _)| ab == entry_ab) {
                                idx_found = pos as i32;
                            }
                        }
                    }
                }
                if idx_found >= 0 {
                    idx_found as f64
                } else {
                    0.0
                }
            }
            _ => 0.0,
        };
        self.write_dynamic_scoped(map, ctx, kh, val)?;
        Ok(())
    }

    pub(crate) fn exec_arm_set_dynamic_value_by_character_count(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.sync_views_fast();
        let kh = map
            .get("DynamicKey")
            .or_else(|| map.get("Key"))
            .and_then(parse_hash_from_value)
            .unwrap_or(0);
        let mut targets = resolve_target_type(
            self,
            map.get("ReadTargetType").or_else(|| map.get("TargetType")),
            ctx,
        );
        if map.get("AliveOnly").and_then(Value::as_bool).unwrap_or(false) {
            targets.retain(|tid| {
                self.get_entity(tid).is_some_and(|e| {
                    !e.in_deathrattle_limbo
                        && !(e.vm_limbo_pending
                            && self
                                .modifier_engine
                                .has_behavior_flag(tid, "Deathrattle", None))
                        && (e.current_hp > 0.0 || e.is_infinite_hp)
                })
            });
        }
        if let Some(pred) = map.get("Predicate") {
            let mut kept = Vec::new();
            for tid in targets {
                let prev_p1 = std::mem::replace(&mut ctx.param_entity_id, Some(tid.clone()));
                ctx.param_entity_stack.push(prev_p1.clone());
                let r = eval_predicate(self, Some(pred), ctx);
                ctx.param_entity_stack.pop();
                ctx.param_entity_id = prev_p1;
                if r? {
                    kept.push(tid);
                }
            }
            targets = kept;
        }
        self.write_dynamic_scoped(map, ctx, kh, targets.len() as f64)?;
        Ok(())
    }

    /// Resolve a DynamicKey JSON field (`{"Value": "..."}`, `{"Hash": i32}`,
    /// `{"RawString": "..."}`, `{"Custom": true, "Key": "..."}`, string, or number)
    /// into its .NET key hash.
    pub(crate) fn resolve_dynamic_key_hash(
        val: Option<&Value>,
        ctx: &ExecutionContext,
    ) -> Option<i32> {
        let v = val?;
        if let Value::Object(obj) = v {
            if obj.get("Custom").and_then(Value::as_bool).unwrap_or(false) {
                let resolved = resolve_custom_str(Some(v), ctx);
                return (!resolved.is_empty()).then(|| dotnet_hash(&resolved));
            }
        }
        parse_hash_from_value(v)
    }

    /// Return the destination dynamic key hash written by a dynamic-value task
    /// (`ToDynamicKey` for `SetDynamicValueByCopying`; `DynamicKey`/`Key` otherwise).
    pub(crate) fn dynamic_task_write_key_hash(
        map: &serde_json::Map<String, Value>,
        ctx: &ExecutionContext,
    ) -> Option<i32> {
        let is_copy = map.get("$type").and_then(Value::as_str).is_some_and(|t| {
            t == "SetDynamicValueByCopying" || t.ends_with(".SetDynamicValueByCopying")
        });
        let field = if is_copy {
            map.get("ToDynamicKey")
        } else {
            map.get("DynamicKey").or_else(|| map.get("Key"))
        };
        Self::resolve_dynamic_key_hash(field, ctx)
    }

    /// Execute a dynamic-value VM task (`DefineDynamicValue`, `SetDynamicValue`,
    /// `SetDynamicValueByAddValue`, `SetDynamicValueByCopying`, etc.) and return
    /// the destination key hash it targets (if any). Reusable by non-VM callers
    /// such as `stage/enemy_ai` without duplicating VM logic.
    pub(crate) fn execute_dynamic_value_task(
        &mut self,
        task: &Value,
        ctx: &mut ExecutionContext,
    ) -> Result<Option<i32>, String> {
        self.execute_task(task, ctx)?;
        Ok(task
            .as_object()
            .and_then(|map| Self::dynamic_task_write_key_hash(map, ctx)))
    }

    fn read_modifier_dynamic_opt(&self, uid: u64, key_hash: i32) -> Option<f64> {
        if let Some(m) = self.modifier_engine.get_modifier(uid) {
            m.resolve_bound_value(key_hash)
                .or_else(|| m.dynamic_values.get(&key_hash).copied())
        } else if let Some((_, _, dmap)) = self.modifier_engine.destroyed_dyn_cache.get(&uid) {
            dmap.get(&key_hash).copied()
        } else {
            None
        }
    }

    fn effective_ability_name<'a>(&'a self, ctx: &'a ExecutionContext) -> &'a str {
        if !ctx.ability_name.is_empty() {
            ctx.ability_name.as_str()
        } else if let Some(uid) = ctx.modifier_uid {
            self.modifier_engine
                .get_modifier(uid)
                .map(|m| m.ability_name.as_str())
                .unwrap_or_default()
        } else {
            ""
        }
    }

    pub(in crate::vm) fn exec_arm_set_dynamic_value_by_copying(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
        can_suspend: bool,
    ) -> RunResult {
        self.sync_views_fast();
        let Some(to_kh) = Self::resolve_dynamic_key_hash(map.get("ToDynamicKey"), ctx) else {
            return Ok(());
        };
        let from_kh = Self::resolve_dynamic_key_hash(map.get("FromDynamicKey"), ctx);
        let from_mod = resolve_custom_str(map.get("FromModifierName"), ctx);
        let from_tid: Option<String> = if map.contains_key("FromTargetType") {
            resolve_target_type(self, map.get("FromTargetType"), ctx)
                .into_iter()
                .next()
        } else {
            let fallback = ctx
                .modifier_owner_id
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(&ctx.caster_id);
            (!fallback.is_empty()).then(|| fallback.to_string())
        };
        // Read strictly from the requested source (ParamModifier -> callback modifier
        // including destroyed cache, named modifier on from_tid, or entity/equip dynamic
        // on from_tid). Missing source target, modifier, or key defaults to 0.0 and
        // never leaks caller local/template/modifier/caster values.
        let val = match from_kh {
            Some(kh) if from_mod == "ParamModifier" => ctx
                .callback_modifier_uid
                .and_then(|cb_uid| self.read_modifier_dynamic_opt(cb_uid, kh))
                .unwrap_or(0.0),
            Some(kh) if !from_mod.is_empty() => from_tid
                .as_deref()
                .and_then(|tid| {
                    self.modifier_engine
                        .owner_modifier_uids_slice(tid, Some(&from_mod))
                        .iter()
                        .find_map(|&u| {
                            let m = self.modifier_engine.get_modifier(u)?;
                            if m.destroyed {
                                return None;
                            }
                            m.resolve_bound_value(kh)
                                .or_else(|| m.dynamic_values.get(&kh).copied())
                        })
                })
                .unwrap_or(0.0),
            Some(kh) => from_tid
                .as_deref()
                .and_then(|tid| {
                    self.entity_dynamics.get_str(tid, kh).or_else(|| {
                        let eff_ab = self.effective_ability_name(ctx);
                        if eff_ab.is_empty() {
                            None
                        } else {
                            self.get_equip_dynamic(tid, eff_ab, kh)
                        }
                    })
                })
                .unwrap_or(0.0),
            None => 0.0,
        };

        let scope = map
            .get("TargetContextScope")
            .or_else(|| map.get("ContextScope"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let has_to_target = map.contains_key("ToTargetType");

        if scope == "ContextTaskTemplate"
            || (scope.is_empty()
                && !has_to_target
                && ctx
                    .template_dynamics
                    .as_ref()
                    .is_some_and(|td| td.contains_key(&to_kh)))
        {
            let (previous, used_template) =
                if let Some(td) = ctx.template_dynamics.as_mut().map(std::sync::Arc::make_mut) {
                    let previous = td.get(&to_kh).copied();
                    td.insert(to_kh, val);
                    (previous, true)
                } else {
                    let previous = ctx.local_dynamics.get(&to_kh).copied();
                    ctx.local_dynamics.insert(to_kh, val);
                    (previous, false)
                };
            self.trace_context_dynamic_write(
                if used_template {
                    "world.exec_arm_set_dynamic_value_by_copying.template_dynamic"
                } else {
                    "world.exec_arm_set_dynamic_value_by_copying.local"
                },
                scope,
                to_kh,
                previous,
                val,
            );
            return Ok(());
        }

        if scope == "ContextAbility" {
            let previous = ctx.local_dynamics.get(&to_kh).copied();
            ctx.local_dynamics.insert(to_kh, val);
            self.trace_context_dynamic_write(
                "world.exec_arm_set_dynamic_value_by_copying.local",
                scope,
                to_kh,
                previous,
                val,
            );
            let eff_ab = self.effective_ability_name(ctx).to_owned();
            if !eff_ab.is_empty() && !ctx.caster_id.is_empty() {
                let target_id = ctx.caster_id.clone();
                let old_val = self
                    .get_equip_dynamic(&target_id, &eff_ab, to_kh)
                    .or(previous)
                    .unwrap_or(0.0);
                self.set_equip_dynamic(target_id.clone(), eff_ab, to_kh, val);
                let mut result = self.run_dynamic_changes(
                    Some(&target_id),
                    None,
                    to_kh,
                    old_val,
                    val,
                    can_suspend,
                );
                if let Err(Stop::Paused(p)) = &mut result {
                    p.push_parent(ctx);
                }
                return result;
            }
            return Ok(());
        }

        if matches!(scope, "ContextModifier" | "Modifier") {
            let Some(uid) = ctx.modifier_uid else {
                return Ok(());
            };
            let previous = self
                .modifier_engine
                .get_modifier(uid)
                .and_then(|m| m.dynamic_values.get(&to_kh).copied());
            let (old_val, _) = self
                .modifier_engine
                .update_dynamic_value(uid, to_kh, |_| val);
            if self.internal_trace.is_enabled() {
                let owner = self
                    .modifier_engine
                    .get_modifier(uid)
                    .map(|m| m.owner_id.clone());
                self.internal_trace.record(
                    self.current_av,
                    crate::internal_trace::dynamic_write_event(
                        "world.exec_arm_set_dynamic_value_by_copying.modifier",
                        scope,
                        owner,
                        Some(uid),
                        to_kh,
                        previous,
                        val,
                        val,
                    ),
                );
            }
            let mut result =
                self.run_dynamic_changes(None, Some(uid), to_kh, old_val, val, can_suspend);
            if let Err(Stop::Paused(p)) = &mut result {
                p.push_parent(ctx);
            }
            return result;
        }

        let owner_or_caster = || {
            let tid = ctx
                .modifier_owner_id
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(&ctx.caster_id);
            if tid.is_empty() {
                Vec::new()
            } else {
                vec![tid.to_string()]
            }
        };
        let to_targets = match scope {
            "ContextCaster" => {
                if ctx.caster_id.is_empty() {
                    Vec::new()
                } else {
                    vec![ctx.caster_id.clone()]
                }
            }
            "ContextOwner" => owner_or_caster(),
            "SummonerEntity" => {
                let spec = map.get("ToTargetType").or_else(|| map.get("TargetType"));
                let default_spec = serde_json::json!({"Alias": "CasterSummoner"});
                let t = resolve_target_type(self, spec.or(Some(&default_spec)), ctx);
                if let Some(first) = t.into_iter().next() {
                    vec![first]
                } else if !ctx.caster_id.is_empty() {
                    vec![ctx.caster_id.clone()]
                } else {
                    Vec::new()
                }
            }
            _ if has_to_target => resolve_target_type(self, map.get("ToTargetType"), ctx),
            _ => owner_or_caster(),
        };
        self.run_dynamic_targets(
            map,
            ctx,
            to_kh,
            DynamicWrite::Set(val),
            to_targets,
            can_suspend,
        )
    }

    pub(crate) fn exec_arm_set_dynamic_value_by_weakness_count(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.sync_views_fast();
        let kh = map
            .get("DynamicKey")
            .and_then(parse_hash_from_value)
            .unwrap_or(0);
        let wf = map
            .get("WeaknessFilter")
            .and_then(Value::as_str)
            .unwrap_or("All");
        let src_targets = resolve_target_type(self, map.get("TargetType"), ctx);
        let count: usize = src_targets
            .first()
            .and_then(|tid| self.get_entity(tid))
            .map(|e| match wf {
                "Original" => e.base_weaknesses.as_ref().map_or(e.weaknesses.len(), Vec::len),
                "Added" => {
                    let Some(bw) = e.base_weaknesses.as_ref() else {
                        return 0;
                    };
                    e.weaknesses.iter().filter(|w| !bw.contains(w)).count()
                }
                _ => e.weaknesses.len(),
            })
            .unwrap_or(0);
        if map.contains_key("WriteTargetType") {
            let scope = map.get("ContextScope").and_then(Value::as_str).unwrap_or("");
            if scope == "ContextTaskTemplate" || scope == "ContextAbility" {
                self.write_dynamic_scoped(map, ctx, kh, count as f64)?;
            } else {
                let wtargets = resolve_target_type(self, map.get("WriteTargetType"), ctx);
                for wt in wtargets {
                    self.write_dynamic_to_target(map, ctx, Some(&wt), kh, count as f64)?;
                }
            }
        } else {
            self.write_dynamic_scoped(map, ctx, kh, count as f64)?;
        }
        Ok(())
    }

    pub(crate) fn exec_arm_set_dynamic_value_by_battle_target_id(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        let kh = map
            .get("BattleTargetIDKey")
            .or_else(|| map.get("DynamicKey"))
            .and_then(parse_hash_from_value)
            .unwrap_or(0);
        if kh != 0 {
            self.write_dynamic_scoped(map, ctx, kh, 0.0)?;
        }
        Ok(())
    }

    pub(crate) fn exec_arm_set_dynamic_value_by_battle_target_param(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        let kh = map
            .get("DynamicKey")
            .or_else(|| map.get("TargetParamKey"))
            .and_then(parse_hash_from_value)
            .unwrap_or(0);
        if kh != 0 {
            self.write_dynamic_scoped(map, ctx, kh, 0.0)?;
        }
        Ok(())
    }

    pub(crate) fn exec_arm_set_dynamic_value_by_versus_bar(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        let kh = map
            .get("DynamicKey")
            .and_then(parse_hash_from_value)
            .unwrap_or(0);
        if kh == 0 {
            return Ok(());
        }
        let team = map
            .get("Team")
            .and_then(Value::as_str)
            .unwrap_or("TeamLight");
        let vtype = map
            .get("ValueType")
            .and_then(Value::as_str)
            .unwrap_or("Progress");
        let raw = if team == "TeamDark" {
            self.versus_bar.dark_progress
        } else {
            self.versus_bar.light_progress
        };
        let val = if matches!(vtype, "ExRatio" | "Ratio") {
            raw / self.versus_bar.max_value.max(1.0)
        } else {
            raw
        };
        self.write_dynamic_scoped(map, ctx, kh, val)
    }

    pub(crate) fn exec_arm_set_dynamic_value_by_total_hp_from_monster_id(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        let kh = map
            .get("DynamicKey")
            .and_then(parse_hash_from_value)
            .unwrap_or(0);
        if kh == 0 {
            return Ok(());
        }
        let mid = self.eval_dynamic_value(map.get("MonsterID"), ctx, 0.0).round() as i32;
        let matching_names: Vec<String> = self
            .entities
            .iter()
            .filter(|e| {
                (e.current_hp > 0.0 || e.is_infinite_hp)
                    && (e.monster_id == mid || e.monster_template_id == mid)
            })
            .map(|e| e.name.clone())
            .collect();
        let mut total = 0.0;
        for name in matching_names {
            total += self.calculate_entity_stat_ref(&name, StatType::MaxHpPercent, false, None);
        }
        self.write_dynamic_scoped(map, ctx, kh, total)
    }

    /// Obfuscated `SetDynamicValueByModifierValue` used by `AddElationEchoPoint`.
    pub(crate) fn exec_arm_idneffcgffl(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        let kh = map
            .get("FHLJGDGMMHK")
            .and_then(parse_hash_from_value)
            .unwrap_or(0);
        if kh == 0 {
            return Ok(());
        }
        let mod_name = match map.get("IFNAGLOMHBK") {
            Some(Value::String(s)) => s.as_str(),
            Some(Value::Object(o)) => o.get("Value").and_then(Value::as_str).unwrap_or(""),
            _ => "",
        };
        let value_type = map
            .get("ACBKMOPHPLE")
            .and_then(Value::as_str)
            .unwrap_or("Layer");
        let scope = map.get("AMEKHLANFKP").and_then(Value::as_str).unwrap_or("");
        let targets = resolve_target_type(self, map.get("HILNFHCPEAD"), ctx);
        let val = targets
            .first()
            .map(|tid| self.modifier_value_for_entity(tid, mod_name, value_type))
            .unwrap_or(0.0);
        if scope == "ContextTaskTemplate" {
            let (previous, used_template) =
                if let Some(td) = ctx.template_dynamics.as_mut().map(std::sync::Arc::make_mut) {
                    let previous = td.get(&kh).copied();
                    td.insert(kh, val);
                    (previous, true)
                } else {
                    let previous = ctx.local_dynamics.get(&kh).copied();
                    ctx.local_dynamics.insert(kh, val);
                    (previous, false)
                };
            if self.internal_trace.is_enabled() {
                self.internal_trace.record(
                    self.current_av,
                    crate::internal_trace::dynamic_write_event(
                        if used_template {
                            "world.exec_arm_idneffcgffl.template_dynamic"
                        } else {
                            "world.exec_arm_idneffcgffl.local"
                        },
                        scope,
                        None,
                        None,
                        kh,
                        previous,
                        val,
                        val,
                    ),
                );
            }
            return Ok(());
        }
        self.write_dynamic_scoped(map, ctx, kh, val)
    }

    /// Obfuscated `ModifyElationEchoPoint` used by `AddElationEchoPoint`.
    pub(crate) fn exec_arm_bddpliaeain(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        let kh = map
            .get("FHLJGDGMMHK")
            .and_then(parse_hash_from_value)
            .unwrap_or_else(|| dotnet_hash("ElationEchoPoint"));
        let op = map
            .get("FKCKKFALPBK")
            .and_then(Value::as_str)
            .unwrap_or("Add");
        let delta = self.eval_dynamic_value(map.get("KHBBNDBJAFK"), ctx, 0.0);
        let cur = self
            .entity_dynamics
            .get_str("__LEVEL__", kh)
            .unwrap_or(0.0);
        let new_val = match op {
            "Set" => delta,
            "Sub" => cur - delta,
            _ => cur + delta,
        };
        self.set_entity_dynamic_and_notify("__LEVEL__", kh, new_val)
    }

    pub(crate) fn exec_arm_set_dynamic_value_by_skill_stance_value(
        &mut self,
        map: &serde_json::Map<String, Value>,
        ctx: &mut ExecutionContext,
    ) -> Result<(), String> {
        self.sync_views_fast();
        let skill_tid = if map.contains_key("SkillTarget") || map.contains_key("ReadTargetType") {
            resolve_target_type(
                self,
                map.get("SkillTarget").or_else(|| map.get("ReadTargetType")),
                ctx,
            )
            .into_iter()
            .next()
            .unwrap_or_else(|| ctx.caster_id.clone())
        } else {
            ctx.caster_id.clone()
        };
        let sk_key = {
            let s = str_val(
                map.get("SkillName")
                    .or_else(|| map.get("SkillTriggerKey")),
            );
            if s.is_empty() {
                self.current_skill_name.clone()
            } else {
                s
            }
        };
        let (s_one, s_all, s_spread) = self
            .entity_skill_props
            .get(&(skill_tid, sk_key))
            .map(|row| {
                (
                    row.get("Stance_One").copied().unwrap_or(0.0),
                    row.get("Stance_All").copied().unwrap_or(0.0),
                    row.get("Stance_Spread").copied().unwrap_or(0.0),
                )
            })
            .unwrap_or((0.0, 0.0, 0.0));
        let write_targets = if map.contains_key("TargetType") || map.contains_key("ReadTargetType")
        {
            let ts = resolve_target_type(
                self,
                map.get("TargetType").or_else(|| map.get("ReadTargetType")),
                ctx,
            );
            if ts.is_empty() {
                vec![ctx.caster_id.clone()]
            } else {
                ts
            }
        } else {
            vec![ctx.caster_id.clone()]
        };
        for (field, val) in [
            ("KeyOfStanceOne", s_one),
            ("KeyOfStanceAll", s_all),
            ("KeyOfStanceSpread", s_spread),
        ] {
            let k = str_val(map.get(field));
            if k.is_empty() {
                continue;
            }
            let kh = dotnet_hash(&k);
            let previous = ctx.local_dynamics.get(&kh).copied();
            ctx.local_dynamics.insert(kh, val);
            if self.internal_trace.is_enabled() {
                self.internal_trace.record(
                    self.current_av,
                    crate::internal_trace::dynamic_write_event(
                        "world.exec_arm_set_dynamic_value_by_skill_stance_value.local",
                        "local_dynamic",
                        None,
                        None,
                        kh,
                        previous,
                        val,
                        val,
                    ),
                );
            }
            for tid in &write_targets {
                if !tid.is_empty() {
                    self.set_entity_dynamic_and_notify(tid, kh, val)?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod copy_tests {
    use super::*;
    use crate::vm::ir::{ValueBindSpec, ValueBindType};
    use serde_json::json;

    fn make_world() -> BattleWorld {
        let mut world = BattleWorld::new();
        world.add_entity(Entity::new(EntityId(1), "Hero", 100.0, 1000.0, false));
        world.add_entity(Entity::new(EntityId(2), "Boss", 100.0, 5000.0, true));
        world.add_entity(Entity::new(EntityId(3), "Summon", 100.0, 2000.0, true));
        world
    }

    #[test]
    fn copy_cross_entity_and_direction() {
        let mut world = make_world();
        let h_src = dotnet_hash("SrcKey");
        let h_dst = dotnet_hash("DstKey");
        world.entity_dynamics.insert_str("Boss", h_src, 42.5);
        world.entity_dynamics.insert_str("Summon", h_dst, 9.0);

        let task = json!({
            "$type": "RPG.GameCore.SetDynamicValueByCopying",
            "FromTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity" },
            "FromDynamicKey": { "Value": "SrcKey" },
            "ToTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
            "ToDynamicKey": { "Value": "DstKey" }
        });
        let mut ctx = ExecutionContext::new("Summon", "TestAb");
        ctx.param_entity_id = Some("Boss".into());

        world.execute_task(&task, &mut ctx).unwrap();

        assert_eq!(world.entity_dynamics.get_str("Summon", h_dst), Some(42.5));
        assert_eq!(world.entity_dynamics.get_str("Boss", h_src), Some(42.5));
        assert_eq!(world.entity_dynamics.get_str("Boss", h_dst), None);
    }

    #[test]
    fn copy_same_key_across_entities_does_not_leak_caller_or_locals() {
        let mut world = make_world();
        if let Some(boss) = world.get_entity_mut("Boss") {
            boss.monster_id = 401401302;
        }
        world.bundle_mut().global_target_aliases.insert(
            "Boss_Self_Alias".into(),
            json!({
                "$type": "RPG.GameCore.TargetSequence",
                "Sequence": [
                    { "$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam" },
                    {
                        "$type": "RPG.GameCore.TargetFilter",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByCompareMonsterID",
                            "TargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity" },
                            "TargetMonsterID": { "IsDynamic": false, "FixedValue": { "Value": 401401302 } }
                        }
                    }
                ]
            }),
        );
        let h_flag = dotnet_hash("AIFlag");
        world.entity_dynamics.insert_str("Boss", h_flag, 3.0);
        world.entity_dynamics.insert_str("Summon", h_flag, 1.0);

        let task = json!({
            "$type": "RPG.GameCore.SetDynamicValueByCopying",
            "FromTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Boss_Self_Alias" },
            "FromDynamicKey": { "Value": "AIFlag" },
            "ToDynamicKey": { "Value": "AIFlag" }
        });
        let mut ctx = ExecutionContext::new("Summon", "");
        ctx.modifier_owner_id = Some("Summon".into());
        ctx.local_dynamics.insert(h_flag, 99.0);
        // When template_dynamics does NOT hold h_flag, source read still ignores local_dynamics.
        let mut td_other = FxHashMap::default();
        td_other.insert(dotnet_hash("OtherKey"), 77.0);
        ctx.template_dynamics = Some(std::sync::Arc::new(td_other));

        world.execute_task(&task, &mut ctx).unwrap();
        assert_eq!(world.entity_dynamics.get_str("Summon", h_flag), Some(3.0));
        assert_eq!(ctx.local_dynamics.get(&h_flag), Some(&3.0));

        // When source entity lacks the key, copying MUST write 0.0 and NEVER leak caller's own value or locals.
        let mut world_missing = make_world();
        if let Some(boss) = world_missing.get_entity_mut("Boss") {
            boss.monster_id = 401401302;
        }
        world_missing.bundle_mut().global_target_aliases.insert(
            "Boss_Self_Alias".into(),
            world.bundle.global_target_aliases["Boss_Self_Alias"].clone(),
        );
        world_missing
            .entity_dynamics
            .insert_str("Summon", h_flag, 2.0);
        let mut ctx2 = ExecutionContext::new("Summon", "");
        ctx2.modifier_owner_id = Some("Summon".into());
        ctx2.local_dynamics.insert(h_flag, 7.0);
        world_missing.execute_task(&task, &mut ctx2).unwrap();
        assert_eq!(
            world_missing.entity_dynamics.get_str("Summon", h_flag),
            Some(0.0)
        );
        assert_eq!(ctx2.local_dynamics.get(&h_flag), Some(&0.0));
    }

    #[test]
    fn copy_empty_from_target_writes_zero_without_falling_back_to_caster() {
        let mut world = make_world();
        let h_src = dotnet_hash("CurAmazingCount");
        let h_dst = dotnet_hash("MDF_Count");
        world.entity_dynamics.insert_str("Hero", h_src, 55.0);
        world.entity_dynamics.insert_str("Hero", h_dst, 12.0);

        let task = json!({
            "$type": "RPG.GameCore.SetDynamicValueByCopying",
            "FromTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "CasterServant" },
            "FromDynamicKey": { "Value": "CurAmazingCount" },
            "ToDynamicKey": { "Value": "MDF_Count" }
        });
        let mut ctx = ExecutionContext::new("Hero", "TestAb");
        world.execute_task(&task, &mut ctx).unwrap();

        assert_eq!(world.entity_dynamics.get_str("Hero", h_dst), Some(0.0));
    }

    #[test]
    fn copy_from_modifier_name_bound_value_and_missing_defaults_to_zero() {
        let mut world = make_world();
        let h_val = dotnet_hash("MDF_Val");
        let h_layer = dotnet_hash("_Layer");
        let h_missing = dotnet_hash("MDF_Missing");

        world
            .bundle_mut()
            .load_global_modifier_value("M_Src", &json!({ "Stacking": "Multiple" }));
        world.bundle_mut().load_global_modifier_value(
            "M_Dst",
            &json!({
                "DynamicValues": {
                    "Floats": {
                        h_val.to_string(): { "ReadInfo": { "Type": "None", "Index": 0 } },
                        h_layer.to_string(): { "ReadInfo": { "Type": "None", "Index": 0 } },
                        h_missing.to_string(): { "ReadInfo": { "Type": "None", "Index": 0 } }
                    }
                }
            }),
        );
        let src_uid = world
            .grant_modifier_simple("Boss", "Boss", "M_Src")
            .unwrap()
            .unwrap();
        let dst_uid = world
            .grant_modifier_simple("Boss", "Boss", "M_Dst")
            .unwrap()
            .unwrap();
        if let Some(m) = world.modifier_engine.get_modifier_mut(src_uid) {
            m.dynamic_values.insert(h_val, 17.5);
            m.layer = 4;
            m.value_binds.push(ValueBindSpec {
                hash: h_layer,
                bind_type: ValueBindType::Layer,
            });
        }
        if let Some(m) = world.modifier_engine.get_modifier_mut(dst_uid) {
            m.dynamic_values.insert(h_val, 50.0);
        }
        world.entity_dynamics.insert_str("Boss", h_val, 999.0);
        world.entity_dynamics.insert_str("Boss", h_missing, 77.0);

        let mut ctx = ExecutionContext::new("Boss", "");
        ctx.modifier_owner_id = Some("Boss".into());
        ctx.modifier_uid = Some(dst_uid);

        // Subcase A: reads strictly from M_Src (17.5), not entity (999.0) or M_Dst (50.0).
        let copy_val = json!({
            "$type": "RPG.GameCore.SetDynamicValueByCopying",
            "FromTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity" },
            "FromDynamicKey": { "Value": "MDF_Val" },
            "FromModifierName": { "Value": "M_Src" },
            "ToTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity" },
            "ToDynamicKey": { "Value": "MDF_Val" }
        });
        world.execute_task(&copy_val, &mut ctx).unwrap();
        assert_eq!(
            world
                .modifier_engine
                .get_modifier(dst_uid)
                .unwrap()
                .dynamic_values
                .get(&h_val),
            Some(&17.5)
        );

        // Subcase B: reads bound Layer value from M_Src.
        let copy_bound = json!({
            "$type": "RPG.GameCore.SetDynamicValueByCopying",
            "FromTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity" },
            "FromDynamicKey": { "Value": "_Layer" },
            "FromModifierName": { "Value": "M_Src" },
            "ToDynamicKey": { "Value": "_Layer" }
        });
        world.execute_task(&copy_bound, &mut ctx).unwrap();
        assert_eq!(
            world
                .modifier_engine
                .get_modifier(dst_uid)
                .unwrap()
                .dynamic_values
                .get(&h_layer),
            Some(&4.0)
        );

        // Subcase C: missing FromModifierName writes 0.0 instead of leaking entity/M_Dst value.
        let copy_absent_mod = json!({
            "$type": "RPG.GameCore.SetDynamicValueByCopying",
            "FromTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity" },
            "FromDynamicKey": { "Value": "MDF_Val" },
            "FromModifierName": { "Value": "M_DoesNotExist" },
            "ToTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity" },
            "ToDynamicKey": { "Value": "MDF_Val" }
        });
        world.execute_task(&copy_absent_mod, &mut ctx).unwrap();
        assert_eq!(
            world
                .modifier_engine
                .get_modifier(dst_uid)
                .unwrap()
                .dynamic_values
                .get(&h_val),
            Some(&0.0)
        );

        // Subcase D: modifier present but missing key writes 0.0 instead of leaking entity dynamic.
        let copy_missing_key = json!({
            "$type": "RPG.GameCore.SetDynamicValueByCopying",
            "FromTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity" },
            "FromDynamicKey": { "Value": "MDF_Missing" },
            "FromModifierName": { "Value": "M_Src" },
            "ToDynamicKey": { "Value": "MDF_Missing" }
        });
        world.execute_task(&copy_missing_key, &mut ctx).unwrap();
        assert_eq!(
            world
                .modifier_engine
                .get_modifier(dst_uid)
                .unwrap()
                .dynamic_values
                .get(&h_missing),
            Some(&0.0)
        );
    }

    #[test]
    fn copy_from_param_modifier_reads_live_and_destroyed_cache() {
        let mut world = make_world();
        let h_rally = dotnet_hash("MDF_RallyHP");
        world
            .bundle_mut()
            .load_global_modifier_value("M_Rally", &json!({}));
        world
            .bundle_mut()
            .load_global_modifier_value("M_Listener", &json!({}));
        let cb_uid = world
            .grant_modifier_simple("Boss", "Boss", "M_Rally")
            .unwrap()
            .unwrap();
        let dst_uid = world
            .grant_modifier_simple("Boss", "Boss", "M_Listener")
            .unwrap()
            .unwrap();
        if let Some(m) = world.modifier_engine.get_modifier_mut(cb_uid) {
            m.dynamic_values.insert(h_rally, 0.35);
        }

        let task = json!({
            "$type": "RPG.GameCore.SetDynamicValueByCopying",
            "FromTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity" },
            "FromDynamicKey": { "Value": "MDF_RallyHP" },
            "FromModifierName": { "Value": "ParamModifier" },
            "ToTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity" },
            "ToDynamicKey": { "Value": "MDF_RallyHP" },
            "TargetContextScope": "ContextModifier"
        });
        let mut ctx = ExecutionContext::new("Boss", "");
        ctx.modifier_owner_id = Some("Boss".into());
        ctx.modifier_uid = Some(dst_uid);
        ctx.callback_modifier_uid = Some(cb_uid);

        // Live ParamModifier (OnModifierAdd style)
        world.execute_task(&task, &mut ctx).unwrap();
        assert_eq!(
            world
                .modifier_engine
                .get_modifier(dst_uid)
                .unwrap()
                .dynamic_values
                .get(&h_rally),
            Some(&0.35)
        );

        // Destroyed ParamModifier (OnModifierRemove style -> reads destroyed_dyn_cache)
        if let Some(m) = world.modifier_engine.get_modifier_mut(dst_uid) {
            m.dynamic_values.insert(h_rally, 0.0);
        }
        let bundle = world.bundle.clone();
        world.modifier_engine.destroy_modifier(&bundle, cb_uid);
        world.execute_task(&task, &mut ctx).unwrap();
        assert_eq!(
            world
                .modifier_engine
                .get_modifier(dst_uid)
                .unwrap()
                .dynamic_values
                .get(&h_rally),
            Some(&0.35)
        );
    }

    #[test]
    fn copy_custom_from_dynamic_key_resolves_custom_string() {
        let mut world = make_world();
        let h_real = dotnet_hash("Origin_Level_A");
        let h_temp = dotnet_hash("TP_Temp");
        world.entity_dynamics.insert_str("__LEVEL__", h_real, 6.0);

        let task = json!({
            "$type": "RPG.GameCore.SetDynamicValueByCopying",
            "FromTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "LevelEntity" },
            "FromDynamicKey": { "Custom": true, "Key": "TP_DynamicValue_Origin_ActiveLevel" },
            "ToTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "LevelEntity" },
            "ToDynamicKey": { "Value": "TP_Temp" }
        });
        let mut ctx = ExecutionContext::new("Hero", "");
        ctx.custom_strings.insert(
            "TP_DynamicValue_Origin_ActiveLevel".into(),
            "Origin_Level_A".into(),
        );

        world.execute_task(&task, &mut ctx).unwrap();
        assert_eq!(
            world.entity_dynamics.get_str("__LEVEL__", h_temp),
            Some(6.0)
        );
    }

    #[test]
    fn copy_modifier_reads_entity_same_key_without_self_shadowing() {
        let mut world = make_world();
        let h_shared = dotnet_hash("StageAbility_MaxLayer");
        world.bundle_mut().load_global_modifier_value(
            "M_Consumer",
            &json!({
                "DynamicValues": {
                    "Floats": {
                        h_shared.to_string(): { "ReadInfo": { "Type": "None", "Index": 0 } }
                    }
                }
            }),
        );
        let mod_uid = world
            .grant_modifier_simple("Hero", "Hero", "M_Consumer")
            .unwrap()
            .unwrap();
        // Modifier initializes key to 0.0, while LevelEntity holds 8.0.
        if let Some(m) = world.modifier_engine.get_modifier_mut(mod_uid) {
            m.dynamic_values.insert(h_shared, 0.0);
        }
        world.entity_dynamics.insert_str("__LEVEL__", h_shared, 8.0);

        let task = json!({
            "$type": "RPG.GameCore.SetDynamicValueByCopying",
            "FromTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "LevelEntity" },
            "FromDynamicKey": { "Value": "StageAbility_MaxLayer" },
            "ToTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity" },
            "ToDynamicKey": { "Value": "StageAbility_MaxLayer" }
        });
        let mut ctx = ExecutionContext::new("Hero", "");
        ctx.modifier_owner_id = Some("Hero".into());
        ctx.modifier_uid = Some(mod_uid);

        world.execute_task(&task, &mut ctx).unwrap();
        assert_eq!(
            world
                .modifier_engine
                .get_modifier(mod_uid)
                .unwrap()
                .dynamic_values
                .get(&h_shared),
            Some(&8.0)
        );
    }

    #[test]
    fn copy_ability_declared_local_dynamic_updates_local_and_resolves() {
        let mut world = make_world();
        let h_charge = dotnet_hash("MDF_ChargeEnergy");
        let h_extra = dotnet_hash("ADF_ExtraEnergy");
        world
            .bundle_mut()
            .load_global_modifier_value("M_Buff", &json!({}));
        let buf_uid = world
            .grant_modifier_simple("Hero", "Hero", "M_Buff")
            .unwrap()
            .unwrap();
        if let Some(m) = world.modifier_engine.get_modifier_mut(buf_uid) {
            m.dynamic_values.insert(h_charge, 12.0);
        }

        let task = json!({
            "$type": "RPG.GameCore.SetDynamicValueByCopying",
            "FromTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
            "FromDynamicKey": { "Value": "MDF_ChargeEnergy" },
            "FromModifierName": { "Value": "M_Buff" },
            "ToDynamicKey": { "Value": "ADF_ExtraEnergy" }
        });
        let mut ctx = ExecutionContext::new("Hero", "TestSkill");
        ctx.local_dynamics.insert(h_extra, 0.0);

        world.execute_task(&task, &mut ctx).unwrap();
        assert_eq!(ctx.local_dynamics.get(&h_extra), Some(&12.0));
        assert_eq!(world.resolve_hash_value(h_extra, &ctx), 12.0);
    }

    #[test]
    fn copy_respects_all_target_context_scopes() {
        let mut world = make_world();
        let h_src = dotnet_hash("Src");
        let h_tpl = dotnet_hash("TDF_Out");
        let h_ab = dotnet_hash("ADF_Out");
        let h_mod = dotnet_hash("MDF_Out");
        let h_caster = dotnet_hash("Caster_Out");
        let h_owner = dotnet_hash("Owner_Out");
        let h_ent = dotnet_hash("Ent_Out");

        world.entity_dynamics.insert_str("Summon", h_src, 11.0);
        world.bundle_mut().load_global_modifier_value(
            "M_Host",
            &json!({
                "DynamicValues": {
                    "Floats": {
                        h_owner.to_string(): { "ReadInfo": { "Type": "None", "Index": 0 } },
                        h_caster.to_string(): { "ReadInfo": { "Type": "None", "Index": 0 } }
                    }
                }
            }),
        );
        // Modifier owned by Boss, cast by Hero.
        let mod_uid = world
            .grant_modifier_simple("Boss", "Hero", "M_Host")
            .unwrap()
            .unwrap();

        let mut ctx = ExecutionContext::new("Hero", "ScopeAb");
        ctx.modifier_owner_id = Some("Boss".into());
        ctx.modifier_uid = Some(mod_uid);
        ctx.param_entity_id = Some("Summon".into());
        ctx.template_dynamics = Some(std::sync::Arc::new(FxHashMap::default()));

        // 1. ContextTaskTemplate -> writes template_dynamics only (no leak to local_dynamics/entity)
        world
            .execute_task(
                &json!({
                    "$type": "RPG.GameCore.SetDynamicValueByCopying",
                    "FromTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity" },
                    "FromDynamicKey": { "Value": "Src" },
                    "ToDynamicKey": { "Value": "TDF_Out" },
                    "TargetContextScope": "ContextTaskTemplate"
                }),
                &mut ctx,
            )
            .unwrap();
        assert_eq!(
            ctx.template_dynamics.as_ref().unwrap().get(&h_tpl),
            Some(&11.0)
        );
        assert_eq!(ctx.local_dynamics.get(&h_tpl), None);
        assert_eq!(world.entity_dynamics.get_str("Boss", h_tpl), None);

        // 2. ContextAbility -> writes local_dynamics + caster equip_dynamics, NOT entity_dynamics or modifier
        world
            .execute_task(
                &json!({
                    "$type": "RPG.GameCore.SetDynamicValueByCopying",
                    "FromTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity" },
                    "FromDynamicKey": { "Value": "Src" },
                    "ToDynamicKey": { "Value": "ADF_Out" },
                    "TargetContextScope": "ContextAbility"
                }),
                &mut ctx,
            )
            .unwrap();
        assert_eq!(ctx.local_dynamics.get(&h_ab), Some(&11.0));
        assert_eq!(world.get_equip_dynamic("Hero", "ScopeAb", h_ab), Some(11.0));
        assert_eq!(world.get_equip_dynamic("Boss", "ScopeAb", h_ab), None);
        assert_eq!(world.entity_dynamics.get_str("Boss", h_ab), None);
        assert_eq!(world.entity_dynamics.get_str("Hero", h_ab), None);

        // 3. ContextModifier -> writes modifier_uid even when ToTargetType names another entity
        world
            .execute_task(
                &json!({
                    "$type": "RPG.GameCore.SetDynamicValueByCopying",
                    "FromTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity" },
                    "FromDynamicKey": { "Value": "Src" },
                    "ToTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                    "ToDynamicKey": { "Value": "MDF_Out" },
                    "TargetContextScope": "ContextModifier"
                }),
                &mut ctx,
            )
            .unwrap();
        assert_eq!(
            world
                .modifier_engine
                .get_modifier(mod_uid)
                .unwrap()
                .dynamic_values
                .get(&h_mod),
            Some(&11.0)
        );
        assert_eq!(world.entity_dynamics.get_str("Hero", h_mod), None);

        // 4. ContextCaster -> writes Hero (caster_id) entity dynamics, NOT Boss or modifier
        world
            .execute_task(
                &json!({
                    "$type": "RPG.GameCore.SetDynamicValueByCopying",
                    "FromTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity" },
                    "FromDynamicKey": { "Value": "Src" },
                    "ToDynamicKey": { "Value": "Caster_Out" },
                    "TargetContextScope": "ContextCaster"
                }),
                &mut ctx,
            )
            .unwrap();
        assert_eq!(world.entity_dynamics.get_str("Hero", h_caster), Some(11.0));
        assert_eq!(world.entity_dynamics.get_str("Boss", h_caster), None);
        assert_eq!(
            world
                .modifier_engine
                .get_modifier(mod_uid)
                .unwrap()
                .dynamic_values
                .get(&h_caster),
            None
        );

        // 5. ContextOwner -> writes Boss (modifier_owner_id) entity dynamics, NOT modifier_uid
        world
            .execute_task(
                &json!({
                    "$type": "RPG.GameCore.SetDynamicValueByCopying",
                    "FromTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity" },
                    "FromDynamicKey": { "Value": "Src" },
                    "ToDynamicKey": { "Value": "Owner_Out" },
                    "TargetContextScope": "ContextOwner"
                }),
                &mut ctx,
            )
            .unwrap();
        assert_eq!(world.entity_dynamics.get_str("Boss", h_owner), Some(11.0));
        assert_eq!(world.entity_dynamics.get_str("Hero", h_owner), None);
        assert_eq!(
            world
                .modifier_engine
                .get_modifier(mod_uid)
                .unwrap()
                .dynamic_values
                .get(&h_owner),
            None
        );

        // 6. TargetEntity -> writes LevelEntity without clobbering local_dynamics
        ctx.local_dynamics.insert(h_ent, 77.0);
        world
            .execute_task(
                &json!({
                    "$type": "RPG.GameCore.SetDynamicValueByCopying",
                    "FromTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity" },
                    "FromDynamicKey": { "Value": "Src" },
                    "ToTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "LevelEntity" },
                    "ToDynamicKey": { "Value": "Ent_Out" },
                    "TargetContextScope": "TargetEntity"
                }),
                &mut ctx,
            )
            .unwrap();
        assert_eq!(
            world.entity_dynamics.get_str("__LEVEL__", h_ent),
            Some(11.0)
        );
        assert_eq!(ctx.local_dynamics.get(&h_ent), Some(&77.0));
    }

    #[test]
    fn copy_propagates_can_suspend_across_multi_target_dynamic_value_watchers() {
        let mut world = make_world();
        world.set_free_run_rng_seed(Some(42));
        world.strict_unknown_tasks = true;
        let h_src = dotnet_hash("MasterFlag");
        let h_dst = dotnet_hash("SyncedFlag");
        let h_res = dotnet_hash("WatchResult");
        world.entity_dynamics.insert_str("Hero", h_src, 5.0);

        world.bundle_mut().load_global_modifier_value(
            "M_Watch",
            &json!({
                "OnDynamicValueChange": [{
                    "Key": { "Hash": h_dst },
                    "Ranges": [{
                        "Min": { "IsDynamic": false, "FixedValue": { "Value": 1 } },
                        "Max": { "IsDynamic": false, "FixedValue": { "Value": 10 } },
                        "OnChange": [{
                            "$type": "RPG.GameCore.RandomConfig",
                            "OddsList": [1, 1],
                            "TaskList": [
                                [{ "$type": "RPG.GameCore.SetDynamicValue", "TargetType": { "Alias": "ModifierOwnerEntity" }, "DynamicKey": { "Hash": h_res }, "Value": 10 }],
                                [{ "$type": "RPG.GameCore.SetDynamicValue", "TargetType": { "Alias": "ModifierOwnerEntity" }, "DynamicKey": { "Hash": h_res }, "Value": 20 }]
                            ]
                        }]
                    }]
                }]
            }),
        );
        world
            .grant_modifier_simple("Boss", "Boss", "M_Watch")
            .unwrap();
        world
            .grant_modifier_simple("Summon", "Summon", "M_Watch")
            .unwrap();

        world.bundle_mut().load_ability_value(
            "CopyAll",
            &json!({
                "OnStart": [{
                    "$type": "RPG.GameCore.SetDynamicValueByCopying",
                    "FromTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                    "FromDynamicKey": { "Value": "MasterFlag" },
                    "ToTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "AllEnemy" },
                    "ToDynamicKey": { "Value": "SyncedFlag" },
                    "TargetContextScope": "TargetEntity"
                }]
            }),
        );
        world.pause_random_configs(true).unwrap();

        let mut pending = world
            .execute_resumable_ability(
                "CopyAll",
                ExecutionContext::new("Hero", "CopyAll"),
                "OnStart",
            )
            .unwrap();
        let p1 = world
            .pending_random()
            .expect("must suspend on first target watcher");
        assert_eq!(world.entity_dynamics.get_str("Boss", h_dst), Some(5.0));
        assert_eq!(world.entity_dynamics.get_str("Summon", h_dst), None);

        world
            .resume_ability(&mut pending, &p1.id, Some("0"))
            .unwrap();
        let p2 = world
            .pending_random()
            .expect("must suspend on second target watcher");
        assert_eq!(world.entity_dynamics.get_str("Boss", h_res), Some(10.0));
        assert_eq!(world.entity_dynamics.get_str("Summon", h_dst), Some(5.0));

        world
            .resume_ability(&mut pending, &p2.id, Some("1"))
            .unwrap();
        assert!(pending.is_none());
        assert!(world.pending_random().is_none());
        assert_eq!(world.entity_dynamics.get_str("Summon", h_res), Some(20.0));
    }

    #[test]
    fn execute_dynamic_value_task_helper_returns_destination_key_hash() {
        let mut world = make_world();
        let h_flag = dotnet_hash("AIFlag");
        world.entity_dynamics.insert_str("Boss", h_flag, 2.0);
        world.entity_dynamics.insert_str("Summon", h_flag, 1.0);

        let copy_task = json!({
            "$type": "RPG.GameCore.SetDynamicValueByCopying",
            "FromTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity" },
            "FromDynamicKey": { "Value": "AIFlag" },
            "ToDynamicKey": { "Value": "AIFlag" }
        });
        let mut ctx = ExecutionContext::new("Summon", "");
        ctx.modifier_owner_id = Some("Summon".into());
        ctx.param_entity_id = Some("Boss".into());

        let written = world
            .execute_dynamic_value_task(&copy_task, &mut ctx)
            .unwrap();
        assert_eq!(written, Some(h_flag));
        assert_eq!(world.entity_dynamics.get_str("Summon", h_flag), Some(2.0));

        let add_task = json!({
            "$type": "RPG.GameCore.SetDynamicValueByAddValue",
            "Key": { "Value": "AIFlag" },
            "AddValue": { "IsDynamic": false, "FixedValue": { "Value": 1 } }
        });
        let written2 = world
            .execute_dynamic_value_task(&add_task, &mut ctx)
            .unwrap();
        assert_eq!(written2, Some(h_flag));
        assert_eq!(world.entity_dynamics.get_str("Summon", h_flag), Some(3.0));
    }

    #[test]
    fn copy_context_modifier_without_modifier_uid_is_noop_on_entities() {
        let mut world = make_world();
        let h_src = dotnet_hash("Src");
        let h_out = dotnet_hash("ModOnlyOut");
        world.entity_dynamics.insert_str("Summon", h_src, 19.0);
        world.entity_dynamics.insert_str("Hero", h_out, 3.0);
        world.entity_dynamics.insert_str("Boss", h_out, 4.0);

        let mut ctx = ExecutionContext::new("Hero", "NoModAb");
        ctx.modifier_owner_id = Some("Boss".into());
        ctx.param_entity_id = Some("Summon".into());
        assert!(ctx.modifier_uid.is_none());

        // Without ToTargetType
        world
            .execute_task(
                &json!({
                    "$type": "RPG.GameCore.SetDynamicValueByCopying",
                    "FromTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity" },
                    "FromDynamicKey": { "Value": "Src" },
                    "ToDynamicKey": { "Value": "ModOnlyOut" },
                    "TargetContextScope": "ContextModifier"
                }),
                &mut ctx,
            )
            .unwrap();
        // With explicit ToTargetType
        world
            .execute_task(
                &json!({
                    "$type": "RPG.GameCore.SetDynamicValueByCopying",
                    "FromTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity" },
                    "FromDynamicKey": { "Value": "Src" },
                    "ToTargetType": { "$type": "RPG.GameCore.TargetAlias", "Alias": "Caster" },
                    "ToDynamicKey": { "Value": "ModOnlyOut" },
                    "TargetContextScope": "ContextModifier"
                }),
                &mut ctx,
            )
            .unwrap();

        assert_eq!(world.entity_dynamics.get_str("Hero", h_out), Some(3.0));
        assert_eq!(world.entity_dynamics.get_str("Boss", h_out), Some(4.0));
    }

    #[test]
    fn context_owner_and_ability_add_value_and_set_value_do_not_read_stale_modifier() {
        let mut world = make_world();
        let h_owner = dotnet_hash("OwnerCounter");
        let h_ab = dotnet_hash("AbilityCounter");
        let h_set = dotnet_hash("OwnerFlag");

        world.bundle_mut().load_global_modifier_value(
            "M_Shadow",
            &json!({
                "DynamicValues": {
                    "Floats": {
                        h_owner.to_string(): { "ReadInfo": { "Type": "None", "Index": 0 } },
                        h_ab.to_string(): { "ReadInfo": { "Type": "None", "Index": 0 } },
                        h_set.to_string(): { "ReadInfo": { "Type": "None", "Index": 0 } }
                    }
                }
            }),
        );
        // Owned by Boss, cast by Hero; modifier holds stale non-zero values for the same keys.
        let mod_uid = world
            .grant_modifier_simple("Boss", "Hero", "M_Shadow")
            .unwrap()
            .unwrap();
        if let Some(m) = world.modifier_engine.get_modifier_mut(mod_uid) {
            m.dynamic_values.insert(h_owner, 100.0);
            m.dynamic_values.insert(h_ab, 200.0);
            m.dynamic_values.insert(h_set, 300.0);
        }

        let mut ctx = ExecutionContext::new("Hero", "ScopeAddAb");
        ctx.modifier_owner_id = Some("Boss".into());
        ctx.modifier_uid = Some(mod_uid);

        // Repeated SetDynamicValueByAddValue(ContextScope: "ContextOwner") accumulates on Boss entity_dynamics.
        let add_owner = json!({
            "$type": "RPG.GameCore.SetDynamicValueByAddValue",
            "Key": { "Value": "OwnerCounter" },
            "AddValue": { "IsDynamic": false, "FixedValue": { "Value": 2 } },
            "ContextScope": "ContextOwner"
        });
        world.execute_task(&add_owner, &mut ctx).unwrap();
        assert_eq!(world.entity_dynamics.get_str("Boss", h_owner), Some(2.0));
        world.execute_task(&add_owner, &mut ctx).unwrap();
        assert_eq!(world.entity_dynamics.get_str("Boss", h_owner), Some(4.0));
        assert_eq!(world.entity_dynamics.get_str("Hero", h_owner), None);
        assert_eq!(
            world
                .modifier_engine
                .get_modifier(mod_uid)
                .unwrap()
                .dynamic_values
                .get(&h_owner),
            Some(&100.0)
        );

        // Repeated SetDynamicValueByAddValue(ContextScope: "ContextAbility") accumulates in ability scope.
        let add_ab = json!({
            "$type": "RPG.GameCore.SetDynamicValueByAddValue",
            "Key": { "Value": "AbilityCounter" },
            "AddValue": { "IsDynamic": false, "FixedValue": { "Value": 3 } },
            "ContextScope": "ContextAbility"
        });
        world.execute_task(&add_ab, &mut ctx).unwrap();
        assert_eq!(ctx.local_dynamics.get(&h_ab), Some(&3.0));
        assert_eq!(
            world.get_equip_dynamic("Hero", "ScopeAddAb", h_ab),
            Some(3.0)
        );
        world.execute_task(&add_ab, &mut ctx).unwrap();
        assert_eq!(ctx.local_dynamics.get(&h_ab), Some(&6.0));
        assert_eq!(
            world.get_equip_dynamic("Hero", "ScopeAddAb", h_ab),
            Some(6.0)
        );
        assert_eq!(
            world
                .modifier_engine
                .get_modifier(mod_uid)
                .unwrap()
                .dynamic_values
                .get(&h_ab),
            Some(&200.0)
        );

        // SetDynamicValue(ContextScope: "ContextOwner") without TargetType writes to Boss (modifier_owner_id), not Hero (caster_id).
        let set_owner = json!({
            "$type": "RPG.GameCore.SetDynamicValue",
            "DynamicKey": { "Value": "OwnerFlag" },
            "Value": { "IsDynamic": false, "FixedValue": { "Value": 9 } },
            "ContextScope": "ContextOwner"
        });
        world.execute_task(&set_owner, &mut ctx).unwrap();
        assert_eq!(world.entity_dynamics.get_str("Boss", h_set), Some(9.0));
        assert_eq!(world.entity_dynamics.get_str("Hero", h_set), None);
        assert_eq!(
            world
                .modifier_engine
                .get_modifier(mod_uid)
                .unwrap()
                .dynamic_values
                .get(&h_set),
            Some(&300.0)
        );
    }

    #[test]
    fn context_ability_without_ability_name_and_modifier_without_uid_never_write_entity_dynamics() {
        let mut world = BattleWorld::new();
        world.add_entity(Entity::new(EntityId(1), "Boss", 100.0, 1000.0, true));
        let h_flag = dotnet_hash("AIFlag");
        world.entity_dynamics.insert(("Boss".into(), h_flag), 5.0);

        let mut ctx = ExecutionContext::new("Boss", "");
        ctx.modifier_owner_id = Some("Boss".into());

        for task in [
            json!({
                "$type": "RPG.GameCore.DefineDynamicValue",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                "DynamicKey": {"Value": "AIFlag"},
                "ContextScope": "ContextAbility"
            }),
            json!({
                "$type": "RPG.GameCore.SetDynamicValue",
                "DynamicKey": {"Value": "AIFlag"},
                "Value": {"IsDynamic": false, "FixedValue": {"Value": 9}},
                "ContextScope": "ContextAbility"
            }),
            json!({
                "$type": "RPG.GameCore.DefineDynamicValue",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                "DynamicKey": {"Value": "AIFlag"},
                "ContextScope": "ContextModifier"
            }),
            json!({
                "$type": "RPG.GameCore.SetDynamicValue",
                "DynamicKey": {"Value": "AIFlag"},
                "Value": {"IsDynamic": false, "FixedValue": {"Value": 7}},
                "ContextScope": "Modifier"
            }),
        ] {
            world.execute_task(&task, &mut ctx).unwrap();
            assert_eq!(
                world.entity_dynamics.get_str("Boss", h_flag),
                Some(5.0),
                "task must not fall through to entity_dynamics: {task}"
            );
        }
        assert_eq!(ctx.local_dynamics.get(&h_flag), Some(&9.0));
    }
}
