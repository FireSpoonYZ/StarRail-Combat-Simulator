//! Normalization and earliest-divergence diffing for `InternalTrace` JSONL.
//!
//! The comparison is intentionally semantic rather than byte-for-byte:
//! runtime-local identifiers (`uid`), implementation site labels (`site`),
//! schema strings and sequence numbers are ignored. Records are aligned by
//! normalized index; the first differing field of the earliest differing
//! record is reported, followed by later differing records up to the caller's
//! limit. A truncated trace is never considered equal: callers must separately
//! check `dropped == 0` when capturing.

use std::collections::BTreeSet;

use serde_json::Value;

use crate::internal_trace::{
    InternalEventKind, InternalTraceRecord, INTERNAL_TRACE_SCHEMA,
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DiffOptions {
    /// Absolute tolerance for numeric event fields.
    pub float_tol: f64,
    /// Absolute tolerance for the record timestamp (`av`).
    pub av_tol: f64,
    /// Maximum number of record mismatches to retain for reporting.
    pub max_mismatches: usize,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            float_tol: 1e-9,
            av_tol: 1e-6,
            max_mismatches: 8,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NormalizedTraceRecord {
    pub av: f64,
    pub event: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TraceMismatch {
    /// Zero-based normalized record index.
    pub index: usize,
    pub left_seq: Option<u64>,
    pub right_seq: Option<u64>,
    pub left_av: Option<f64>,
    pub right_av: Option<f64>,
    pub kind: String,
    /// JSON-style field path, e.g. `$.event.output` or `$.av`.
    pub path: String,
    pub left: Option<Value>,
    pub right: Option<Value>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TraceDiffReport {
    pub left_total: usize,
    pub right_total: usize,
    /// Number of aligned record positions actually compared.
    pub compared: usize,
    /// Total differing positions (including extras beyond `max_mismatches`).
    pub mismatch_count: usize,
    /// Retained earliest mismatches, in index order, capped by `max_mismatches`.
    pub mismatches: Vec<TraceMismatch>,
}

impl TraceDiffReport {
    pub fn is_equal(&self) -> bool {
        self.mismatch_count == 0
    }

    pub fn first_mismatch(&self) -> Option<&TraceMismatch> {
        self.mismatches.first()
    }
}

/// Parse JSONL trace records, rejecting unsupported schema versions and
/// malformed lines with the source line number.
pub fn parse_trace_jsonl(input: &str) -> Result<Vec<InternalTraceRecord>, String> {
    let mut records = Vec::new();
    for (idx, raw) in input.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let record: InternalTraceRecord = serde_json::from_str(line)
            .map_err(|e| format!("trace line {}: invalid record: {e}", idx + 1))?;
        if record.schema != INTERNAL_TRACE_SCHEMA {
            return Err(format!(
                "trace line {}: unsupported schema {:?} (expected {:?})",
                idx + 1,
                record.schema,
                INTERNAL_TRACE_SCHEMA
            ));
        }
        records.push(record);
    }
    Ok(records)
}

/// Convert one event into its semantic JSON shape, dropping runtime-local
/// `uid` and implementation-specific `site` fields.
pub fn normalize_event(event: &InternalEventKind) -> Result<Value, String> {
    let mut value = serde_json::to_value(event)
        .map_err(|e| format!("normalize event serialization failed: {e}"))?;
    if let Value::Object(map) = &mut value {
        map.remove("uid");
        map.remove("site");
    }
    Ok(value)
}

pub fn normalize_trace(
    records: &[InternalTraceRecord],
) -> Result<Vec<NormalizedTraceRecord>, String> {
    records
        .iter()
        .map(|record| {
            Ok(NormalizedTraceRecord {
                av: record.av,
                event: normalize_event(&record.event)?,
            })
        })
        .collect()
}

fn value_repr(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn numbers_close(a: &Value, b: &Value, tol: f64) -> Option<bool> {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => {
            if x.is_finite() && y.is_finite() {
                Some((x - y).abs() <= tol.max(0.0))
            } else {
                Some(x == y)
            }
        }
        _ => None,
    }
}

#[derive(Debug, Clone)]
struct FieldDiff {
    path: String,
    left: Option<Value>,
    right: Option<Value>,
    reason: String,
}

fn first_field_difference(
    left: &Value,
    right: &Value,
    path: &str,
    tol: f64,
) -> Option<FieldDiff> {
    if let Some(close) = numbers_close(left, right, tol) {
        if close {
            return None;
        }
        return Some(FieldDiff {
            path: path.to_string(),
            left: Some(left.clone()),
            right: Some(right.clone()),
            reason: "numeric_mismatch".to_string(),
        });
    }
    match (left, right) {
        (Value::Object(lm), Value::Object(rm)) => {
            let keys: BTreeSet<&String> = lm.keys().chain(rm.keys()).collect();
            for key in keys {
                let child_path = format!("{path}.{key}");
                match (lm.get(key), rm.get(key)) {
                    (Some(lv), Some(rv)) => {
                        if let Some(diff) = first_field_difference(lv, rv, &child_path, tol) {
                            return Some(diff);
                        }
                    }
                    (Some(lv), None) => {
                        return Some(FieldDiff {
                            path: child_path,
                            left: Some(lv.clone()),
                            right: None,
                            reason: "missing_on_right".to_string(),
                        });
                    }
                    (None, Some(rv)) => {
                        return Some(FieldDiff {
                            path: child_path,
                            left: None,
                            right: Some(rv.clone()),
                            reason: "missing_on_left".to_string(),
                        });
                    }
                    (None, None) => unreachable!(),
                }
            }
            None
        }
        (Value::Array(la), Value::Array(ra)) => {
            if la.len() != ra.len() {
                return Some(FieldDiff {
                    path: path.to_string(),
                    left: Some(Value::from(la.len())),
                    right: Some(Value::from(ra.len())),
                    reason: "array_length_mismatch".to_string(),
                });
            }
            for (i, (lv, rv)) in la.iter().zip(ra.iter()).enumerate() {
                let child_path = format!("{path}[{i}]");
                if let Some(diff) = first_field_difference(lv, rv, &child_path, tol) {
                    return Some(diff);
                }
            }
            None
        }
        _ if left == right => None,
        _ => Some(FieldDiff {
            path: path.to_string(),
            left: Some(left.clone()),
            right: Some(right.clone()),
            reason: if std::mem::discriminant(left) == std::mem::discriminant(right) {
                "value_mismatch".to_string()
            } else {
                "type_mismatch".to_string()
            },
        }),
    }
}

fn kind_of(event: &Value) -> String {
    event
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("<missing-kind>")
        .to_string()
}

fn diff_one_record(
    index: usize,
    left: &NormalizedTraceRecord,
    right: &NormalizedTraceRecord,
    left_seq: u64,
    right_seq: u64,
    opts: &DiffOptions,
) -> Option<TraceMismatch> {
    if let Some(field) = first_field_difference(
        &left.event,
        &right.event,
        "$.event",
        opts.float_tol,
    ) {
        return Some(TraceMismatch {
            index,
            left_seq: Some(left_seq),
            right_seq: Some(right_seq),
            left_av: Some(left.av),
            right_av: Some(right.av),
            kind: kind_of(&left.event),
            path: field.path,
            left: field.left,
            right: field.right,
            reason: field.reason,
        });
    }
    if !(left.av - right.av).abs().le(&opts.av_tol.max(0.0)) {
        return Some(TraceMismatch {
            index,
            left_seq: Some(left_seq),
            right_seq: Some(right_seq),
            left_av: Some(left.av),
            right_av: Some(right.av),
            kind: kind_of(&left.event),
            path: "$.av".to_string(),
            left: serde_json::to_value(left.av).ok(),
            right: serde_json::to_value(right.av).ok(),
            reason: "av_mismatch".to_string(),
        });
    }
    None
}

/// Compare two traces by normalized record index. `site` and `uid` are ignored,
/// numeric fields use `float_tol`, and `av` uses `av_tol`. Returns the earliest
/// differing field of every mismatching record up to `max_mismatches`.
pub fn diff_traces(
    left: &[InternalTraceRecord],
    right: &[InternalTraceRecord],
    opts: &DiffOptions,
) -> Result<TraceDiffReport, String> {
    let ln = normalize_trace(left)?;
    let rn = normalize_trace(right)?;
    let compared = ln.len().min(rn.len());
    let mut mismatches = Vec::new();
    let mut mismatch_count = 0usize;

    for i in 0..compared {
        if let Some(m) = diff_one_record(
            i,
            &ln[i],
            &rn[i],
            left[i].seq,
            right[i].seq,
            opts,
        ) {
            mismatch_count += 1;
            if mismatches.len() < opts.max_mismatches {
                mismatches.push(m);
            }
        }
    }
    for i in compared..ln.len().max(rn.len()) {
        mismatch_count += 1;
        if mismatches.len() >= opts.max_mismatches {
            continue;
        }
        let (left_rec, right_rec) = (ln.get(i), rn.get(i));
        let kind = left_rec
            .map(|r| kind_of(&r.event))
            .or_else(|| right_rec.map(|r| kind_of(&r.event)))
            .unwrap_or_default();
        mismatches.push(TraceMismatch {
            index: i,
            left_seq: left.get(i).map(|r| r.seq),
            right_seq: right.get(i).map(|r| r.seq),
            left_av: left_rec.map(|r| r.av),
            right_av: right_rec.map(|r| r.av),
            kind,
            path: "$.record".to_string(),
            left: left_rec.map(|r| r.event.clone()),
            right: right_rec.map(|r| r.event.clone()),
            reason: if left_rec.is_some() {
                "missing_on_right".to_string()
            } else {
                "missing_on_left".to_string()
            },
        });
    }

    Ok(TraceDiffReport {
        left_total: left.len(),
        right_total: right.len(),
        compared,
        mismatch_count,
        mismatches,
    })
}

pub fn diff_trace_jsonl(
    left: &str,
    right: &str,
    opts: &DiffOptions,
) -> Result<TraceDiffReport, String> {
    let l = parse_trace_jsonl(left)?;
    let r = parse_trace_jsonl(right)?;
    diff_traces(&l, &r, opts)
}

/// Format one mismatch for CLI/human diagnostics. Values use compact JSON so
/// strings and numbers remain unambiguous.
pub fn format_mismatch(m: &TraceMismatch) -> String {
    let show = |v: &Option<Value>| match v {
        Some(x) => value_repr(x),
        None => "<missing>".to_string(),
    };
    format!(
        "index={} left_seq={:?} right_seq={:?} kind={} path={} reason={} left={} right={}",
        m.index,
        m.left_seq,
        m.right_seq,
        m.kind,
        m.path,
        m.reason,
        show(&m.left),
        show(&m.right)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal_trace::InternalEventKind;

    fn record(seq: u64, av: f64, event: InternalEventKind) -> InternalTraceRecord {
        InternalTraceRecord {
            schema: INTERNAL_TRACE_SCHEMA.to_string(),
            seq,
            av,
            event,
        }
    }

    fn adsorption(output: f64, site: &str) -> InternalEventKind {
        InternalEventKind::Adsorption {
            site: site.to_string(),
            entity: Some("Owner".to_string()),
            key: Some("_Trace".to_string()),
            key_hash: Some(42),
            input: 1.236,
            threshold: 0.004,
            fractional_digits: 2,
            snapped: 1.24,
            rounding: Some("Floor".to_string()),
            output,
        }
    }

    #[test]
    fn normalizer_ignores_local_site_uid_and_reports_semantic_difference() {
        let local = InternalEventKind::PropertyWrite {
            site: "RPG.GameCore.StackProperty".to_string(),
            owner: Some("Owner".to_string()),
            modifier: "M_Test".to_string(),
            uid: 7,
            property: "SpeedDelta".to_string(),
            requested: 4.0,
            is_refresh: false,
            is_convert: false,
            before: None,
            after: Some(4.0),
        };
        let mut remote = local.clone();
        if let InternalEventKind::PropertyWrite { site, uid, .. } = &mut remote {
            *site = "official.probe.property_write".to_string();
            *uid = 999;
        }
        let a = normalize_event(&local).unwrap();
        let b = normalize_event(&remote).unwrap();
        assert_eq!(a, b);
        assert!(a.get("site").is_none());
        assert!(a.get("uid").is_none());

        let mut c = a.clone();
        c["after"] = serde_json::json!(4.5);
        let diff = first_field_difference(&a, &c, "$.event", 1e-9).unwrap();
        assert_eq!(diff.path, "$.event.after");
        assert_eq!(diff.reason, "numeric_mismatch");
    }

    #[test]
    fn earliest_divergence_is_first_differing_field_of_first_differing_record() {
        let left = vec![
            record(10, 1.0, adsorption(1.0, "left.site")),
            record(11, 2.0, adsorption(2.5, "left.site")),
            record(12, 3.0, adsorption(3.0, "left.site")),
        ];
        let right = vec![
            record(20, 1.0, adsorption(1.0, "right.site")),
            record(21, 2.0, adsorption(2.75, "right.site")),
            record(22, 3.0, adsorption(3.0, "right.site")),
        ];
        let report = diff_traces(&left, &right, &DiffOptions::default()).unwrap();
        assert!(!report.is_equal());
        assert_eq!(report.mismatch_count, 1);
        assert_eq!(report.mismatches.len(), 1);
        let first = report.first_mismatch().unwrap();
        assert_eq!(first.index, 1);
        assert_eq!(first.left_seq, Some(11));
        assert_eq!(first.right_seq, Some(21));
        assert_eq!(first.kind, "adsorption");
        assert_eq!(first.path, "$.event.output");
        assert_eq!(first.reason, "numeric_mismatch");
    }

    #[test]
    fn float_tolerance_and_av_tolerance_are_applied_separately() {
        let left = vec![record(0, 10.0, adsorption(1.24, "a"))];
        let within = vec![record(0, 10.0000005, adsorption(1.24 + 1e-11, "b"))];
        let opts = DiffOptions {
            float_tol: 1e-9,
            av_tol: 1e-6,
            max_mismatches: 8,
        };
        assert!(diff_traces(&left, &within, &opts).unwrap().is_equal());

        let bad_value = vec![record(0, 10.0, adsorption(1.24 + 1e-8, "b"))];
        let r = diff_traces(&left, &bad_value, &opts).unwrap();
        assert_eq!(r.mismatches[0].path, "$.event.output");
        assert_eq!(r.mismatches[0].reason, "numeric_mismatch");

        let bad_av = vec![record(0, 10.00001, adsorption(1.24, "b"))];
        let r = diff_traces(&left, &bad_av, &opts).unwrap();
        assert_eq!(r.mismatches[0].path, "$.av");
        assert_eq!(r.mismatches[0].reason, "av_mismatch");
    }

    #[test]
    fn missing_or_extra_records_are_differences_and_retention_is_capped() {
        let a = vec![
            record(0, 0.0, adsorption(1.0, "a")),
            record(1, 1.0, adsorption(2.0, "a")),
            record(2, 2.0, adsorption(3.0, "a")),
        ];
        let b = vec![
            record(0, 0.0, adsorption(1.0, "b")),
            record(1, 1.0, adsorption(2.5, "b")),
        ];
        let opts = DiffOptions {
            max_mismatches: 1,
            ..DiffOptions::default()
        };
        let r = diff_traces(&a, &b, &opts).unwrap();
        assert_eq!(r.compared, 2);
        assert_eq!(r.mismatch_count, 2);
        assert_eq!(r.mismatches.len(), 1);
        assert_eq!(r.mismatches[0].index, 1);
        assert_eq!(r.mismatches[0].path, "$.event.output");

        let tail = diff_traces(&a, &a[..2], &DiffOptions::default()).unwrap();
        assert_eq!(tail.mismatch_count, 1);
        assert_eq!(tail.mismatches[0].index, 2);
        assert_eq!(tail.mismatches[0].path, "$.record");
        assert_eq!(tail.mismatches[0].reason, "missing_on_right");
        assert_eq!(tail.mismatches[0].left_seq, Some(2));
        assert_eq!(tail.mismatches[0].right_seq, None);
    }

    #[test]
    fn jsonl_parser_rejects_bad_lines_and_schema_versions() {
        let good = serde_json::to_string(&record(0, 1.0, adsorption(1.0, "a"))).unwrap();
        assert_eq!(parse_trace_jsonl(&format!("{good}\n")).unwrap().len(), 1);
        let err = parse_trace_jsonl("{not-json").unwrap_err();
        assert!(err.contains("line 1"), "{err}");
        let mut bad = record(0, 1.0, adsorption(1.0, "a"));
        bad.schema = "other.v9".to_string();
        let err = parse_trace_jsonl(&serde_json::to_string(&bad).unwrap()).unwrap_err();
        assert!(err.contains("unsupported schema"), "{err}");
    }
}
