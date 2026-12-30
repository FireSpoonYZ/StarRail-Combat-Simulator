//! Optional structured internal-state trace for differential verification
//! against the official engine.
//!
//! This is deliberately separate from `diag.trace_enabled`: the legacy
//! diagnostic buffers are for human-readable reconciliation debugging, while
//! these events describe state transitions that a runtime probe can normalize
//! and compare. Tracing is disabled by default and every emitter is guarded by
//! `is_enabled()` / `record()` (the latter returns immediately when disabled).
//!
//! The legacy simulator is still the source of most emitted events. Recording
//! an event does NOT mean its semantics are verified; it only makes the
//! existing behaviour observable for local-vs-official comparison.

use std::cell::RefCell;

use serde::{Deserialize, Serialize};

/// Stable identifier for the JSONL record format. Increment only on an
/// incompatible field/layout change.
pub const INTERNAL_TRACE_SCHEMA: &str = "dsh.hsr.internal_trace.v1";

/// Default ring capacity when a caller enables tracing without specifying one.
pub const DEFAULT_INTERNAL_TRACE_CAPACITY: usize = 4096;

/// One ordered internal state transition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InternalTraceRecord {
    pub schema: String,
    pub seq: u64,
    pub av: f64,
    pub event: InternalEventKind,
}

/// Structured events emitted by the Rust kernel today.
///
/// `#[serde(tag = "kind")]` keeps each JSONL line self-describing and easy to
/// normalize across runtimes. Fields intentionally record both inputs and
/// outputs so a mismatch can be localized to evaluation vs. writeback.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InternalEventKind {
    /// A call to the generic PropertyAdsorption formula, including any
    /// post-adsorption rounding performed by the task.
    Adsorption {
        /// Kernel call site, e.g. `task.SetDynamicValueByAdsorption`.
        site: String,
        /// Context owner/entity, when the call site has one.
        entity: Option<String>,
        /// Dynamic-key name when the subject is a dynamic value.
        key: Option<String>,
        /// Dynamic-key .NET hash when the subject is a dynamic value.
        key_hash: Option<i32>,
        /// Value before adsorption.
        input: f64,
        threshold: f64,
        fractional_digits: i32,
        /// Direct output of `property_adsorption`, before task rounding.
        snapped: f64,
        /// `Floor` / `Ceil` / `Round` when a task requested one.
        rounding: Option<String>,
        /// Final value handed to the write path.
        output: f64,
    },

    /// Final read of a BreakEffect / Elation family stat under the unified raw
    /// ledger: `base_value` + `StatusManager` + raw `vm_flat` are summed first,
    /// and official plain adsorption is applied once to produce `final_value`
    /// (skipped on `exclude_transfers` `*Base` reads).
    EffectiveStat {
        site: String,
        owner: String,
        stat_type: String,
        exclude_transfers: bool,
        category: Option<String>,
        base_value: f64,
        vm_flat: f64,
        vm_percent: f64,
        final_value: f64,
    },

    /// A runtime write to a target/entity/modifier dynamic value.
    DynamicWrite {
        site: String,
        scope: String,
        entity: Option<String>,
        modifier_uid: Option<u64>,
        key_hash: i32,
        /// Whether the destination already held a value before this write.
        had_previous: bool,
        /// Previous value, or 0.0 when `had_previous` is false.
        before: f64,
        requested: f64,
        after: f64,
    },

    /// Context-local dynamic value restored/removed when a task/template scope
    /// exits. `restored=None` means the key was removed. This is lifecycle
    /// cleanup and is intentionally distinct from forward `DynamicWrite`.
    DynamicContextRestore {
        site: String,
        key_hash: i32,
        before: Option<f64>,
        restored: Option<f64>,
    },

    /// A `StackProperty` / `ModifyProperty` write into a modifier's legacy
    /// aggregated property map. `before`/`after` are that map's slot values.
    PropertyWrite {
        site: String,
        owner: Option<String>,
        modifier: String,
        uid: u64,
        property: String,
        requested: f64,
        is_refresh: bool,
        is_convert: bool,
        before: Option<f64>,
        after: Option<f64>,
    },

    /// Shadow evaluation of the official write/recompute-time property
    /// adsorption catalog. This is observation only: the legacy property map
    /// still stores the unmodified `PropertyWrite.after` value until migration
    /// is explicitly switched on.
    PropertyAdsorptionShadow {
        site: String,
        owner: Option<String>,
        modifier: String,
        uid: u64,
        /// Official property whose adsorption config is applied (the plain
        /// final property, e.g. `BreakDamageAddedRatio`).
        property: String,
        /// Property actually written by the legacy engine, which may be its
        /// Base/Convert source (e.g. `BreakDamageAddedRatioConvert`).
        source_property: String,
        /// Base source value when the official Base+Convert refresh is modeled.
        base_value: Option<f64>,
        /// Convert source value when the official Base+Convert refresh is modeled.
        convert_value: Option<f64>,
        /// Input to the official final-property adsorption: for a direct
        /// catalog write this is `PropertyWrite.after`; for a Base/Convert
        /// trigger it is the modeled `Base + Convert` sum.
        input: f64,
        threshold: f64,
        fractional_digits: i32,
        /// Official-catalog preview result; `None` when `error` is set.
        output: Option<f64>,
        /// Explicit domain error (e.g. NaN/Inf) rather than silent fallback.
        error: Option<String>,
    },

    /// Legacy simulator's OnStack boundary around its OnStack event dispatch.
    /// The old engine does not yet use the verified native state machine, so
    /// this event is observational only.
    ModifierOnStack {
        site: String,
        owner: String,
        modifier: String,
        uid: u64,
        is_new: bool,
        replaced_existing: bool,
        before_layer: i32,
        after_layer: i32,
        before_life_time: Option<f64>,
        after_life_time: Option<f64>,
    },

    /// Trace-only comparison of the verified OnStack layer-add/clamp rule
    /// against the legacy add_modifier layer update. Only the explicitly
    /// guarded fixed-positive LayerAddWhenStack subset is emitted.
    ModifierOnStackShadow {
        site: String,
        owner: String,
        modifier: String,
        uid: u64,
        before_layer: i32,
        legacy_after_layer: i32,
        modeled_after_layer: i32,
        base_max_layer: i32,
        layer_add_when_stack: i32,
        matched: bool,
    },

    /// A read through the predicate/world modifier-value accessors.
    ModifierValueGet {
        site: String,
        owner: Option<String>,
        modifier: Option<String>,
        uid: Option<u64>,
        value_type: String,
        value: f64,
    },

    /// The legacy JSON `SetModifierValue` task applying a mutation to one
    /// modifier instance. A task touching several instances emits one record
    /// per uid, in mutation order.
    ModifierValueSet {
        site: String,
        owner: String,
        modifier: String,
        uid: u64,
        value_type: String,
        modify_function: String,
        requested: f64,
        before_layer: i32,
        after_layer: i32,
        before_life_time: Option<f64>,
        after_life_time: Option<f64>,
        destroy_requested: bool,
        /// Whether each config field was explicitly present in the legacy task
        /// JSON map before legacy defaults were applied.
        config_value_type_present: bool,
        config_modify_function_present: bool,
        config_value_present: bool,
        /// Reference values inferred from r6/r7 native Config constructors for
        /// fields omitted from JSON. Trace-only; does not alter legacy writes.
        reference_default_value_type: String,
        reference_default_modify_function: String,
        reference_default_value: f64,
    },

    /// Trace-only shadow audit of an explicitly configured LifeTime mutation.
    /// The legacy `life_time: Option<f64>` state is left untouched; the modeled
    /// fields are a fresh `VerifiedModifier` prediction for the non-hotfix
    /// reference baseline. Only the guarded exact-integer subset is emitted.
    ModifierValueSetLifetimeShadow {
        site: String,
        owner: String,
        modifier: String,
        uid: u64,
        modify_function: String,
        modify_function_present: bool,
        requested: f64,
        before_life_time: Option<f64>,
        legacy_after_life_time: Option<f64>,
        legacy_destroy_requested: bool,
        modeled_before_current_life: i32,
        modeled_before_init_life_time: i32,
        modeled_operand: i32,
        modeled_after_current_life: i32,
        modeled_after_init_life_time: i32,
        modeled_after_life_time: Option<f64>,
        modeled_value_change_notifications: Vec<i32>,
        modeled_remove_requests: Vec<i32>,
        value_matched: bool,
        destroy_matched: bool,
        matched: bool,
    },

    /// An event with at least one registered listener entering the legacy
    /// dispatcher. `numeric_id` stays `None` until the id mapping is verified;
    /// numeric dispatch (including 0x375) is not yet modeled by the kernel.
    EventDispatch {
        site: String,
        event_name: String,
        numeric_id: Option<u32>,
        owner: Option<String>,
        exclude_uid: Option<u64>,
    },
}

/// Build a `DynamicWrite` event. `previous` preserves the distinction between
/// an absent slot (before=0.0, had_previous=false) and an existing zero.
#[allow(clippy::too_many_arguments)]
pub fn dynamic_write_event(
    site: &str,
    scope: &str,
    entity: Option<String>,
    modifier_uid: Option<u64>,
    key_hash: i32,
    previous: Option<f64>,
    requested: f64,
    after: f64,
) -> InternalEventKind {
    InternalEventKind::DynamicWrite {
        site: site.to_string(),
        scope: scope.to_string(),
        entity,
        modifier_uid,
        key_hash,
        had_previous: previous.is_some(),
        before: previous.unwrap_or(0.0),
        requested,
        after,
    }
}

/// Build a shadow `PropertyAdsorptionShadow` event. Two official static paths
/// are modeled:
/// 1. the written property itself is an exact catalog key (plain final value);
/// 2. the written property is Base/Convert for Break/Elation, whose change
///    refreshes `final = Base + Convert` and adsorbs the final plain property.
/// Returns `None` for unlisted properties or no actual value. Performs no
/// mutation and is only called on trace-enabled paths.
pub fn preview_property_adsorption(
    site: &str,
    owner: Option<String>,
    modifier: &str,
    uid: u64,
    source_property: &str,
    after: Option<f64>,
    base_value: Option<f64>,
    convert_value: Option<f64>,
) -> Option<InternalEventKind> {
    use crate::vm::verified_dynamic::{
        official_base_convert_link, official_property_adsorption,
        official_property_adsorption_spec,
    };
    let after = after?;
    let (property, spec, input, base_value, convert_value) =
        if let Some(spec) = official_property_adsorption_spec(source_property) {
            (source_property.to_string(), spec, after, None, None)
        } else {
            let link = official_base_convert_link(source_property)?;
            let spec = official_property_adsorption_spec(link.final_property)?;
            // Missing legacy slot means no contribution yet (initial zero).
            let base = base_value.unwrap_or(0.0);
            let convert = convert_value.unwrap_or(0.0);
            (
                link.final_property.to_string(),
                spec,
                base + convert,
                Some(base),
                Some(convert),
            )
        };
    let (output, error) = match official_property_adsorption(&property, input)? {
        Ok(value) => (Some(value), None),
        Err(e) => (None, Some(format!("{e:?}"))),
    };
    Some(InternalEventKind::PropertyAdsorptionShadow {
        site: site.to_string(),
        owner,
        modifier: modifier.to_string(),
        uid,
        property,
        source_property: source_property.to_string(),
        base_value,
        convert_value,
        input,
        threshold: spec.threshold,
        fractional_digits: spec.fractional_digits,
        output,
        error,
    })
}

#[derive(Debug, Clone)]
struct TraceState {
    enabled: bool,
    capacity: usize,
    next_seq: u64,
    records: Vec<InternalTraceRecord>,
    dropped: u64,
}

impl Default for TraceState {
    fn default() -> Self {
        Self {
            enabled: false,
            capacity: DEFAULT_INTERNAL_TRACE_CAPACITY,
            next_seq: 0,
            records: Vec::new(),
            dropped: 0,
        }
    }
}

/// Optional trace buffer stored on `BattleWorld`.
///
/// Interior mutability lets read-only predicate accessors emit a
/// `ModifierValueGet` without changing the kernel's `&self` read APIs. Cloning
/// a `BattleWorld` snapshots the current records into an independent buffer.
#[derive(Debug, Clone, Default)]
pub struct InternalTrace {
    state: RefCell<TraceState>,
}

impl InternalTrace {
    /// Enable tracing, resetting any previous records and drop count.
    /// A zero capacity is treated as one record so callers cannot silently
    /// produce a trace that drops every event.
    pub fn enable(&self, capacity: usize) {
        let mut state = self.state.borrow_mut();
        state.enabled = true;
        state.capacity = capacity.max(1);
        state.next_seq = 0;
        state.records.clear();
        state.dropped = 0;
    }

    /// Disable future recording while retaining already captured records.
    pub fn disable(&self) {
        self.state.borrow_mut().enabled = false;
    }

    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.state.borrow().enabled
    }

    pub fn clear(&self) {
        let mut state = self.state.borrow_mut();
        state.next_seq = 0;
        state.records.clear();
        state.dropped = 0;
    }

    #[inline]
    pub fn record(&self, av: f64, event: InternalEventKind) {
        let mut state = self.state.borrow_mut();
        if !state.enabled {
            return;
        }
        if state.records.len() >= state.capacity {
            state.dropped = state.dropped.saturating_add(1);
            return;
        }
        let seq = state.next_seq;
        state.next_seq = state.next_seq.saturating_add(1);
        state.records.push(InternalTraceRecord {
            schema: INTERNAL_TRACE_SCHEMA.to_string(),
            seq,
            av,
            event,
        });
    }

    pub fn capacity(&self) -> usize {
        self.state.borrow().capacity
    }

    /// Number of records dropped because the capacity was reached.
    pub fn dropped(&self) -> u64 {
        self.state.borrow().dropped
    }

    pub fn len(&self) -> usize {
        self.state.borrow().records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.state.borrow().records.is_empty()
    }

    pub fn records(&self) -> Vec<InternalTraceRecord> {
        self.state.borrow().records.clone()
    }

    /// Serialize captured records as JSON Lines (one object per line, trailing
    /// newline only when non-empty). Fails explicitly instead of silently
    /// dropping a record if a field cannot be represented.
    pub fn to_jsonl(&self) -> Result<String, String> {
        let state = self.state.borrow();
        let mut out = String::new();
        for record in &state.records {
            let line = serde_json::to_string(record)
                .map_err(|e| format!("internal_trace serialization failed: {e}"))?;
            out.push_str(&line);
            out.push('\n');
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_adsorption() -> InternalEventKind {
        InternalEventKind::Adsorption {
            site: "task.SetDynamicValueByAdsorption".to_string(),
            entity: Some("Owner".to_string()),
            key: Some("_tmpTeamAddSP".to_string()),
            key_hash: Some(123),
            input: 2.99996,
            threshold: 0.0001,
            fractional_digits: 0,
            snapped: 3.0,
            rounding: None,
            output: 3.0,
        }
    }

    #[test]
    fn trace_is_disabled_by_default_and_drops_nothing_when_off() {
        let trace = InternalTrace::default();
        assert!(!trace.is_enabled());
        trace.record(1.0, sample_adsorption());
        assert!(trace.is_empty());
        assert_eq!(trace.dropped(), 0);
        assert_eq!(trace.to_jsonl().unwrap(), "");
    }

    #[test]
    fn trace_capacity_keeps_first_records_and_counts_drops() {
        let trace = InternalTrace::default();
        trace.enable(2);
        for i in 0..3 {
            trace.record(i as f64, sample_adsorption());
        }
        let records = trace.records();
        assert_eq!(records.len(), 2);
        assert_eq!(records.iter().map(|r| r.seq).collect::<Vec<_>>(), vec![0, 1]);
        assert_eq!(trace.dropped(), 1);
    }

    #[test]
    fn jsonl_roundtrips_versioned_tagged_events_with_exact_bits() {
        let trace = InternalTrace::default();
        trace.enable(8);
        trace.record(48.5, sample_adsorption());
        trace.record(
            49.0,
            InternalEventKind::ModifierValueSet {
                site: "task.SetModifierValue".to_string(),
                owner: "Owner".to_string(),
                modifier: "M_Test".to_string(),
                uid: 7,
                value_type: "Layer".to_string(),
                modify_function: "Add".to_string(),
                requested: -1.0,
                before_layer: 3,
                after_layer: 2,
                before_life_time: Some(5.0),
                after_life_time: Some(5.0),
                destroy_requested: false,
                config_value_type_present: true,
                config_modify_function_present: true,
                config_value_present: true,
                reference_default_value_type: "Layer".to_string(),
                reference_default_modify_function: "Add".to_string(),
                reference_default_value: -1.0,
            },
        );
        let jsonl = trace.to_jsonl().unwrap();
        let lines: Vec<&str> = jsonl.lines().collect();
        assert_eq!(lines.len(), 2);
        let first: InternalTraceRecord = serde_json::from_str(lines[0]).unwrap();
        let second: InternalTraceRecord = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(first.schema, INTERNAL_TRACE_SCHEMA);
        assert_eq!(first.seq, 0);
        assert_eq!(first.av, 48.5);
        assert_eq!(first.event, sample_adsorption());
        assert_eq!(second.seq, 1);
        assert_eq!(
            second.event,
            InternalEventKind::ModifierValueSet {
                site: "task.SetModifierValue".to_string(),
                owner: "Owner".to_string(),
                modifier: "M_Test".to_string(),
                uid: 7,
                value_type: "Layer".to_string(),
                modify_function: "Add".to_string(),
                requested: -1.0,
                before_layer: 3,
                after_layer: 2,
                before_life_time: Some(5.0),
                after_life_time: Some(5.0),
                destroy_requested: false,
                config_value_type_present: true,
                config_modify_function_present: true,
                config_value_present: true,
                reference_default_value_type: "Layer".to_string(),
                reference_default_modify_function: "Add".to_string(),
                reference_default_value: -1.0,
            }
        );
        // Internally tagged payload is present in the serialized form.
        assert!(lines[0].contains("\"kind\":\"adsorption\""));
        assert!(lines[1].contains("\"kind\":\"modifier_value_set\""));
    }

    #[test]
    fn disable_keeps_records_clear_resets_sequence_and_enable_resets_old_trace() {
        let trace = InternalTrace::default();
        trace.enable(4);
        trace.record(1.0, sample_adsorption());
        trace.disable();
        assert_eq!(trace.len(), 1);
        trace.record(2.0, sample_adsorption());
        assert_eq!(trace.len(), 1);
        trace.enable(0);
        assert!(trace.is_empty());
        assert_eq!(trace.capacity(), 1);
        trace.record(3.0, sample_adsorption());
        assert_eq!(trace.records()[0].seq, 0);
        trace.clear();
        assert!(trace.is_empty());
    }
}
