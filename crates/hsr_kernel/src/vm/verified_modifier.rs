//! Pure-Rust executable specification of the reverse-engineered Modifier rules.
//!
//! Scope (normal paths verified from Star Rail 4.8.0 native disassembly):
//! - `OnStack` layer add/force/clamp, two notifications, temporary stacking params,
//!   re-entrant version guard.
//! - `StackProperty` update-existing vs always-append, first-match property handles.
//! - `AbilityStatic::GetModifierValue` / `SetModifierValue` supported boundaries.
//!
//! This module is deliberately side-effect free. It is the migration target for
//! the legacy VM implementation; until call sites are switched over it is not
//! wired into battle execution. Unsupported SetModifierValue types return an
//! explicit error instead of silently approximating native behavior.

use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModifierState {
    ToBeAdded = 0,
    Alive = 1,
    ToBeRemoved = 2,
    Removed = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModifierValueType {
    Count = 0,
    Layer = 1,
    LifeTime = 2,
    Amount = 3,
    CurrentShield = 4,
    MaxLayer = 5,
    RawDeltaStackingLayer = 6,
    DeltaStackingLayer = 7,
}

impl ModifierValueType {
    pub fn from_i32(value: i32) -> Result<Self, ModifierValueError> {
        match value {
            0 => Ok(Self::Count),
            1 => Ok(Self::Layer),
            2 => Ok(Self::LifeTime),
            3 => Ok(Self::Amount),
            4 => Ok(Self::CurrentShield),
            5 => Ok(Self::MaxLayer),
            6 => Ok(Self::RawDeltaStackingLayer),
            7 => Ok(Self::DeltaStackingLayer),
            other => Err(ModifierValueError::UnsupportedValueType(other)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModifyOp {
    Unknow,
    Set,
    Add,
    Mul,
    MinSet,
    MaxSet,
    Other(i32),
}

impl ModifyOp {
    pub fn from_i32(value: i32) -> Self {
        match value {
            0 => Self::Unknow,
            1 => Self::Set,
            2 => Self::Add,
            3 => Self::Mul,
            4 => Self::MinSet,
            5 => Self::MaxSet,
            other => Self::Other(other),
        }
    }
}

/// Trace-only projection of one explicitly configured LifeTime mutation onto
/// the verified non-hotfix native reference model.
///
/// The caller must supply `legacy_after_life_time` and
/// `legacy_destroy_requested` from the legacy write it wants to audit. This
/// helper never mutates production state. It intentionally accepts only the
/// narrow exact-integer domain where the legacy `Option<f64>` active lifetime
/// can be compared with the native integer reference:
/// - `before_life_time` must be `Some(v)` with a positive active lifetime
///   (`v >= 1.0`); `None` is overloaded in the legacy engine
///   (permanent/indefinite) and `Some(-1.0)` would alias the reference's
///   permanent sentinel, so neither is projected;
/// - `v` and `requested` must be finite exact integers with magnitude below
///   the verified Task FixPoint-to-i32 rounding domain (`2^21`);
/// - only Set/Add/Mul are compared. Unknow/MinSet/MaxSet/Other stay out of this
///   shadow because the hotfix baseline can alter their native handling.
/// - Mul requires a non-overflowing signed i32 product; otherwise the test
///   would compare f64 legacy behavior against a wrapped integer result.
///
/// A positive finite `Some(v)` is mapped to `current_life=v` and the synthetic
/// active-lifetime sentinel `init_life_time=v` (any non--1 seed follows the
/// same native transition in this single set operation). This is NOT an
/// observed native initial lifetime and cannot detect a case where legacy
/// `Some(v)` was wrongly assigned to a natively permanent modifier. Native
/// `Some(v)`/`None` is reconstructed as `None` after Set(-1)/init=-1,
/// otherwise `Some(current_life)`.
#[derive(Debug, Clone, PartialEq)]
pub struct ExplicitLifetimeShadow {
    pub before_current_life: i32,
    pub before_init_life_time: i32,
    pub operand: i32,
    pub after_current_life: i32,
    pub after_init_life_time: i32,
    pub modeled_after_life_time: Option<f64>,
    pub modeled_value_change_notifications: Vec<i32>,
    pub modeled_remove_requests: Vec<i32>,
    /// Modeled post-state agrees with the legacy `Option<f64>` observation.
    pub value_matched: bool,
    /// Modeled immediate Remove(2) agrees with legacy `destroy_requested`.
    /// Legacy LifeTime never sets that flag in this task; a false value here
    /// flags a timing/modeling divergence rather than folding it into value.
    pub destroy_matched: bool,
    pub matched: bool,
}

/// Build a guarded shadow prediction for `SetModifierValue(ValueType=LifeTime)`
/// using the verified normal non-hotfix reference. See [`ExplicitLifetimeShadow`]
/// for the projection and domain restrictions. Returns `None` when the input is
/// outside the conservative comparable subset instead of approximating it.
pub fn shadow_explicit_lifetime_set(
    before_life_time: Option<f64>,
    requested: f64,
    op_type: i32,
    legacy_after_life_time: Option<f64>,
    legacy_destroy_requested: bool,
) -> Option<ExplicitLifetimeShadow> {
    if !matches!(ModifyOp::from_i32(op_type), ModifyOp::Set | ModifyOp::Add | ModifyOp::Mul) {
        return None;
    }
    let before = before_life_time?;
    let limit = crate::vm::verified_dynamic::FIXPOINT_ROUND_EXACT_MAX_ABS;
    let before_ok = before.is_finite()
        && before >= 1.0
        && before < limit
        && before.fract() == 0.0;
    let requested_ok = requested.is_finite()
        && requested.abs() < limit
        && requested.fract() == 0.0;
    if !before_ok || !requested_ok {
        return None;
    }
    let before_i32 =
        crate::vm::verified_dynamic::fixpoint_to_i32_round_nearest_even(before).ok()?;
    let operand = crate::vm::verified_dynamic::fixpoint_to_i32_round_nearest_even(requested).ok()?;
    if matches!(ModifyOp::from_i32(op_type), ModifyOp::Mul)
        && before_i32.checked_mul(operand).is_none()
    {
        return None;
    }
    let mut modeled = VerifiedModifier {
        init_life_time: before_i32,
        current_life: before_i32,
        ..Default::default()
    };
    modeled
        .set_modifier_value(ModifierValueType::LifeTime as i32, op_type, operand)
        .ok()?;
    let modeled_after_life_time = if modeled.init_life_time == -1 {
        None
    } else {
        Some(modeled.current_life as f64)
    };
    let modeled_remove_life = modeled.remove_requests.contains(&2);
    let value_matched = modeled_after_life_time == legacy_after_life_time;
    let destroy_matched = modeled_remove_life == legacy_destroy_requested;
    let matched = value_matched && destroy_matched;
    Some(ExplicitLifetimeShadow {
        before_current_life: before_i32,
        before_init_life_time: before_i32,
        operand,
        after_current_life: modeled.current_life,
        after_init_life_time: modeled.init_life_time,
        modeled_after_life_time,
        modeled_value_change_notifications: modeled.value_change_notifications.clone(),
        modeled_remove_requests: modeled.remove_requests.clone(),
        value_matched,
        destroy_matched,
        matched,
    })
}

/// Defaults read from the two native Config constructors in r6 metadata:
/// main `RPG.GameCore.SetModifierValue` `.ctor` RVA 0x1FB74420 and sibling
/// `RPG.GameCore.SetModifierValueByBehaviorFlag` `.ctor` RVA 0x1FB74770.
/// Both set ModifyFunction=Set(1), DynamicFloat fixedValue=-1.0, TaskEnabled=1;
/// ValueType is not written and remains zero-initialized Count(0).
///
/// IMPORTANT: these are **raw constructor / omitted-bitmask defaults**, not
/// proven effective defaults from official JSON baking. Older V2 logs
/// (2026-11-14, predating the current 4.8.0 client files) show Layer changes
/// near the Evernight Energy omitted-ValueType task, but do not prove that
/// SetModifierValue itself caused them. Current 4.8.0 non-hotfix native code
/// rejects Layer(1) with an exception, so the effective baked default remains
/// unresolved. Keep production defaults unchanged until a current-build
/// instance/entry trace or shadow audit distinguishes these layers.
pub const SET_MODIFIER_VALUE_CTOR_DEFAULT_MODIFY_FUNCTION: i32 = 1;
pub const SET_MODIFIER_VALUE_CTOR_DEFAULT_VALUE_TYPE: i32 = 0;
pub const SET_MODIFIER_VALUE_CTOR_DEFAULT_VALUE: f64 = -1.0;
pub const SET_MODIFIER_VALUE_CTOR_DEFAULT_TASK_ENABLED: bool = true;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModifierValueError {
    UnsupportedValueType(i32),
    UnsupportedMutation(ModifierValueType),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StackPropertyEntry {
    pub prop: i32,
    pub stack_index: usize,
    pub component: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StackParamData {
    pub expected_layer_add: i32,
    pub actual_layer_delta: i32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PropertyChange {
    pub prop: i32,
    pub old: f64,
    pub new: f64,
}

/// Property stacks belonging to ability components. In native code the values
/// live in `TurnBasedAbilityComponent.GetPropertyStack(prop)+0x30`; modifiers
/// only retain `(prop, stack_index, component)` handles.
#[derive(Debug, Clone, Default)]
pub struct PropertyStacks {
    values: HashMap<(u32, i32), Vec<f64>>,
    pub change_notifications: Vec<(u32, PropertyChange)>,
}

impl PropertyStacks {
    /// `TurnBasedAbilityComponent.StackProperty`: returns the new slot index.
    /// If `record_target` is Some, the component appends the handle BEFORE notify;
    /// with None the modifier appends it AFTER the component call returns.
    pub fn stack_property(
        &mut self,
        component: u32,
        prop: i32,
        value: f64,
        record_target: Option<&mut Vec<StackPropertyEntry>>,
    ) -> usize {
        let slots = self.values.entry((component, prop)).or_default();
        let new_index = slots.len();
        slots.push(value);
        if let Some(target) = record_target {
            target.push(StackPropertyEntry { prop, stack_index: new_index, component });
        }
        // Native `_AfterPropertyChanged` is observable only when the value change is not silent.
        self.change_notifications.push((component, PropertyChange { prop, old: f64::NAN, new: value }));
        new_index
    }

    /// `TurnBasedAbilityComponent.UpdateStackPropertyValue` normal path: slot is written
    /// first, then `skip_notify` is checked, then equality suppresses notification.
    pub fn update_stack_property_value(
        &mut self,
        component: u32,
        prop: i32,
        index: usize,
        value: f64,
        skip_notify: bool,
    ) -> bool {
        let Some(slots) = self.values.get_mut(&(component, prop)) else { return false };
        let Some(slot) = slots.get_mut(index) else { return false };
        let old = *slot;
        *slot = value;
        if !skip_notify && old != value {
            self.change_notifications.push((component, PropertyChange { prop, old, new: value }));
        }
        true
    }

    pub fn read(&self, component: u32, prop: i32, index: usize) -> Option<f64> {
        self.values.get(&(component, prop)).and_then(|v| v.get(index)).copied()
    }

    pub fn slots(&self, component: u32, prop: i32) -> &[f64] {
        self.values.get(&(component, prop)).map(Vec::as_slice).unwrap_or(&[])
    }
}

#[derive(Debug, Clone)]
pub struct VerifiedModifier {
    pub state: ModifierState,
    pub layer: i32,
    pub base_max_layer: i32,
    pub extra_max_layer: i32,
    pub layer_add_when_stack: i32,
    pub force_layer_when_stack: Option<i32>,
    pub count: i32,
    pub init_life_time: i32,
    pub current_life: i32,
    /// Caller-injected shield snapshot returned by
    /// `get_modifier_value(CurrentShield)`. Native `GetModifierValue` tail-calls
    /// `TurnBasedModifierInstance::GetShieldValue` (RVA `0x0FCE3480`):
    /// - `HasValidShield` (RVA `0x0FCE3800`) first checks behavior flag `0xA`
    ///   and then an Owner/global runtime condition;
    /// - false returns static cell RVA `0x9B2CE20` (same as Clamp01 lower bound;
    ///   r6 runtime sample on 2026-12-28 confirmed value 0 = FixPoint.ZERO);
    /// - true reads `[modifier+0x238]+0x28`, or if absent falls back to a
    ///   `modifier+0x18` virtual call with an out FixPoint slot.
    /// Therefore `shield_value` represents only a call-time injected snapshot.
    /// `0.0` matches the confirmed invalid-shield return but remains a
    /// caller-injected high-level snapshot, not a bit-exact FixPoint or proof
    /// of no side effects on valid-shield paths.
    /// Shield generation/consumption/stacking and `SetModifierValue(CurrentShield)`
    /// mutation are deliberately not modeled; native and reference writes reject.
    pub shield_value: f64,
    /// Behavior-flag bitset; bit 0x3F models `ContainsBehaviorFlag(..., 0x3F)`.
    pub behavior_flag_mask: u64,
    pub cur_re_onstack_version: i32,
    pub max_re_onstack_version: i32,
    pub is_popping_stack_property: bool,
    pub stack_properties: Vec<StackPropertyEntry>,
    pub param_data_for_stacking: Vec<StackParamData>,
    pub stacks: PropertyStacks,
    pub layer_notifications: Vec<i32>,
    /// Raw `reason` argument passed to native
    /// `TurnBasedModifierInstance._OnModifierValueChanged(this,
    /// ModifierValueBindType)`. r6 metadata confirms the enum is
    /// `RPG.GameCore.ModifierValueBindType`: Layer=0, Count=1, MaxLayer=2,
    /// LifeTime=3, End=4. Observed native call sites pass `0` for Layer changes
    /// and `3` for `SetModifierValue` LifeTime changes; this is NOT the
    /// `ModifierValueType` enum value (`LifeTime == 2`).
    pub value_change_notifications: Vec<i32>,
    pub remove_requests: Vec<i32>,
    pub skipped_stack_property_calls: usize,
}

impl Default for VerifiedModifier {
    fn default() -> Self {
        Self {
            state: ModifierState::Alive,
            layer: 1,
            base_max_layer: 99,
            extra_max_layer: 0,
            layer_add_when_stack: 0,
            force_layer_when_stack: None,
            count: 1,
            init_life_time: 3,
            current_life: 3,
            shield_value: 0.0,
            behavior_flag_mask: 0,
            cur_re_onstack_version: 0,
            max_re_onstack_version: 0,
            is_popping_stack_property: false,
            stack_properties: Vec::new(),
            param_data_for_stacking: Vec::new(),
            stacks: PropertyStacks::default(),
            layer_notifications: Vec::new(),
            value_change_notifications: Vec::new(),
            remove_requests: Vec::new(),
            skipped_stack_property_calls: 0,
        }
    }
}

impl VerifiedModifier {
    /// `TurnBasedModifierInstance.OnStack` RVA 0x0FCE6AF0, verified normal path.
    pub fn on_stack(&mut self) {
        self.on_stack_with(|_| {});
    }

    /// Same as `on_stack`, invoking `behavior_event` between version stamping and restore.
    /// The closure models the behavior-flag event callbacks that may re-enter `OnStack`.
    pub fn on_stack_with<F: FnMut(&mut Self)>(&mut self, mut behavior_event: F) {
        let expected_add = if self.force_layer_when_stack.is_some() { 0 } else { self.layer_add_when_stack };
        self.param_data_for_stacking.push(StackParamData { expected_layer_add: expected_add, actual_layer_delta: 0 });

        let old_layer = self.layer;
        let candidate = match self.force_layer_when_stack {
            Some(forced) => forced,
            None => old_layer.wrapping_add(self.layer_add_when_stack),
        };
        if candidate != old_layer {
            self.layer = candidate;
            self.layer_notifications.push(0);
        }

        // Phase 2 re-reads the fields: callbacks may have modified them.
        let current = self.layer;
        let cap = 1i32.max(self.extra_max_layer.wrapping_add(self.base_max_layer));
        let clamped = current.min(cap);
        if current != clamped {
            self.layer = clamped;
            self.layer_notifications.push(0);
        }
        if let Some(param) = self.param_data_for_stacking.last_mut() {
            param.actual_layer_delta = self.layer.wrapping_sub(old_layer);
        }

        let old_cur = self.cur_re_onstack_version;
        let new_max = self.max_re_onstack_version.wrapping_add(1);
        self.max_re_onstack_version = new_max;
        self.cur_re_onstack_version = new_max;
        behavior_event(self);
        if self.cur_re_onstack_version == 1 {
            self.max_re_onstack_version = 0;
            self.cur_re_onstack_version = 0;
        } else {
            self.cur_re_onstack_version = old_cur;
        }
        // Verified native temporary parameter is popped on normal return.
        self.param_data_for_stacking.pop();
    }

    pub fn stack_property(&mut self, prop: i32, value: f64, component: u32, override_existing: bool) {
        if (self.state as i32) > (ModifierState::Alive as i32)
            || self.is_popping_stack_property
            || self.cur_re_onstack_version != self.max_re_onstack_version
        {
            self.skipped_stack_property_calls += 1;
            return;
        }
        if override_existing {
            if let Some(index) = self.stack_properties.iter().position(|e| e.prop == prop && e.component == component) {
                let item = self.stack_properties[index];
                self.stacks.update_stack_property_value(component, prop, item.stack_index, value, false);
                return;
            }
            // Component appends the new handle internally before notification.
            self.stacks.stack_property(component, prop, value, Some(&mut self.stack_properties));
            return;
        }
        // Always append: component pushes with no target list, then modifier appends after return.
        let new_index = self.stacks.stack_property(component, prop, value, None);
        self.stack_properties.push(StackPropertyEntry { prop, stack_index: new_index, component });
    }

    /// First entry whose property matches; reads its component/index value slot.
    pub fn try_get_stack_property_value(&self, prop: i32) -> Option<f64> {
        let item = self.stack_properties.iter().find(|e| e.prop == prop)?;
        self.stacks.read(item.component, prop, item.stack_index)
    }

    /// First entry whose property matches; ignores component in the search (verified native quirk).
    pub fn try_update_stack_property_value(&mut self, prop: i32, value: f64, skip_notify: bool) -> bool {
        let Some(item) = self.stack_properties.iter().copied().find(|e| e.prop == prop) else { return false };
        self.stacks.update_stack_property_value(item.component, prop, item.stack_index, value, skip_notify)
    }

    /// Model live `AbilityStatic::GetModifierValue` overload RVA `0x0F988010`
    /// (`argc2_a`). The separate overload RVA `0x0F988210` (`argc2_b`) is a
    /// read-only accessor over a compact precomputed FixPoint snapshot object:
    /// it supports only types 0/1/2/3/5 and throws for CurrentShield/others.
    /// That precomputed snapshot type is intentionally not mixed into
    /// `VerifiedModifier`; its exact managed class name is still unknown.
    pub fn get_modifier_value(&self, value_type: ModifierValueType) -> Result<f64, ModifierValueError> {
        match value_type {
            ModifierValueType::Count => Ok(self.count as f64),
            ModifierValueType::Layer => Ok(self.layer as f64),
            ModifierValueType::LifeTime => Ok(self.current_life as f64),
            ModifierValueType::Amount => Ok(1.0),
            ModifierValueType::CurrentShield => Ok(self.shield_value),
            ModifierValueType::MaxLayer => Ok(1i32.max(self.extra_max_layer.wrapping_add(self.base_max_layer)) as f64),
            ModifierValueType::RawDeltaStackingLayer => Ok(self.param_data_for_stacking.last().map(|p| p.expected_layer_add).unwrap_or(0) as f64),
            ModifierValueType::DeltaStackingLayer => Ok(self.param_data_for_stacking.last().map(|p| p.actual_layer_delta).unwrap_or(0) as f64),
        }
    }

    /// Model `AbilityStatic::TryGetModifierValue` RVA `0x0F987EE0` (hotfix
    /// baseline). Native first stores static RVA `0x9B2CE20` into the out
    /// FixPoint slot, then:
    /// - for RawDeltaStackingLayer/DeltaStackingLayer, if
    ///   `GetCurStackingParamData` returns null, returns false and leaves the
    ///   zero default; otherwise calls GetModifierValue and returns true;
    /// - for every other type, calls GetModifierValue inside a native try/catch.
    ///   Success returns true; native exceptions (for example null modifier for
    ///   most types, or invalid raw enum) are caught, reset out to static zero
    ///   and return false. Rust `&self` + typed `ModifierValueType` exclude
    ///   those native failure inputs, so valid non-Delta calls always yield Some.
    /// `None` here means native false with default-zero out value; `Some(v)`
    /// means true with out=v. Invalid raw enum values throw natively and are
    /// prevented by the typed parameter.
    pub fn try_get_modifier_value(&self, value_type: ModifierValueType) -> Option<f64> {
        match value_type {
            ModifierValueType::RawDeltaStackingLayer
            | ModifierValueType::DeltaStackingLayer
                if self.param_data_for_stacking.is_empty() =>
            {
                None
            }
            _ => self.get_modifier_value(value_type).ok(),
        }
    }

    /// `AbilityStatic::SetModifierValue` RVA 0x0F988350. Only Count(0) and LifeTime(2)
    /// are accepted; all other value types construct and throw a native exception.
    /// This models the normal non-hotfix baseline. r7 runtime sampling on
    /// 2026-12-28 read all five relevant hotfix gate bytes as 0 at the startup
    /// dump (~3 s after process start, before battle). A later login/server
    /// hotfix update could still redirect the battle-time path; battle-time
    /// gate values remain unsampled.
    ///
    /// Native Count/LifeTime paths converge on common tail RVA 0x0F9885F1. That
    /// tail can call `EventDispatch(0x375, modifier, true)`, but only after
    /// additional external gates (TurnBasedModifierInstance identity, a static
    /// name/config lookup derived from modifier +0xB0 or +0x28, a non-empty row
    /// field, and an Owner GameEntity component lookup). Those gates and the
    /// event subscribers are not represented in this minimal reference state,
    /// so this method deliberately does not fabricate a 0x375 dispatch counter.
    pub fn set_modifier_value(&mut self, value_type: i32, op_type: i32, operand: i32) -> Result<(), ModifierValueError> {
        let value_type = ModifierValueType::from_i32(value_type)?;
        let op = ModifyOp::from_i32(op_type);
        let apply = |old: i32| -> i32 {
            match op {
                ModifyOp::Set => operand,
                ModifyOp::Add => old.wrapping_add(operand),
                ModifyOp::Mul => old.wrapping_mul(operand),
                ModifyOp::Unknow
                | ModifyOp::MinSet
                | ModifyOp::MaxSet
                | ModifyOp::Other(_) => old,
            }
        };
        match value_type {
            ModifierValueType::Count => {
                let candidate = apply(self.count);
                let new_count = if candidate > 0 { candidate } else { 0 };
                self.count = new_count;
                if self.count <= 0 && (self.behavior_flag_mask & 0x3F) == 0 {
                    self.remove_requests.push(9);
                }
                Ok(())
            }
            ModifierValueType::LifeTime => {
                if self.init_life_time == -1 {
                    return Ok(());
                }
                let candidate = apply(self.current_life);
                if candidate != self.current_life {
                    self.current_life = candidate;
                    // Native RVA 0x0F988595..0x0F98859D passes edx=3, not the
                    // ModifierValueType::LifeTime discriminant (2).
                    self.value_change_notifications.push(3);
                }
                if matches!(op, ModifyOp::Set) && candidate == -1 {
                    self.init_life_time = -1;
                    return Ok(());
                }
                if candidate <= 0 {
                    self.remove_requests.push(2);
                }
                Ok(())
            }
            other => Err(ModifierValueError::UnsupportedMutation(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_stack_add_clamps_and_notifies_twice() {
        let mut m = VerifiedModifier { layer: 1, layer_add_when_stack: 4, base_max_layer: 3, ..Default::default() };
        m.on_stack();
        assert_eq!(m.layer, 3);
        assert_eq!(m.layer_notifications, vec![0, 0]);
        assert_eq!((m.cur_re_onstack_version, m.max_re_onstack_version), (0, 0));
        assert!(m.param_data_for_stacking.is_empty());
    }

    #[test]
    fn force_set_negative_has_no_lower_clamp_and_raw_delta_is_zero_when_forced() {
        let mut m = VerifiedModifier { layer: 1, layer_add_when_stack: 4, force_layer_when_stack: Some(-2), base_max_layer: 5, ..Default::default() };
        let mut inside = (0, 0, 0);
        m.on_stack_with(|m| {
            inside = (
                m.get_modifier_value(ModifierValueType::RawDeltaStackingLayer).unwrap() as i32,
                m.get_modifier_value(ModifierValueType::DeltaStackingLayer).unwrap() as i32,
                m.param_data_for_stacking.len(),
            );
        });
        assert_eq!(m.layer, -2);
        assert_eq!(m.layer_notifications, vec![0]);
        assert_eq!(inside, (0, -3, 1));
        assert_eq!(m.get_modifier_value(ModifierValueType::DeltaStackingLayer).unwrap(), 0.0);
    }

    #[test]
    fn cap_degenerates_to_one_but_never_lifts_nonpositive_layer() {
        let mut m = VerifiedModifier { layer: 5, layer_add_when_stack: 0, base_max_layer: -3, ..Default::default() };
        m.on_stack();
        assert_eq!((m.layer, m.layer_notifications.clone()), (1, vec![0]));
        let mut neg = VerifiedModifier { layer: 1, force_layer_when_stack: Some(-3), base_max_layer: 5, ..Default::default() };
        neg.on_stack();
        assert_eq!(neg.layer, -3);
        assert_eq!(neg.layer_notifications, vec![0]);
    }

    #[test]
    fn nested_onstack_version_blocks_stale_outer_stack_property() {
        let mut m = VerifiedModifier { layer: 1, layer_add_when_stack: 0, ..Default::default() };
        let mut entered_inner = false;
        let mut seen_after_inner = (0, 0);
        m.on_stack_with(|m| {
            if !entered_inner {
                entered_inner = true;
                m.on_stack_with(|_| {});
                seen_after_inner = (m.cur_re_onstack_version, m.max_re_onstack_version);
                m.stack_property(7, 99.0, 1, false);
            }
        });
        assert_eq!(seen_after_inner, (1, 2));
        assert!(m.stack_properties.is_empty());
        assert_eq!(m.skipped_stack_property_calls, 1);
        assert_eq!((m.cur_re_onstack_version, m.max_re_onstack_version), (0, 0));
        assert!(m.param_data_for_stacking.is_empty());
    }

    #[test]
    fn stack_property_bool_true_is_upsert_by_prop_and_component_false_always_appends() {
        let mut m = VerifiedModifier::default();
        m.stack_property(7, 10.0, 1, true);
        m.stack_property(7, 20.0, 1, true);
        assert_eq!(m.stack_properties.len(), 1);
        assert_eq!(m.stacks.slots(1, 7), &[20.0]);
        m.stack_property(7, 30.0, 1, false);
        assert_eq!(m.stack_properties.len(), 2);
        assert_eq!(m.stacks.slots(1, 7), &[20.0, 30.0]);
        // Different component is a new slot for bool=true.
        m.stack_property(7, 5.0, 2, true);
        assert_eq!(m.stack_properties.len(), 3);
        assert_eq!(m.stacks.slots(2, 7), &[5.0]);
        // TryGet/TryUpdate use the FIRST entry with this prop only: component 1 index 0.
        assert_eq!(m.try_get_stack_property_value(7), Some(20.0));
        assert!(m.try_update_stack_property_value(7, 40.0, false));
        assert_eq!(m.stacks.slots(1, 7), &[40.0, 30.0]);
        assert_eq!(m.stacks.slots(2, 7), &[5.0]);
        assert_eq!(m.try_get_stack_property_value(7), Some(40.0));
    }

    #[test]
    fn stack_property_guards_and_silent_update() {
        let mut m = VerifiedModifier { state: ModifierState::ToBeRemoved, ..Default::default() };
        m.stack_property(1, 10.0, 1, true);
        assert!(m.stack_properties.is_empty());
        assert_eq!(m.skipped_stack_property_calls, 1);
        let mut m = VerifiedModifier { state: ModifierState::ToBeAdded, ..Default::default() };
        m.stack_property(1, 10.0, 1, true);
        assert_eq!(m.try_get_stack_property_value(1), Some(10.0));
        let before = m.stacks.change_notifications.len();
        assert!(m.try_update_stack_property_value(1, 99.0, true));
        assert_eq!(m.try_get_stack_property_value(1), Some(99.0));
        assert_eq!(m.stacks.change_notifications.len(), before);
        assert!(m.try_update_stack_property_value(1, 99.0, false));
        assert_eq!(m.stacks.change_notifications.len(), before); // equal value no notify
        assert!(m.try_update_stack_property_value(1, 100.0, false));
        assert_eq!(m.stacks.change_notifications.len(), before + 1);
    }

    #[test]
    fn set_count_set_add_mul_override_other_and_lower_clamp_zero() {
        for (op, operand, expected) in [
            (1, 8, 8),
            (2, 4, 7),
            (3, -2, 0),
            (0, 99, 3),
            (4, 99, 3),
            (5, 99, 3),
            (99, 99, 3),
        ] {
            let mut m = VerifiedModifier { count: 3, ..Default::default() };
            m.set_modifier_value(0, op, operand).unwrap();
            assert_eq!(m.count, expected);
        }
        let mut m = VerifiedModifier { count: 1, ..Default::default() };
        m.set_modifier_value(0, 2, -10).unwrap();
        assert_eq!((m.count, m.remove_requests.clone()), (0, vec![9]));
        let mut m = VerifiedModifier { count: 0, ..Default::default() };
        m.set_modifier_value(0, 1, 0).unwrap();
        m.set_modifier_value(0, 1, -5).unwrap();
        assert_eq!(m.remove_requests, vec![9, 9]);
        assert_eq!(ModifyOp::from_i32(0), ModifyOp::Unknow);
        assert_eq!(ModifyOp::from_i32(1), ModifyOp::Set);
        assert_eq!(ModifyOp::from_i32(2), ModifyOp::Add);
        assert_eq!(ModifyOp::from_i32(3), ModifyOp::Mul);
        assert_eq!(ModifyOp::from_i32(4), ModifyOp::MinSet);
        assert_eq!(ModifyOp::from_i32(5), ModifyOp::MaxSet);
        assert_eq!(ModifyOp::from_i32(6), ModifyOp::Other(6));
        // r6 raw Config ctor defaults: ValueType=Count, ModifyFunction=Set,
        // Value=-1.0. Native non-hotfix Count path clamps to 0 and requests
        // Remove(reason=9) unless behavior flag 0x3F is present. This unit test
        // locks constructor semantics only; it does NOT claim omitted JSON
        // keys bake to these values. Older V2 logs showing Layer changes are
        // not direct current-build evidence of the baked default.
        let mut ctor_defaults = VerifiedModifier { count: 3, ..Default::default() };
        ctor_defaults
            .set_modifier_value(
                SET_MODIFIER_VALUE_CTOR_DEFAULT_VALUE_TYPE,
                SET_MODIFIER_VALUE_CTOR_DEFAULT_MODIFY_FUNCTION,
                SET_MODIFIER_VALUE_CTOR_DEFAULT_VALUE as i32,
            )
            .unwrap();
        assert_eq!(ctor_defaults.count, 0);
        assert_eq!(ctor_defaults.remove_requests, vec![9]);
        assert!(SET_MODIFIER_VALUE_CTOR_DEFAULT_TASK_ENABLED);
        // MinSet/MaxSet remain no-ops for LifeTime too (normal non-hotfix path).
        for op in [0, 4, 5] {
            let mut m = VerifiedModifier { current_life: 3, init_life_time: 5, ..Default::default() };
            m.set_modifier_value(2, op, 99).unwrap();
            assert_eq!((m.current_life, m.init_life_time), (3, 5));
            assert!(m.value_change_notifications.is_empty());
            assert!(m.remove_requests.is_empty());
        }
    }

    #[test]
    fn count_behavior_flag_suppresses_removal_but_signed_overflow_wraps_then_clamps() {
        let mut m = VerifiedModifier { count: 1, behavior_flag_mask: 0x3F, ..Default::default() };
        m.set_modifier_value(0, 2, -10).unwrap();
        assert_eq!((m.count, m.remove_requests.clone()), (0, vec![]));
        let mut m = VerifiedModifier { count: i32::MAX, ..Default::default() };
        m.set_modifier_value(0, 2, 1).unwrap();
        assert_eq!((m.count, m.remove_requests.clone()), (0, vec![9]));
    }

    #[test]
    fn lifetime_change_notifies_once_and_nonpositive_requests_removal_even_if_equal() {
        let mut m = VerifiedModifier { current_life: 3, init_life_time: 3, ..Default::default() };
        m.set_modifier_value(2, 2, -1).unwrap();
        assert_eq!((m.current_life, m.value_change_notifications.clone()), (2, vec![3]));
        assert!(m.remove_requests.is_empty());
        m.set_modifier_value(2, 2, -2).unwrap();
        assert_eq!((m.current_life, m.remove_requests.clone()), (0, vec![2]));
        assert_eq!(m.value_change_notifications.len(), 2);

        let mut m = VerifiedModifier { current_life: -2, init_life_time: 7, ..Default::default() };
        m.set_modifier_value(2, 2, 0).unwrap();
        assert_eq!((m.current_life, m.value_change_notifications.clone(), m.remove_requests.clone()), (-2, vec![], vec![2]));
    }

    #[test]
    fn lifetime_set_minus_one_freezes_init_and_ignores_later_writes() {
        let mut m = VerifiedModifier { current_life: 3, init_life_time: 3, ..Default::default() };
        m.set_modifier_value(2, 1, -1).unwrap();
        assert_eq!((m.current_life, m.init_life_time, m.remove_requests.clone()), (-1, -1, vec![]));
        assert_eq!(m.value_change_notifications, vec![3]);
        m.set_modifier_value(2, 2, 5).unwrap();
        assert_eq!((m.current_life, m.value_change_notifications.len(), m.remove_requests.clone()), (-1, 1, vec![]));
    }

    #[test]
    fn set_modifier_value_tail_boundary_regressions() {
        // A permanently frozen modifier skips every LifeTime write before
        // computing candidate. Native still reaches common tail 5F1, but it
        // does not call _OnModifierValueChanged(3) or request removal here.
        let mut frozen = VerifiedModifier {
            current_life: 7,
            init_life_time: -1,
            ..Default::default()
        };
        let before = (
            frozen.current_life,
            frozen.init_life_time,
            frozen.remove_requests.clone(),
            frozen.value_change_notifications.clone(),
        );
        for op in [1, 2, 3, 0, 9] {
            frozen.set_modifier_value(2, op, -1).unwrap();
            assert_eq!(
                (
                    frozen.current_life,
                    frozen.init_life_time,
                    frozen.remove_requests.clone(),
                    frozen.value_change_notifications.clone(),
                ),
                before,
                "op {op} must be ignored when InitLifeTime == -1"
            );
        }

        // Only Set(1) with candidate -1 makes the modifier permanent.
        // Add/Mul yielding -1 still notify on change and request Remove(2),
        // while leaving InitLifeTime unchanged.
        for (op, old, operand) in [(2, 2, -3), (3, 1, -1)] {
            let mut m = VerifiedModifier {
                current_life: old,
                init_life_time: 5,
                ..Default::default()
            };
            m.set_modifier_value(2, op, operand).unwrap();
            assert_eq!(m.current_life, -1);
            assert_eq!(m.init_life_time, 5);
            assert_eq!(m.value_change_notifications, vec![3]);
            assert_eq!(m.remove_requests, vec![2]);
        }

        // Count unchanged is still passed through set_Count in native code,
        // but the reference does not synthesize a value-change notification.
        let mut unchanged = VerifiedModifier { count: 3, ..Default::default() };
        unchanged.set_modifier_value(0, 1, 3).unwrap();
        assert_eq!(unchanged.count, 3);
        assert!(unchanged.remove_requests.is_empty());
        assert!(unchanged.value_change_notifications.is_empty());

        // Same lower-clamp rule with retained flag vs ordinary zero removal.
        let mut retained = VerifiedModifier {
            count: 0,
            behavior_flag_mask: 0x3F,
            ..Default::default()
        };
        retained.set_modifier_value(0, 1, 0).unwrap();
        assert_eq!((retained.count, retained.remove_requests.clone()), (0, vec![]));
        let mut ordinary = VerifiedModifier { count: 0, ..Default::default() };
        ordinary.set_modifier_value(0, 1, 0).unwrap();
        assert_eq!((ordinary.count, ordinary.remove_requests.clone()), (0, vec![9]));
        assert!(ordinary.value_change_notifications.is_empty());
    }

    #[test]
    fn get_modifier_value_returns_shield_snapshot_and_other_native_branches() {
        let mut m = VerifiedModifier {
            count: 4,
            layer: 2,
            current_life: 7,
            shield_value: 12.5,
            base_max_layer: 3,
            extra_max_layer: -5,
            ..Default::default()
        };
        assert_eq!(m.get_modifier_value(ModifierValueType::Count).unwrap(), 4.0);
        assert_eq!(m.get_modifier_value(ModifierValueType::Layer).unwrap(), 2.0);
        assert_eq!(m.get_modifier_value(ModifierValueType::LifeTime).unwrap(), 7.0);
        assert_eq!(m.get_modifier_value(ModifierValueType::Amount).unwrap(), 1.0);
        assert_eq!(m.get_modifier_value(ModifierValueType::CurrentShield).unwrap(), 12.5);
        // Native MaxLayer = max(1, wrapping_add(extra, base)).
        assert_eq!(m.get_modifier_value(ModifierValueType::MaxLayer).unwrap(), 1.0);
        m.extra_max_layer = 10;
        assert_eq!(m.get_modifier_value(ModifierValueType::MaxLayer).unwrap(), 13.0);
        // Delta branches read the top OnStack parameter; outside OnStack they are zero.
        assert_eq!(m.get_modifier_value(ModifierValueType::RawDeltaStackingLayer).unwrap(), 0.0);
        assert_eq!(m.get_modifier_value(ModifierValueType::DeltaStackingLayer).unwrap(), 0.0);
        assert_eq!(m.try_get_modifier_value(ModifierValueType::RawDeltaStackingLayer), None);
        assert_eq!(m.try_get_modifier_value(ModifierValueType::DeltaStackingLayer), None);
        assert_eq!(m.try_get_modifier_value(ModifierValueType::Count), Some(4.0));
        assert_eq!(m.try_get_modifier_value(ModifierValueType::Amount), Some(1.0));
        assert_eq!(m.try_get_modifier_value(ModifierValueType::CurrentShield), Some(12.5));
        m.param_data_for_stacking.push(StackParamData {
            expected_layer_add: 4,
            actual_layer_delta: 2,
        });
        assert_eq!(m.get_modifier_value(ModifierValueType::RawDeltaStackingLayer).unwrap(), 4.0);
        assert_eq!(m.get_modifier_value(ModifierValueType::DeltaStackingLayer).unwrap(), 2.0);
        assert_eq!(m.try_get_modifier_value(ModifierValueType::RawDeltaStackingLayer), Some(4.0));
        assert_eq!(m.try_get_modifier_value(ModifierValueType::DeltaStackingLayer), Some(2.0));
        // Reading shield is supported, but native SetModifierValue(CurrentShield) still throws.
        assert_eq!(
            m.set_modifier_value(4, 1, 99),
            Err(ModifierValueError::UnsupportedMutation(ModifierValueType::CurrentShield))
        );
        assert_eq!(m.shield_value, 12.5);
        assert!(ModifierValueType::from_i32(8).is_err());
        assert!(ModifierValueType::from_i32(-1).is_err());
    }

    #[test]
    fn unsupported_modifier_value_types_return_error_without_mutating() {
        for value_type in [1, 3, 4, 5, 6, 7, 8, -1] {
            let mut m = VerifiedModifier { count: 4, current_life: 5, ..Default::default() };
            let before = (m.count, m.current_life, m.remove_requests.clone(), m.value_change_notifications.clone());
            let err = m.set_modifier_value(value_type, 1, 9).unwrap_err();
            assert!(matches!(err, ModifierValueError::UnsupportedValueType(_) | ModifierValueError::UnsupportedMutation(_)), "type {value_type}");
            assert_eq!((m.count, m.current_life, m.remove_requests.clone(), m.value_change_notifications.clone()), before);
        }
    }

    #[test]
    fn explicit_lifetime_shadow_matches_observed_add_and_set_minus_one() {
        // One of the real Add(1) before-states (2 -> 3); the 18 samples also
        // include before 1 -> 2 (8) and before 3 -> 4 (5).
        let add = shadow_explicit_lifetime_set(
            Some(2.0),
            1.0,
            2i32,
            Some(3.0),
            false,
        )
        .expect("normal-domain Add must be comparable");
        assert!(add.matched);
        assert!(add.value_matched && add.destroy_matched);
        assert_eq!((add.before_current_life, add.before_init_life_time), (2, 2));
        assert_eq!(add.operand, 1);
        assert_eq!((add.after_current_life, add.after_init_life_time), (3, 2));
        assert_eq!(add.modeled_after_life_time, Some(3.0));
        assert_eq!(add.modeled_value_change_notifications, vec![3]);
        assert!(add.modeled_remove_requests.is_empty());

        // The 10 real samples whose ModifyFunction was omitted (constructor
        // default Set): Set(-1) makes the native reference permanent.
        let permanent = shadow_explicit_lifetime_set(
            Some(2.0),
            -1.0,
            1i32,
            None,
            false,
        )
        .expect("normal-domain Set(-1) must be comparable");
        assert!(permanent.matched);
        assert!(permanent.value_matched && permanent.destroy_matched);
        assert_eq!((permanent.after_current_life, permanent.after_init_life_time), (-1, -1));
        assert_eq!(permanent.modeled_after_life_time, None);
        assert_eq!(permanent.modeled_value_change_notifications, vec![3]);
        assert!(permanent.modeled_remove_requests.is_empty());

        let mul = shadow_explicit_lifetime_set(
            Some(2.0),
            3.0,
            3i32,
            Some(6.0),
            false,
        )
        .expect("normal-domain Mul must be comparable");
        assert!(mul.matched);
        assert!(mul.value_matched && mul.destroy_matched);
        assert_eq!((mul.after_current_life, mul.after_init_life_time), (6, 2));
    }

    #[test]
    fn explicit_lifetime_shadow_reports_divergence_and_rejects_ambiguous_domains() {
        // Differential self-check: the reference predicts 3, not the legacy 2.
        let wrong_value = shadow_explicit_lifetime_set(
            Some(2.0),
            1.0,
            2i32,
            Some(2.0),
            false,
        )
        .expect("comparable domain");
        assert!(!wrong_value.matched);
        assert!(!wrong_value.value_matched);
        assert!(wrong_value.destroy_matched);
        assert_eq!(wrong_value.modeled_after_life_time, Some(3.0));

        // Add below zero updates current_life and requests removal reason 2;
        // legacy Some(-1) with destroy_requested=false must be flagged.
        let remove_mismatch = shadow_explicit_lifetime_set(
            Some(2.0),
            -3.0,
            2i32,
            Some(-1.0),
            false,
        )
        .expect("comparable domain");
        assert!(!remove_mismatch.matched);
        assert!(remove_mismatch.value_matched);
        assert!(!remove_mismatch.destroy_matched);
        assert_eq!(remove_mismatch.after_current_life, -1);
        assert_eq!(remove_mismatch.after_init_life_time, 2);
        assert_eq!(remove_mismatch.modeled_remove_requests, vec![2]);
        assert_eq!(remove_mismatch.modeled_value_change_notifications, vec![3]);

        // Set(0) agrees on the numeric post-state Some(0) but must expose the
        // missing legacy immediate Remove(2); notifications still fire.
        let set_zero = shadow_explicit_lifetime_set(Some(2.0), 0.0, 1i32, Some(0.0), false)
            .expect("Set(0) is in the comparable domain");
        assert!(set_zero.value_matched);
        assert!(!set_zero.destroy_matched);
        assert!(!set_zero.matched);
        assert_eq!(set_zero.modeled_after_life_time, Some(0.0));
        assert_eq!(set_zero.modeled_value_change_notifications, vec![3]);
        assert_eq!(set_zero.modeled_remove_requests, vec![2]);

        // Set(-2): legacy folds every negative Set into None, while the
        // reference stores -2 and requests removal; both comparisons fail.
        let set_minus_two =
            shadow_explicit_lifetime_set(Some(2.0), -2.0, 1i32, None, false)
                .expect("Set(-2) is in the comparable domain");
        assert!(!set_minus_two.value_matched);
        assert!(!set_minus_two.destroy_matched);
        assert!(!set_minus_two.matched);
        assert_eq!(set_minus_two.after_current_life, -2);
        assert_eq!(set_minus_two.after_init_life_time, 2);
        assert_eq!(set_minus_two.modeled_after_life_time, Some(-2.0));
        assert_eq!(set_minus_two.modeled_value_change_notifications, vec![3]);
        assert_eq!(set_minus_two.modeled_remove_requests, vec![2]);

        // No-op Set/Add produce no native notification or removal request.
        for (requested, op) in [(2.0, 1i32), (0.0, 2i32)] {
            let unchanged = shadow_explicit_lifetime_set(
                Some(2.0),
                requested,
                op,
                Some(2.0),
                false,
            )
            .expect("normal-domain no-op");
            assert!(unchanged.matched);
            assert!(unchanged.modeled_value_change_notifications.is_empty());
            assert!(unchanged.modeled_remove_requests.is_empty());
        }

        // None is overloaded legacy permanent/indefinite state; do not project.
        assert!(shadow_explicit_lifetime_set(None, 1.0, 2i32, Some(1.0), false).is_none());
        // Avoid aliasing Some(-1) with the native permanent sentinel init=-1.
        assert!(shadow_explicit_lifetime_set(Some(-1.0), 1.0, 2i32, Some(0.0), false).is_none());
        assert!(shadow_explicit_lifetime_set(Some(0.0), 1.0, 2i32, Some(1.0), false).is_none());
        // Fractional / out-of-domain values are not silently rounded for compare.
        assert!(shadow_explicit_lifetime_set(Some(2.5), 1.0, 2i32, Some(3.5), false).is_none());
        assert!(shadow_explicit_lifetime_set(Some(2.0), 1.5, 2i32, Some(3.5), false).is_none());
        assert!(shadow_explicit_lifetime_set(Some(2.0), crate::vm::verified_dynamic::FIXPOINT_ROUND_EXACT_MAX_ABS, 2i32, None, false).is_none());
        assert!(shadow_explicit_lifetime_set(Some(2.0), f64::NAN, 2i32, Some(2.0), false).is_none());
        // Both operands fit the FixPoint domain, but their i32 product would
        // wrap; exclude it from the conservative shadow domain.
        assert!(shadow_explicit_lifetime_set(Some(50_000.0), 50_000.0, 3i32, Some(2_500_000_000.0), false).is_none());
        let negative_mul = shadow_explicit_lifetime_set(Some(2.0), -1.0, 3i32, None, false).unwrap();
        assert_eq!(negative_mul.modeled_after_life_time, Some(-2.0));
        assert!(!negative_mul.matched, "legacy Mul falls into its Set branch and writes None for a negative value");
        assert!(shadow_explicit_lifetime_set(Some(1_000_000.0), 3_000.0, 3i32, Some(3_000_000_000.0), false).is_none());
        // Hotfix-sensitive / unknown operators are outside this shadow.
        for op in [0i32, 4, 5, 99] {
            assert!(shadow_explicit_lifetime_set(Some(2.0), 1.0, op, Some(3.0), false).is_none());
        }
    }
}
