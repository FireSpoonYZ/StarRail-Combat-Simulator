//! Repeatable random-branch coverage audit on the native Rust kernel track.
//!
//! Runs the same `(BattleInput, steps, seed, EntryControls)` twice:
//! 1. Uncontrolled baseline (`Session::from_prepared_with_controls`).
//! 2. Pre-entry all-kinds-paused (`Session::from_prepared_before_entry`) releasing every
//!    `Boundary::Chance` naturally via `resolve_random(&id, None)`.
//!
//! Separates bounded static reachability hints from dynamic execution, and deterministic
//! no-draw hits (`0/1` chance or `expected_crit`) from missed draws.

use super::session::{Boundary, Control, ControlChange, EntryControls, Event, Gap, Session, Step};
use super::{BattleInput, PreparedBattle};
use crate::simulator::strict::{Anchor, Reject};
use crate::simulator::TurnEventRecord;
use crate::stage::enemy_ai::EnemyAISpec;
use crate::stage::modes::{ModeScore, NativeOutcome};
use crate::vm::random::{
    ContinuousSample, RandomCandidate, RandomEvent, RandomId, RandomKind, RandomPoint,
    RandomSource, UnresolvedTarget, ZeroCrit,
};
use hsr_data::ability_index::visit_tasks;
use hsr_data::GameDataLoader;
use rustc_hash::FxHashSet;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};

pub const AUDIT_SCHEMA_VERSION: u32 = 1;

pub const ALL_RANDOM_KINDS: [RandomKind; 10] = [
    RandomKind::Crit,
    RandomKind::ByRandomChance,
    RandomKind::ModifierChance,
    RandomKind::RandomConfig,
    RandomKind::Retarget,
    RandomKind::Bounce,
    RandomKind::TargetShuffle,
    RandomKind::EnemyTarget,
    RandomKind::SetDynamicValueByRandom,
    RandomKind::RandomSelectInTargetList,
];

pub fn random_kind_name(kind: RandomKind) -> &'static str {
    match kind {
        RandomKind::Crit => "Crit",
        RandomKind::ByRandomChance => "ByRandomChance",
        RandomKind::ModifierChance => "ModifierChance",
        RandomKind::RandomConfig => "RandomConfig",
        RandomKind::Retarget => "Retarget",
        RandomKind::Bounce => "Bounce",
        RandomKind::TargetShuffle => "TargetShuffle",
        RandomKind::EnemyTarget => "EnemyTarget",
        RandomKind::SetDynamicValueByRandom => "SetDynamicValueByRandom",
        RandomKind::RandomSelectInTargetList => "RandomSelectInTargetList",
    }
}

/// Maps each `RandomKind` to the `Session` pause switch that governs it.
pub fn pause_control_kind(kind: RandomKind) -> Option<RandomKind> {
    Some(match kind {
        RandomKind::Crit => RandomKind::Crit,
        RandomKind::ByRandomChance => RandomKind::ByRandomChance,
        RandomKind::ModifierChance => RandomKind::ModifierChance,
        RandomKind::RandomConfig | RandomKind::SetDynamicValueByRandom => RandomKind::RandomConfig,
        RandomKind::Retarget
        | RandomKind::TargetShuffle
        | RandomKind::RandomSelectInTargetList => RandomKind::Retarget,
        RandomKind::Bounce => RandomKind::Bounce,
        RandomKind::EnemyTarget => RandomKind::EnemyTarget,
    })
}

/// Enable every pause toggle supported by `Session`.
pub fn enable_all_pauses(session: &mut Session<'_>) -> Result<(), (RandomKind, String)> {
    session.pause_bounces(true).map_err(|e| (RandomKind::Bounce, e))?;
    session.pause_crits(true).map_err(|e| (RandomKind::Crit, e))?;
    session.pause_random_configs(true).map_err(|e| (RandomKind::RandomConfig, e))?;
    session.pause_random_chances(true).map_err(|e| (RandomKind::ByRandomChance, e))?;
    session.pause_enemy_targets(true).map_err(|e| (RandomKind::EnemyTarget, e))?;
    session.pause_modifier_chances(true).map_err(|e| (RandomKind::ModifierChance, e))?;
    session.pause_retargets(true).map_err(|e| (RandomKind::Retarget, e))?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BranchAuditOptions {
    pub entry_controls: EntryControls,
    pub include_static: bool,
    pub check_fork_immutability: bool,
}

impl Default for BranchAuditOptions {
    fn default() -> Self {
        Self {
            entry_controls: EntryControls::default(),
            include_static: true,
            check_fork_immutability: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuditVerdict {
    Clean,
    CleanWithBaselineGap,
    Regression,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum DrawPhase {
    Entry,
    WaveTransition,
    Auto,
    PlayerAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IssueCategory {
    UncaughtDraw,
    UnsupportedKind,
    UnsupportedPause,
    CandidateError,
    PausedFailed,
    BaselineGap,
    ResumeDivergence,
    ImmutabilityViolation,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutcomeLabel {
    Victory,
    EarlyVictory,
    Defeat,
    WrongAnchor,
    Illegal,
    Exhausted,
    Truncated,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskPosition {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ability: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wave: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub av: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
}

impl TaskPosition {
    fn from_id(id: &RandomId) -> Self {
        Self {
            ability: Some(id.ability.clone()),
            path: id.path.clone(),
            wave: Some(id.wave),
            turn: Some(id.turn),
            actor: Some(id.actor.clone()),
            ..Default::default()
        }
    }

    fn from_event(ev: &Event, id: Option<&RandomId>) -> Self {
        Self {
            ability: id.map(|r| r.ability.clone()),
            path: id.map(|r| r.path.clone()).unwrap_or_default(),
            wave: Some(ev.wave),
            turn: Some(ev.turn),
            action: Some(ev.action),
            av: Some(ev.av),
            actor: id.map(|r| r.actor.clone()).or_else(|| ev.actor.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditIssue {
    pub category: IssueCategory,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub random_id: Option<RandomId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<DrawPhase>,
    pub position: TaskPosition,
    pub after_steps: usize,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KindCoverage {
    pub kind: RandomKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pause_control: Option<RandomKind>,
    pub natural: usize,
    pub policy: usize,
    pub single_outcome: usize,
    pub continuous: usize,
    pub paused: usize,
    pub uncaught: usize,
    pub issues: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_issue_cursor: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhaseCoverage {
    pub phase: DrawPhase,
    pub natural: usize,
    pub policy: usize,
    pub paused: usize,
    pub uncaught: usize,
    pub issues: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GapSummary {
    pub source: String,
    pub detail: String,
    pub after_steps: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub random_cursor: Option<u64>,
    pub position: TaskPosition,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_random: Option<RandomPoint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unresolved_target: Option<UnresolvedTarget>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub data_sources: BTreeMap<String, String>,
}

impl GapSummary {
    fn from_gap(gap: &Gap<'_>) -> Self {
        let id = gap
            .pending_random
            .as_ref()
            .map(|p| &p.id)
            .or_else(|| gap.unresolved_target.as_ref().map(|u| &u.id));
        let position = match (&gap.event, id) {
            (Some(ev), id) => TaskPosition::from_event(ev, id),
            (None, Some(id)) => TaskPosition::from_id(id),
            (None, None) => TaskPosition::default(),
        };
        Self {
            source: gap.source.to_owned(),
            detail: gap.detail.clone(),
            after_steps: gap.prefix.len(),
            random_cursor: gap.event.as_ref().map(|e| e.random_cursor),
            position,
            pending_random: gap.pending_random.clone(),
            unresolved_target: gap.unresolved_target.clone(),
            data_sources: gap.data_sources.clone(),
        }
    }

    fn cursor(&self) -> Option<u64> {
        self.pending_random
            .as_ref()
            .map(|p| p.cursor)
            .or_else(|| self.unresolved_target.as_ref().map(|u| u.cursor))
            .or(self.random_cursor)
    }

    fn random_id(&self) -> Option<RandomId> {
        self.pending_random
            .as_ref()
            .map(|p| p.id.clone())
            .or_else(|| self.unresolved_target.as_ref().map(|u| u.id.clone()))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunSummary {
    pub outcome: OutcomeLabel,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub consumed_steps: usize,
    pub total_steps: usize,
    pub entry_draws: usize,
    pub natural_draws: usize,
    pub policy_draws: usize,
    pub paused_stops: usize,
    pub damage_hits: usize,
    pub auto_ultras: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub final_av: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub final_wave: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub final_cursor: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gap: Option<GapSummary>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeterministicNoDrawSummary {
    pub expected_crit: bool,
    pub round_robin_all: bool,
    pub total_damage_hits: usize,
    pub expected_crit_hits: usize,
    pub crit_draws: usize,
    pub deterministic_no_draw_hits: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_zero_crit: Option<ZeroCrit>,
    pub policy_draws: usize,
    pub single_outcome_draws: usize,
    pub continuous_draws: usize,
}

/// Bounded pre-entry hint over indexed abilities, referenced globals, and enemy AIs.
/// Never a proof of complete static coverage: dynamic/unindexed refs are counted explicitly.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StaticRandomScan {
    pub bounded: bool,
    pub scanned_abilities: usize,
    pub scanned_globals: usize,
    pub scanned_enemy_ais: usize,
    pub unexpanded_dynamic_refs: usize,
    pub by_kind: BTreeMap<String, usize>,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImmutabilityReport {
    pub passed: bool,
    pub cursor: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub random_id: Option<RandomId>,
    pub wrong_anchor_rejected: bool,
    pub illegal_choice_rejected: bool,
    pub state_unchanged: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DynamicAuditSummary {
    pub baseline: RunSummary,
    pub paused: RunSummary,
    pub deterministic_no_draw: DeterministicNoDrawSummary,
    pub by_kind: BTreeMap<String, KindCoverage>,
    pub by_phase: Vec<PhaseCoverage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub immutability_checks: Vec<ImmutabilityReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_issue: Option<AuditIssue>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<AuditIssue>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchAuditReport {
    pub schema_version: u32,
    pub stage_id: i64,
    pub seed: u64,
    pub verdict: AuditVerdict,
    pub dynamic: DynamicAuditSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub static_reachability: Option<StaticRandomScan>,
}

impl BranchAuditReport {
    pub fn is_clean(&self, fail_on_baseline_gap: bool) -> bool {
        self.exit_code(fail_on_baseline_gap) == 0
    }

    /// Exit code: `0` Clean (or `CleanWithBaselineGap` when `fail_on_baseline_gap == false`),
    /// `1` Regression, `2` `CleanWithBaselineGap` in strict mode.
    pub fn exit_code(&self, fail_on_baseline_gap: bool) -> i32 {
        match self.verdict {
            AuditVerdict::Clean => 0,
            AuditVerdict::CleanWithBaselineGap => i32::from(fail_on_baseline_gap) * 2,
            AuditVerdict::Regression => 1,
        }
    }

    pub fn kind_stats(&self, kind: RandomKind) -> Option<&KindCoverage> {
        self.dynamic.by_kind.get(random_kind_name(kind))
    }

    pub fn summary_line(&self) -> String {
        let d = &self.dynamic;
        let caught: usize = d.by_kind.values().map(|k| k.paused).sum();
        let uncaught: usize = d.by_kind.values().map(|k| k.uncaught).sum();
        let issues = d.issues.iter().filter(|i| i.category != IssueCategory::BaselineGap).count();
        let first = match &d.first_issue {
            Some(i) => format!(
                " first={:?}@cursor={:?}({:?})",
                i.category,
                i.cursor,
                i.position.ability.as_deref().unwrap_or("-")
            ),
            None => String::new(),
        };
        format!(
            "stage={} seed={} verdict={:?} baseline={:?} paused={:?} natural={} caught={} policy={} uncaught={} issues={} no_draw_hits={} expected_hits={}{}",
            self.stage_id,
            self.seed,
            self.verdict,
            d.baseline.outcome,
            d.paused.outcome,
            d.baseline.natural_draws,
            caught,
            d.baseline.policy_draws,
            uncaught,
            issues,
            d.deterministic_no_draw.deterministic_no_draw_hits,
            d.deterministic_no_draw.expected_crit_hits,
            first,
        )
    }
}

/// Validates a discrete candidate distribution without mutating any world state.
/// Allows valid single-outcome draws (`sum == 1.0`, selected probability `> 0.0`)
/// while rejecting 0/1 boolean draws on `Crit`/`ByRandomChance`/`ModifierChance`.
pub fn validate_candidates(
    id: &RandomId,
    candidates: &[RandomCandidate],
    selected: Option<usize>,
) -> Option<String> {
    if candidates.is_empty() {
        return Some("empty candidate list".into());
    }
    let mut seen = HashSet::with_capacity(candidates.len());
    let mut sum = 0.0;
    for (idx, c) in candidates.iter().enumerate() {
        if !c.probability.is_finite() || !(0.0..=1.0).contains(&c.probability) {
            return Some(format!("candidate[{idx}] {:?} has invalid probability {}", c.value, c.probability));
        }
        if !seen.insert(c.value.as_str()) {
            return Some(format!("duplicate candidate value {:?}", c.value));
        }
        sum += c.probability;
    }
    if (sum - 1.0).abs() > 1e-9 {
        return Some(format!("candidate probability sum {sum:.12} != 1.0"));
    }
    if matches!(id.kind, RandomKind::Crit | RandomKind::ByRandomChance | RandomKind::ModifierChance) {
        if candidates.len() != 2 || !seen.contains("true") || !seen.contains("false") {
            return Some(format!("{:?} requires exact {{\"true\",\"false\"}} candidates", id.kind));
        }
        // Allow genuine IEEE-754 complement rounding (e.g. chance=1e-18 -> 1.0-chance==1.0)
        // while rejecting true 0/1 draws or tampered near-1 pairs.
        if candidates.iter().any(|c| c.probability <= 0.0)
            || (candidates[0].probability == 1.0 && 1.0 - candidates[1].probability != 1.0)
            || (candidates[1].probability == 1.0 && 1.0 - candidates[0].probability != 1.0)
        {
            return Some(format!("{:?} emitted a deterministic 0/1 probability draw", id.kind));
        }
    }
    if let Some(sel) = selected {
        match candidates.get(sel) {
            None => return Some(format!("selected index {sel} out of bounds")),
            Some(c) if c.probability <= 0.0 => {
                return Some(format!("selected zero-probability candidate[{sel}] {:?}", c.value))
            }
            Some(_) => {}
        }
    }
    None
}

/// Validates a continuous observed sample (`RandomEvent.continuous`) natively.
pub fn validate_continuous_sample(draw: &RandomEvent, sample: &ContinuousSample) -> Option<String> {
    if draw.id.kind != RandomKind::SetDynamicValueByRandom {
        return Some(format!("continuous sample illegal for {:?}", draw.id.kind));
    }
    if !matches!(draw.source, RandomSource::Natural | RandomSource::Script) {
        return Some(format!("continuous sample has illegal source {:?}", draw.source));
    }
    if !sample.valid() {
        return Some(format!(
            "continuous sample value {} invalid for [{}, {})",
            sample.value, sample.min, sample.max
        ));
    }
    if draw.continuous.as_ref() != Some(sample) {
        return Some("continuous sample metadata mismatch".into());
    }
    if draw.candidates.len() != 1
        || draw.selected != 0
        || draw.candidates[0].probability != 0.0
        || draw.candidates[0].value != sample.value.to_string()
        || draw.selected_candidate().is_some()
    {
        return Some(
            "continuous sample must carry one zero-probability observed placeholder candidate".into(),
        );
    }
    None
}

fn turn_event_eq(a: &TurnEventRecord, b: &TurnEventRecord) -> bool {
    a.turn_id == b.turn_id
        && a.action_seq == b.action_seq
        && a.wave == b.wave
        && a.av.to_bits() == b.av.to_bits()
        && a.cycle == b.cycle
        && a.actor_name == b.actor_name
        && a.action_kind == b.action_kind
        && a.ability_name == b.ability_name
        && a.sp_after == b.sp_after
        && a.damage_dealt.to_bits() == b.damage_dealt.to_bits()
        && a.targets == b.targets
        && a.action_tags == b.action_tags
        && a.dmg_log_start == b.dmg_log_start
        && a.dmg_log_end == b.dmg_log_end
}

fn first_iter_diff<'a, T: 'a>(
    label: &str,
    la: usize,
    a: impl Iterator<Item = &'a T>,
    lb: usize,
    b: impl Iterator<Item = &'a T>,
    mut eq: impl FnMut(&T, &T) -> bool,
) -> Option<String> {
    for (i, (x, y)) in a.zip(b).enumerate() {
        if !eq(x, y) {
            return Some(format!("{label}[{i}] diverged between baseline and paused"));
        }
    }
    (la != lb).then(|| format!("{label} length diverged: baseline={la} paused={lb}"))
}

fn diff_sessions(base: &Session<'_>, paused: &Session<'_>) -> Vec<String> {
    let mut diffs = Vec::new();
    let (bt, pt) = (base.trace(), paused.trace());
    if base.prefix() != paused.prefix() {
        diffs.push(format!(
            "consumed steps diverged: baseline={} paused={}",
            base.prefix().len(),
            paused.prefix().len()
        ));
    }
    if base.task_count() != paused.task_count() {
        diffs.push(format!(
            "task_count diverged: baseline={} paused={}",
            base.task_count(),
            paused.task_count()
        ));
    }
    diffs.extend(first_iter_diff("receipts", bt.receipts.len(), bt.receipts.iter(), pt.receipts.len(), pt.receipts.iter(), PartialEq::eq));
    diffs.extend(first_iter_diff("turns", bt.turns.len(), bt.turns.iter(), pt.turns.len(), pt.turns.iter(), turn_event_eq));
    if bt.damage != pt.damage {
        let idx = bt.damage.iter().zip(pt.damage.iter()).position(|(a, b)| a != b);
        diffs.push(match idx {
            Some(i) => format!("damage[{i}] diverged between baseline and paused"),
            None => format!("damage length diverged: baseline={} paused={}", bt.damage.len(), pt.damage.len()),
        });
    }
    diffs.extend(first_iter_diff("bp", bt.bp.len(), bt.bp.iter(), pt.bp.len(), pt.bp.iter(), PartialEq::eq));
    diffs.extend(first_iter_diff("auto_ultras", bt.auto_ultras.len(), bt.auto_ultras.iter(), pt.auto_ultras.len(), pt.auto_ultras.iter(), PartialEq::eq));
    diffs.extend(first_iter_diff("target_selections", bt.target_selections.len(), bt.target_selections.iter(), pt.target_selections.len(), pt.target_selections.iter(), PartialEq::eq));
    if bt.remaining_random_script != pt.remaining_random_script {
        diffs.push("remaining_random_script diverged".into());
    }
    if bt.pending_random != pt.pending_random {
        diffs.push("pending_random diverged".into());
    }
    let p_ctrls: Vec<&ControlChange> = pt
        .controls
        .iter()
        .filter(|c| !matches!(c.control, Control::Pause { .. } | Control::AuditDeterministicCrit))
        .collect();
    if bt.controls.len() != p_ctrls.len() || bt.controls.iter().zip(&p_ctrls).any(|(a, b)| a != *b) {
        diffs.push("non-audit controls diverged".into());
    }
    match (serde_json::to_value(base.snapshot()), serde_json::to_value(paused.snapshot())) {
        (Ok(bs), Ok(ps)) => {
            if bs != ps {
                let key = bs
                    .as_object()
                    .zip(ps.as_object())
                    .and_then(|(a, b)| {
                        a.iter()
                            .find(|(k, v)| b.get(*k) != Some(*v))
                            .map(|(k, _)| format!("snapshot field `{k}` diverged"))
                            .or_else(|| {
                                b.keys()
                                    .find(|k| !a.contains_key(*k))
                                    .map(|k| format!("extra key `{k}` in paused snapshot"))
                            })
                    })
                    .unwrap_or_else(|| "snapshot diverged".into());
                diffs.push(key);
            }
        }
        (Err(err), _) => diffs.push(format!("failed to serialize baseline snapshot: {err}")),
        (_, Err(err)) => diffs.push(format!("failed to serialize paused snapshot: {err}")),
    }
    diffs
}

fn trace_fingerprint(session: &Session<'_>) -> [usize; 8] {
    let t = session.trace();
    [
        session.prefix().len(),
        t.receipts.len(),
        t.turns.len(),
        t.damage.len(),
        t.bp.len(),
        t.auto_ultras.len(),
        t.random.len(),
        t.controls.len(),
    ]
}

/// Verifies via `&Session` + `fork()` that inspecting a paused boundary and
/// rejecting invalid anchors/choices never consumes or mutates the caller's session.
pub fn probe_paused_immutability(session: &Session<'_>) -> ImmutabilityReport {
    let before = session.snapshot();
    let before_cursor = before.random_cursor;
    let before_pending = before.pending_random.clone();
    let before_tasks = session.task_count();
    let before_snap = serde_json::to_value(&before);
    let before_fp = trace_fingerprint(session);
    let unchanged = || {
        let after = session.snapshot();
        after.random_cursor == before_cursor
            && after.pending_random == before_pending
            && session.task_count() == before_tasks
            && trace_fingerprint(session) == before_fp
            && matches!((&before_snap, serde_json::to_value(&after)), (Ok(a), Ok(b)) if a == &b)
    };

    let Some(point) = before_pending.clone() else {
        let _ = session.fork().advance();
        let ok = unchanged();
        return ImmutabilityReport {
            passed: ok,
            cursor: before_cursor,
            random_id: None,
            wrong_anchor_rejected: true,
            illegal_choice_rejected: true,
            state_unchanged: ok,
            detail: (!ok).then(|| "parent session mutated during fork probe".into()),
        };
    };

    let mut fork = session.fork();
    let re_advance_ok = fork.advance() == Boundary::Chance(point.clone());
    let mut wrong_id = point.id.clone();
    wrong_id.occurrence = wrong_id.occurrence.wrapping_add(1);
    let wrong_anchor_rejected = fork.resolve_random(&wrong_id, None) == Err(Reject::WrongAnchor);
    let illegal_choice_rejected = matches!(
        fork.resolve_random(&point.id, Some("__axis_branch_audit_illegal__")),
        Err(Reject::Illegal(_))
    );
    let fork_preserved = fork.advance() == Boundary::Chance(point.clone())
        && fork.snapshot().random_cursor == before_cursor
        && fork.task_count() == before_tasks;
    let state_unchanged = unchanged();

    let detail = if !re_advance_ok {
        Some(format!("fork re-advance diverged at cursor {}", point.cursor))
    } else if !wrong_anchor_rejected {
        Some(format!("wrong anchor not rejected at cursor {}", point.cursor))
    } else if !illegal_choice_rejected {
        Some(format!("illegal choice not rejected at cursor {}", point.cursor))
    } else if !fork_preserved {
        Some(format!("rejected resolve altered fork at cursor {}", point.cursor))
    } else if !state_unchanged {
        Some(format!("parent session mutated during probe at cursor {}", point.cursor))
    } else {
        None
    };

    ImmutabilityReport {
        passed: detail.is_none(),
        cursor: point.cursor,
        random_id: Some(point.id),
        wrong_anchor_rejected,
        illegal_choice_rejected,
        state_unchanged,
        detail,
    }
}

/// Bounded pre-entry static reachability hint over this battle's indexed abilities,
/// referenced global templates/modifiers/aliases, and enemy AIs. Consumes zero RNG.
pub fn scan_static_random_sites(prepared: &PreparedBattle<'_>) -> StaticRandomScan {
    let Ok((sim, _, _)) = prepared.clone().before_entry(0, EntryControls::default()) else {
        return StaticRandomScan::default();
    };
    let index = &prepared.index;
    let mut scan = StaticRandomScan {
        bounded: true,
        note: "bounded hint over indexed abilities, referenced globals, and enemy AIs; dynamic or unindexed refs are not statically complete".into(),
        ..Default::default()
    };
    for kind in ALL_RANDOM_KINDS {
        scan.by_kind.insert(random_kind_name(kind).into(), 0);
    }

    let mut seeds: Vec<String> = sim.world.bundle.abilities.keys().cloned().collect();
    let mut ai_specs: Vec<EnemyAISpec> =
        sim.enemy_ai_states.values().map(|ai| (*ai.spec).clone()).collect();
    for wave in &sim.pending_waves {
        if let Some(ab) = &wave.wave_ability {
            seeds.push(ab.clone());
        }
        for bp in wave
            .enemy_blueprints
            .iter()
            .map(|(bp, _)| bp)
            .chain(wave.summon_blueprints.iter().map(|(_, bp)| bp))
        {
            seeds.extend(bp.ability_list.iter().chain(&bp.passive_start_abilities).cloned());
            if let Some(raw) = bp.ai_spec_json.as_deref() {
                match serde_json::from_str::<EnemyAISpec>(raw) {
                    Ok(spec) => ai_specs.push(spec),
                    Err(_) => scan.unexpanded_dynamic_refs += 1,
                }
            }
        }
    }

    let mut templates = FxHashSet::default();
    let mut modifiers = FxHashSet::default();
    let mut aliases = FxHashSet::default();
    let mut ai_enemy_targets = 0usize;
    let mut visit_node = |full_type: &str, node: &Value| {
        let Some(map) = node.as_object() else { return };
        let short = full_type.strip_prefix("RPG.GameCore.").unwrap_or(full_type);
        record_static_kinds(short, map, &mut scan.by_kind);
        collect_static_refs(short, map, &mut templates, &mut modifiers, &mut aliases, &mut scan.unexpanded_dynamic_refs);
    };

    scan.scanned_enemy_ais = ai_specs.len();
    for spec in &ai_specs {
        for meta in spec.skills_by_key.values() {
            if !meta.entry_ability.is_empty() {
                seeds.push(meta.entry_ability.clone());
            }
            if !meta.is_passive
                && (matches!(meta.target_type.as_str(), "EnemySelect" | "FriendSelect")
                    || meta.complex_skill_ai.is_some())
            {
                ai_enemy_targets += 1;
            }
            if let Some(ai_val) = &meta.complex_skill_ai {
                visit_tasks(ai_val, &mut visit_node);
            }
        }
    }

    let (abilities, has_avatar_change, _) =
        index.traversal().collect(seeds.iter().map(String::as_str), &mut visit_node);
    scan.scanned_abilities = abilities.len();
    if has_avatar_change {
        scan.unexpanded_dynamic_refs += 1;
    }
    *scan.by_kind.entry(random_kind_name(RandomKind::EnemyTarget).into()).or_default() += ai_enemy_targets;

    let (mut seen_t, mut seen_m, mut seen_a) =
        (FxHashSet::default(), FxHashSet::default(), FxHashSet::default());
    let mut pending_t: Vec<String> = templates.into_iter().collect();
    let mut pending_m: Vec<String> = modifiers.into_iter().collect();
    let mut pending_a: Vec<String> = aliases.into_iter().collect();
    while !pending_t.is_empty() || !pending_m.is_empty() || !pending_a.is_empty() {
        let (mut next_t, mut next_m, mut next_a) =
            (FxHashSet::default(), FxHashSet::default(), FxHashSet::default());
        let mut visit_global = |ft: &str, n: &Value| {
            let Some(map) = n.as_object() else { return };
            let short = ft.strip_prefix("RPG.GameCore.").unwrap_or(ft);
            record_static_kinds(short, map, &mut scan.by_kind);
            collect_static_refs(
                short,
                map,
                &mut next_t,
                &mut next_m,
                &mut next_a,
                &mut scan.unexpanded_dynamic_refs,
            );
        };
        let mut missing_templates = 0usize;
        for name in std::mem::take(&mut pending_t) {
            if !seen_t.insert(name.clone()) {
                continue;
            }
            if let Some(tasks) = index.get_global_template(&name) {
                scan.scanned_globals += 1;
                for task in tasks {
                    visit_tasks(task, &mut visit_global);
                }
            } else {
                missing_templates += 1;
            }
        }
        for name in std::mem::take(&mut pending_m) {
            if !seen_m.insert(name.clone()) {
                continue;
            }
            if let Some(val) = index.get_global_modifier(&name) {
                scan.scanned_globals += 1;
                visit_tasks(val, &mut visit_global);
            }
        }
        for name in std::mem::take(&mut pending_a) {
            if !seen_a.insert(name.clone()) {
                continue;
            }
            if let Some(val) = index
                .get_global_target_alias(&name)
                .or_else(|| sim.world.bundle.global_target_aliases.get(&name))
            {
                scan.scanned_globals += 1;
                visit_tasks(val, &mut visit_global);
            }
        }
        drop(visit_global);
        scan.unexpanded_dynamic_refs += missing_templates;
        pending_t.extend(next_t.into_iter().filter(|n| !seen_t.contains(n)));
        pending_m.extend(next_m.into_iter().filter(|n| !seen_m.contains(n)));
        pending_a.extend(next_a.into_iter().filter(|n| !seen_a.contains(n)));
    }
    scan
}

fn record_static_kinds(
    short: &str,
    map: &serde_json::Map<String, Value>,
    by_kind: &mut BTreeMap<String, usize>,
) {
    let mut bump = |kind: RandomKind| {
        *by_kind.entry(random_kind_name(kind).into()).or_default() += 1;
    };
    match short {
        "DamageByAttackProperty" | "HitDamageSplit" => bump(RandomKind::Crit),
        "ByRandomChance" => bump(RandomKind::ByRandomChance),
        "RandomConfig" => bump(RandomKind::RandomConfig),
        "TargetShuffle" => bump(RandomKind::TargetShuffle),
        "SetDynamicValueByRandom" | "RandomSelectMonsterIDFromPool" => bump(RandomKind::SetDynamicValueByRandom),
        "RandomSelectInTargetList" => bump(RandomKind::RandomSelectInTargetList),
        "AddModifier" if map.contains_key("Chance") => bump(RandomKind::ModifierChance),
        "GLOABNLLLEL" if map.get("ByRandom").and_then(Value::as_bool) == Some(true) => {
            bump(RandomKind::Bounce);
        }
        "RetargetPerSequence" => bump(RandomKind::Retarget),
        "Retarget" | "RetargetList"
            if map.get("ByRandom").and_then(Value::as_bool) == Some(true) =>
        {
            bump(RandomKind::Retarget);
        }
        "TargetAlias" => {
            if let Some(alias) = map.get("Alias").and_then(Value::as_str) {
                for term in alias.split(['+', '-', '|']).map(str::trim).filter(|s| !s.is_empty()) {
                    let mut segs = term.split('.').map(str::trim);
                    if matches!(
                        segs.next(),
                        Some("TauntOrRandomEnemy" | "TauntOrRandomEnemyWithoutServant")
                    ) {
                        bump(RandomKind::Retarget);
                    }
                    for seg in segs {
                        if seg == "Shuffle" {
                            bump(RandomKind::TargetShuffle);
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

fn collect_static_refs(
    short: &str,
    map: &serde_json::Map<String, Value>,
    templates: &mut FxHashSet<String>,
    modifiers: &mut FxHashSet<String>,
    aliases: &mut FxHashSet<String>,
    unexpanded: &mut usize,
) {
    if matches!(
        short,
        "TriggerAbility" | "TurnInsertAbility" | "TurnInsertAction" | "OwnerEntityAddAbility" | "AddStageAbilityByName"
    ) {
        if let Some(v) = map.get("AbilityName") {
            if v.as_str().is_none() && v.get("Value").and_then(Value::as_str).is_none() {
                *unexpanded += 1;
            }
        }
    }
    if matches!(short, "IncludeTaskListTemplate" | "IncludeGlobalTaskListTemplate") {
        match map.get("TemplateName").or_else(|| map.get("Name")) {
            Some(Value::String(t)) if !t.is_empty() => {
                templates.insert(t.clone());
            }
            Some(_) => *unexpanded += 1,
            None => {}
        }
    }
    if short == "AddModifier" {
        match map.get("ModifierName") {
            Some(Value::String(m)) if !m.is_empty() => {
                modifiers.insert(m.clone());
            }
            Some(v) if !v.is_null() => *unexpanded += 1,
            _ => {}
        }
    }
    if short == "TargetAlias" {
        match map.get("Alias") {
            Some(Value::String(al)) if !al.trim().is_empty() => {
                aliases.insert(al.trim().to_owned());
            }
            Some(v) if !v.is_null() => *unexpanded += 1,
            _ => {}
        }
    } else if let Some(al) = map.get("Alias").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        aliases.insert(al.to_owned());
    }
}

/// Runs the paired audit (uncontrolled baseline vs all-kinds-paused natural release).
pub fn audit_branch_coverage(
    config: &BattleInput,
    loader: &mut GameDataLoader,
    steps: &[Step],
    seed: u64,
    options: BranchAuditOptions,
) -> BranchAuditReport {
    match config.prepare(loader) {
        Ok(prepared) => audit_prepared_branch_coverage(&prepared, steps, seed, options),
        Err(detail) => {
            let mut run = ExecutedRun { total_steps: steps.len(), detail: Some(detail.clone()), ..Default::default() };
            run.gap = Some(GapSummary {
                source: "BattleInput::prepare".into(),
                detail,
                after_steps: 0,
                random_cursor: None,
                position: TaskPosition::default(),
                pending_random: None,
                unresolved_target: None,
                data_sources: BTreeMap::new(),
            });
            build_report(config.stage_id, seed, options, run.clone(), run, vec![], None)
        }
    }
}

/// Runs the paired audit from an immutable `PreparedBattle` without mutating it.
pub fn audit_prepared_branch_coverage(
    prepared: &PreparedBattle<'_>,
    steps: &[Step],
    seed: u64,
    options: BranchAuditOptions,
) -> BranchAuditReport {
    let static_scan = options.include_static.then(|| scan_static_random_sites(prepared));
    let (baseline, base_session) = run_baseline(prepared, steps, seed, options.entry_controls);
    let (paused, paused_session) = run_paused(
        prepared,
        steps,
        seed,
        options.entry_controls,
        baseline.entry_draws,
        base_session.is_some(),
        options.check_fork_immutability,
    );
    let session_diffs = match (&base_session, &paused_session) {
        (Some(b), Some(p)) => diff_sessions(b, p),
        _ => Vec::new(),
    };
    build_report(prepared.config.stage_id, seed, options, baseline, paused, session_diffs, static_scan)
}

#[derive(Debug, Clone)]
struct CapturedStop {
    point: RandomPoint,
    draws_before_stop: usize,
    after_steps: usize,
    phase: DrawPhase,
    position: TaskPosition,
}

#[derive(Debug, Clone, Default)]
struct ExecutedRun {
    outcome: OutcomeLabel,
    detail: Option<String>,
    score: Option<ModeScore>,
    wrong_anchor: Option<(Anchor, Anchor)>,
    exhausted_next: Option<Anchor>,
    consumed_steps: usize,
    total_steps: usize,
    entry_draws: usize,
    draws: Vec<RandomEvent>,
    draw_meta: Vec<(usize, DrawPhase)>,
    stops: Vec<CapturedStop>,
    pause_setup_error: Option<(RandomKind, String)>,
    resolve_error: Option<(RandomPoint, usize, DrawPhase, TaskPosition, String)>,
    immutability_checks: Vec<ImmutabilityReport>,
    first_zero_crit: Option<ZeroCrit>,
    damage_hits: usize,
    expected_crit_hits: usize,
    auto_ultras: usize,
    final_av: Option<f64>,
    final_wave: Option<i32>,
    final_cursor: Option<u64>,
    gap: Option<GapSummary>,
}

impl ExecutedRun {
    fn capture(&mut self, session: &Session<'_>) {
        let trace = session.trace();
        let snap = session.snapshot();
        self.consumed_steps = session.prefix().len();
        self.draws = trace.random.to_vec();
        self.damage_hits = trace.damage.len();
        self.expected_crit_hits = trace.damage.iter().filter(|d| d.expected_crit_rate.is_some()).count();
        self.auto_ultras = trace.auto_ultras.len();
        self.final_av = Some(snap.av);
        self.final_wave = Some(snap.wave);
        self.final_cursor = Some(snap.random_cursor);
        self.first_zero_crit = session.first_zero_crit();
    }

    fn record_terminal(&mut self, score: ModeScore, consumed: usize, total: usize) {
        self.outcome = match score.outcome() {
            NativeOutcome::Win if consumed < total => OutcomeLabel::EarlyVictory,
            NativeOutcome::Win => OutcomeLabel::Victory,
            NativeOutcome::Loss => OutcomeLabel::Defeat,
        };
        self.score = Some(score);
    }

    fn record_gap(&mut self, gap: &Gap<'_>) {
        self.outcome = OutcomeLabel::Unknown;
        self.detail = Some(gap.detail.clone());
        self.gap = Some(GapSummary::from_gap(gap));
    }

    fn handle_decision(&mut self, session: &mut Session<'_>, steps: &[Step], d: Anchor) -> bool {
        let Some(step) = steps.get(session.prefix().len()) else {
            self.outcome = OutcomeLabel::Exhausted;
            self.exhausted_next = Some(d);
            return false;
        };
        match session.submit(step) {
            Ok(_) | Err(Reject::Gap(_)) => true,
            Err(Reject::WrongAnchor) => {
                self.outcome = OutcomeLabel::WrongAnchor;
                self.wrong_anchor = Some((step.anchor.clone(), d));
                false
            }
            Err(Reject::Illegal(reason)) => {
                self.outcome = OutcomeLabel::Illegal;
                self.detail = Some(reason);
                false
            }
        }
    }

    fn to_summary(&self) -> RunSummary {
        let natural_draws = self.draws.iter().filter(|d| d.source == RandomSource::Natural).count();
        RunSummary {
            outcome: self.outcome,
            detail: self.detail.clone(),
            consumed_steps: self.consumed_steps,
            total_steps: self.total_steps,
            entry_draws: self.entry_draws,
            natural_draws,
            policy_draws: self.draws.len().saturating_sub(natural_draws),
            paused_stops: self.stops.len(),
            damage_hits: self.damage_hits,
            auto_ultras: self.auto_ultras,
            final_av: self.final_av,
            final_wave: self.final_wave,
            final_cursor: self.final_cursor,
            gap: self.gap.clone(),
        }
    }
}

fn run_baseline<'cfg>(
    prepared: &PreparedBattle<'cfg>,
    steps: &[Step],
    seed: u64,
    controls: EntryControls,
) -> (ExecutedRun, Option<Session<'cfg>>) {
    let mut run = ExecutedRun { total_steps: steps.len(), ..Default::default() };
    let mut session = match Session::from_prepared_with_controls(prepared, seed, controls) {
        Ok(s) => s,
        Err(gap) => {
            run.record_gap(&gap);
            return (run, None);
        }
    };

    let entry_draws = session.trace().random.len();
    run.entry_draws = entry_draws;
    run.draw_meta.resize(entry_draws, (0, DrawPhase::Entry));
    let mut wave_seen = session.snapshot().wave;

    let sync = |session: &Session<'_>, run: &mut ExecutedRun, in_submit: bool, wave_before: i32| {
        let after = session.prefix().len();
        for ev in session.trace().random.iter().skip(run.draw_meta.len()) {
            let phase = if in_submit {
                DrawPhase::PlayerAction
            } else if ev.id.wave > wave_before && ev.id.wave > 1 {
                DrawPhase::WaveTransition
            } else {
                DrawPhase::Auto
            };
            run.draw_meta.push((after, phase));
        }
    };

    loop {
        let step_idx = session.prefix().len();
        let wave_before = wave_seen;
        match session.advance() {
            Boundary::Terminal(score) => {
                sync(&session, &mut run, false, wave_before);
                run.record_terminal(score, step_idx, steps.len());
                break;
            }
            Boundary::Truncated => {
                sync(&session, &mut run, false, wave_before);
                run.outcome = OutcomeLabel::Truncated;
                break;
            }
            Boundary::Unknown(gap) => {
                sync(&session, &mut run, false, wave_before);
                run.record_gap(&gap);
                break;
            }
            Boundary::Chance(point) => {
                sync(&session, &mut run, false, wave_before);
                run.detail = Some(format!("unexpected Chance in baseline at cursor {}", point.cursor));
                break;
            }
            Boundary::Decision(d) => {
                sync(&session, &mut run, false, wave_before);
                wave_seen = session.snapshot().wave;
                if !run.handle_decision(&mut session, steps, d.anchor) {
                    break;
                }
                sync(&session, &mut run, true, wave_seen);
                wave_seen = session.snapshot().wave;
            }
        }
    }
    run.capture(&session);
    (run, Some(session))
}

fn run_paused<'cfg>(
    prepared: &PreparedBattle<'cfg>,
    steps: &[Step],
    seed: u64,
    controls: EntryControls,
    baseline_entry_draws: usize,
    baseline_entered: bool,
    check_immutability: bool,
) -> (ExecutedRun, Option<Session<'cfg>>) {
    let mut run = ExecutedRun {
        total_steps: steps.len(),
        entry_draws: baseline_entry_draws,
        ..Default::default()
    };
    let mut session = match Session::from_prepared_before_entry(prepared, seed, controls) {
        Ok(s) => s,
        Err(gap) => {
            run.record_gap(&gap);
            return (run, None);
        }
    };

    if !controls.expected_crit {
        if let Err(err) = session.audit_deterministic_crits() {
            run.pause_setup_error = Some((RandomKind::Crit, err.clone()));
            run.detail = Some(format!("audit_deterministic_crits setup failed: {err}"));
            run.capture(&session);
            return (run, Some(session));
        }
    }
    if let Err(err) = enable_all_pauses(&mut session) {
        run.pause_setup_error = Some(err.clone());
        run.detail = Some(format!("pause setup failed for {:?}: {}", err.0, err.1));
        run.capture(&session);
        return (run, Some(session));
    }

    let mut checked_kinds = HashSet::new();
    let mut wave_seen = session.snapshot().wave;

    loop {
        let step_idx = session.prefix().len();
        match session.advance() {
            Boundary::Chance(point) => {
                let snap = session.snapshot();
                let trace = session.trace();
                let in_entry = if baseline_entered {
                    (point.cursor as usize) < baseline_entry_draws
                } else {
                    step_idx == 0 && snap.action == 0 && snap.turn == 0
                };
                let phase = if in_entry {
                    DrawPhase::Entry
                } else if trace.receipts.last().is_some_and(|r| !r.completed) {
                    DrawPhase::PlayerAction
                } else if point.id.wave > wave_seen && point.id.wave > 1 {
                    DrawPhase::WaveTransition
                } else {
                    DrawPhase::Auto
                };
                let mut pos = TaskPosition::from_id(&point.id);
                pos.action = Some(snap.action);
                pos.av = Some(snap.av);
                if check_immutability && checked_kinds.insert(point.id.kind) {
                    run.immutability_checks.push(probe_paused_immutability(&session));
                }
                run.stops.push(CapturedStop {
                    point: point.clone(),
                    draws_before_stop: trace.random.len(),
                    after_steps: step_idx,
                    phase,
                    position: pos.clone(),
                });
                match session.resolve_random(&point.id, None) {
                    Ok(_) | Err(Reject::Gap(_)) => {}
                    Err(reject) => {
                        let detail = format!("natural resolve_random rejected: {reject:?}");
                        run.resolve_error = Some((point, step_idx, phase, pos, detail.clone()));
                        run.detail = Some(detail);
                        break;
                    }
                }
            }
            Boundary::Decision(d) => {
                wave_seen = session.snapshot().wave;
                if !run.handle_decision(&mut session, steps, d.anchor) {
                    break;
                }
            }
            Boundary::Terminal(score) => {
                run.record_terminal(score, step_idx, steps.len());
                break;
            }
            Boundary::Truncated => {
                run.outcome = OutcomeLabel::Truncated;
                break;
            }
            Boundary::Unknown(gap) => {
                run.record_gap(&gap);
                break;
            }
        }
    }
    run.capture(&session);
    (run, Some(session))
}

fn phase_idx(phase: DrawPhase) -> usize {
    match phase {
        DrawPhase::Entry => 0,
        DrawPhase::WaveTransition => 1,
        DrawPhase::Auto => 2,
        DrawPhase::PlayerAction => 3,
    }
}

fn same_gap(a: &GapSummary, b: &GapSummary) -> bool {
    a.detail == b.detail
        && a.after_steps == b.after_steps
        && a.position.wave == b.position.wave
        && a.position.turn == b.position.turn
        && a.position.action == b.position.action
        && a.pending_random == b.pending_random
        && a.unresolved_target == b.unresolved_target
}

struct ReportBuilder {
    by_kind: BTreeMap<String, KindCoverage>,
    by_phase: Vec<PhaseCoverage>,
    issues: Vec<AuditIssue>,
}

impl ReportBuilder {
    fn new() -> Self {
        let mk_phase = |phase| PhaseCoverage { phase, natural: 0, policy: 0, paused: 0, uncaught: 0, issues: 0 };
        let mk_kind = |kind| KindCoverage {
            kind,
            pause_control: pause_control_kind(kind),
            natural: 0,
            policy: 0,
            single_outcome: 0,
            continuous: 0,
            paused: 0,
            uncaught: 0,
            issues: 0,
            first_issue_cursor: None,
        };
        Self {
            by_kind: ALL_RANDOM_KINDS.iter().map(|&k| (random_kind_name(k).into(), mk_kind(k))).collect(),
            by_phase: vec![
                mk_phase(DrawPhase::Entry),
                mk_phase(DrawPhase::WaveTransition),
                mk_phase(DrawPhase::Auto),
                mk_phase(DrawPhase::PlayerAction),
            ],
            issues: Vec::new(),
        }
    }

    fn kind(&mut self, kind: RandomKind) -> &mut KindCoverage {
        self.by_kind.get_mut(random_kind_name(kind)).expect("known kind")
    }

    fn issue(&mut self, issue: AuditIssue) {
        if issue.category != IssueCategory::BaselineGap {
            if let Some(kind) = issue.random_id.as_ref().map(|r| r.kind) {
                let kc = self.kind(kind);
                if matches!(issue.category, IssueCategory::UncaughtDraw | IssueCategory::UnsupportedKind) {
                    kc.uncaught += 1;
                } else {
                    kc.issues += 1;
                }
                if let Some(c) = issue.cursor {
                    kc.first_issue_cursor = Some(kc.first_issue_cursor.map_or(c, |p| p.min(c)));
                }
            }
            if let Some(p) = issue.phase {
                let pc = &mut self.by_phase[phase_idx(p)];
                pc.issues += 1;
                if matches!(issue.category, IssueCategory::UncaughtDraw | IssueCategory::UnsupportedKind) {
                    pc.uncaught += 1;
                }
            }
        }
        self.issues.push(issue);
    }

    fn draw_issue(
        &mut self,
        category: IssueCategory,
        draw: &RandomEvent,
        phase: DrawPhase,
        after_steps: usize,
        position: TaskPosition,
        detail: String,
    ) {
        self.issue(AuditIssue {
            category,
            cursor: Some(draw.cursor),
            random_id: Some(draw.id.clone()),
            phase: Some(phase),
            position,
            after_steps,
            detail,
        });
    }
}

fn build_report(
    stage_id: i64,
    seed: u64,
    options: BranchAuditOptions,
    baseline: ExecutedRun,
    paused: ExecutedRun,
    session_diffs: Vec<String>,
    static_reachability: Option<StaticRandomScan>,
) -> BranchAuditReport {
    let mut b = ReportBuilder::new();
    let (mut single_outcome_draws, mut continuous_draws) = (0usize, 0usize);

    if let Some((kind, detail)) = &paused.pause_setup_error {
        let kc = b.kind(*kind);
        kc.issues += 1;
        kc.first_issue_cursor = Some(0);
        b.issue(AuditIssue {
            category: IssueCategory::UnsupportedPause,
            cursor: Some(0),
            random_id: None,
            phase: Some(DrawPhase::Entry),
            position: TaskPosition::default(),
            after_steps: 0,
            detail: format!("failed to enable pause for {kind:?}: {detail}"),
        });
    }
    for check in &paused.immutability_checks {
        if !check.passed {
            b.issue(AuditIssue {
                category: IssueCategory::ImmutabilityViolation,
                cursor: Some(check.cursor),
                random_id: check.random_id.clone(),
                phase: None,
                position: check.random_id.as_ref().map(TaskPosition::from_id).unwrap_or_default(),
                after_steps: 0,
                detail: check.detail.clone().unwrap_or_else(|| "paused immutability check failed".into()),
            });
        }
    }

    let mut stop_by_cursor: HashMap<u64, &CapturedStop> = HashMap::with_capacity(paused.stops.len());
    for stop in &paused.stops {
        if stop_by_cursor.insert(stop.point.cursor, stop).is_some() {
            b.issue(AuditIssue {
                category: IssueCategory::ResumeDivergence,
                cursor: Some(stop.point.cursor),
                random_id: Some(stop.point.id.clone()),
                phase: Some(stop.phase),
                position: stop.position.clone(),
                after_steps: stop.after_steps,
                detail: format!("duplicate Boundary::Chance stop at cursor {}", stop.point.cursor),
            });
        }
    }
    if let Some((point, after_steps, phase, position, detail)) = &paused.resolve_error {
        b.issue(AuditIssue {
            category: IssueCategory::PausedFailed,
            cursor: Some(point.cursor),
            random_id: Some(point.id.clone()),
            phase: Some(*phase),
            position: position.clone(),
            after_steps: *after_steps,
            detail: detail.clone(),
        });
    }

    let paused_failed_early = paused.outcome == OutcomeLabel::Unknown
        && (baseline.outcome != OutcomeLabel::Unknown || paused.draws.len() < baseline.draws.len());

    for (i, draw) in baseline.draws.iter().enumerate() {
        let (after, phase) = baseline.draw_meta.get(i).copied().unwrap_or((0, DrawPhase::Auto));
        let pos = TaskPosition::from_id(&draw.id);

        if let Some(sample) = &draw.continuous {
            let is_nat = usize::from(draw.source == RandomSource::Natural);
            let kc = b.kind(draw.id.kind);
            kc.natural += is_nat;
            kc.policy += 1 - is_nat;
            kc.continuous += 1;
            continuous_draws += 1;
            b.by_phase[phase_idx(phase)].natural += is_nat;
            if let Some(err) = validate_continuous_sample(draw, sample) {
                b.draw_issue(IssueCategory::CandidateError, draw, phase, after, pos, err);
            } else if paused.draws.get(i).is_some() && !stop_by_cursor.contains_key(&draw.cursor) {
                b.draw_issue(
                    IssueCategory::UncaughtDraw,
                    draw,
                    phase,
                    after,
                    pos,
                    format!("continuous {:?} draw committed without pre-draw gap at cursor {}", draw.id.kind, draw.cursor),
                );
            }
            continue;
        }

        let cand_err = validate_candidates(&draw.id, &draw.candidates, Some(draw.selected));
        if draw.source != RandomSource::Natural {
            b.kind(draw.id.kind).policy += 1;
            b.by_phase[phase_idx(phase)].policy += 1;
            if let Some(err) = cand_err {
                b.draw_issue(IssueCategory::CandidateError, draw, phase, after, pos, err);
            } else if let Some(pd) = paused.draws.get(i) {
                if pd != draw {
                    b.draw_issue(IssueCategory::ResumeDivergence, draw, phase, after, pos, format!("policy draw diverged at cursor {}", draw.cursor));
                }
            } else if !paused_failed_early {
                b.draw_issue(IssueCategory::ResumeDivergence, draw, phase, after, pos, format!("paused run missed policy draw at cursor {}", draw.cursor));
            }
            continue;
        }

        let single = draw.candidates.iter().filter(|c| c.probability.is_finite() && c.probability > 0.0).count() == 1;
        {
            let kc = b.kind(draw.id.kind);
            kc.natural += 1;
            kc.single_outcome += usize::from(single);
        }
        single_outcome_draws += usize::from(single);
        b.by_phase[phase_idx(phase)].natural += 1;

        match stop_by_cursor.get(&draw.cursor).copied() {
            Some(s) => {
                if let Some(err) = validate_candidates(&s.point.id, &s.point.candidates, None).or(cand_err) {
                    b.draw_issue(IssueCategory::CandidateError, draw, phase, s.after_steps, s.position.clone(), err);
                } else if s.draws_before_stop as u64 != draw.cursor {
                    b.draw_issue(IssueCategory::ResumeDivergence, draw, phase, s.after_steps, s.position.clone(), format!("Boundary::Chance emitted after draw consumed at cursor {}", draw.cursor));
                } else if s.point.id != draw.id || s.point.candidates != draw.candidates {
                    b.draw_issue(IssueCategory::ResumeDivergence, draw, phase, s.after_steps, s.position.clone(), format!("paused RandomPoint disagreed with baseline at cursor {}", draw.cursor));
                } else if paused.draws.get(i) != Some(draw) {
                    b.draw_issue(IssueCategory::ResumeDivergence, draw, phase, s.after_steps, s.position.clone(), format!("committed paused draw diverged at cursor {}", draw.cursor));
                } else {
                    b.kind(draw.id.kind).paused += 1;
                    b.by_phase[phase_idx(phase)].paused += 1;
                }
            }
            None if paused.draws.get(i).is_none() && paused_failed_early => {}
            None => {
                let (cat, detail) = if pause_control_kind(draw.id.kind).is_none() {
                    (IssueCategory::UnsupportedKind, format!("unsupported random kind {:?} at cursor {}", draw.id.kind, draw.cursor))
                } else {
                    (IssueCategory::UncaughtDraw, format!("uncaught {:?} draw committed at cursor {}", draw.id.kind, draw.cursor))
                };
                b.draw_issue(cat, draw, phase, after, pos, detail);
            }
        }
    }

    for stop in &paused.stops {
        if (stop.point.cursor as usize) >= baseline.draws.len() {
            b.issue(AuditIssue {
                category: IssueCategory::ResumeDivergence,
                cursor: Some(stop.point.cursor),
                random_id: Some(stop.point.id.clone()),
                phase: Some(stop.phase),
                position: stop.position.clone(),
                after_steps: stop.after_steps,
                detail: format!("extra paused stop at cursor {} beyond baseline ({})", stop.point.cursor, baseline.draws.len()),
            });
        }
    }
    if let Some(extra) = paused.draws.get(baseline.draws.len()) {
        b.issue(AuditIssue {
            category: IssueCategory::ResumeDivergence,
            cursor: Some(extra.cursor),
            random_id: Some(extra.id.clone()),
            phase: None,
            position: TaskPosition::from_id(&extra.id),
            after_steps: paused.consumed_steps,
            detail: format!("paused committed {} draws vs baseline {}", paused.draws.len(), baseline.draws.len()),
        });
    }

    // Gap & non-clean baseline stop analysis using strictly native fields.
    let mut has_baseline_gap = false;
    let classify_paused_gap = |pg: &GapSummary| {
        let at_base = baseline.draws.get(paused.draws.len());
        let id = pg.random_id().or_else(|| at_base.map(|d| d.id.clone()));
        let unsupported = pg.unresolved_target.is_some() || at_base.is_some_and(|d| d.continuous.is_some());
        let cat = if unsupported { IssueCategory::UnsupportedPause } else { IssueCategory::PausedFailed };
        let mut pos = pg.position.clone();
        if pos.ability.is_none() {
            if let Some(r) = &id {
                pos.ability = Some(r.ability.clone());
                pos.path = r.path.clone();
            }
        }
        (cat, pg.cursor().or(paused.final_cursor), id, pos)
    };

    match (&baseline.gap, &paused.gap) {
        (Some(bg), Some(pg)) => {
            has_baseline_gap = true;
            b.issue(AuditIssue {
                category: IssueCategory::BaselineGap,
                cursor: bg.cursor().or(baseline.final_cursor),
                random_id: bg.random_id(),
                phase: None,
                position: bg.position.clone(),
                after_steps: bg.after_steps,
                detail: bg.detail.clone(),
            });
            if !same_gap(bg, pg) {
                let (category, cursor, random_id, position) = classify_paused_gap(pg);
                b.issue(AuditIssue {
                    category,
                    cursor,
                    random_id,
                    phase: None,
                    position,
                    after_steps: pg.after_steps,
                    detail: format!("paused hit different gap: {:?} vs baseline {:?}", pg.detail, bg.detail),
                });
            }
        }
        (Some(bg), None) => {
            has_baseline_gap = true;
            let (cursor, random_id) = (bg.cursor().or(baseline.final_cursor), bg.random_id());
            b.issue(AuditIssue {
                category: IssueCategory::BaselineGap,
                cursor,
                random_id: random_id.clone(),
                phase: None,
                position: bg.position.clone(),
                after_steps: bg.after_steps,
                detail: bg.detail.clone(),
            });
            b.issue(AuditIssue {
                category: IssueCategory::ResumeDivergence,
                cursor,
                random_id,
                phase: None,
                position: bg.position.clone(),
                after_steps: paused.consumed_steps,
                detail: format!("baseline hit gap ({}) while paused ended {:?}", bg.detail, paused.outcome),
            });
        }
        (None, Some(pg)) => {
            let (category, cursor, random_id, position) = classify_paused_gap(pg);
            b.issue(AuditIssue {
                category,
                cursor,
                random_id,
                phase: None,
                position,
                after_steps: pg.after_steps,
                detail: pg.detail.clone(),
            });
        }
        (None, None) => {}
    }

    if baseline.gap.is_none()
        && matches!(
            baseline.outcome,
            OutcomeLabel::WrongAnchor | OutcomeLabel::Illegal | OutcomeLabel::Truncated | OutcomeLabel::Unknown
        )
    {
        has_baseline_gap = true;
        b.issue(AuditIssue {
            category: IssueCategory::BaselineGap,
            cursor: baseline.final_cursor,
            random_id: None,
            phase: None,
            position: TaskPosition { wave: baseline.final_wave, av: baseline.final_av, ..Default::default() },
            after_steps: baseline.consumed_steps,
            detail: format!("baseline stopped non-cleanly: {:?}", baseline.outcome),
        });
    }

    let paused_failed_differently = paused.gap.is_some()
        && !baseline.gap.as_ref().zip(paused.gap.as_ref()).is_some_and(|(x, y)| same_gap(x, y));
    let same_outcome = baseline.outcome == paused.outcome
        && baseline.score == paused.score
        && baseline.wrong_anchor == paused.wrong_anchor
        && baseline.detail == paused.detail
        && baseline.exhausted_next == paused.exhausted_next;

    if !paused_failed_differently {
        let pos = TaskPosition {
            wave: paused.final_wave.or(baseline.final_wave),
            av: paused.final_av.or(baseline.final_av),
            ..Default::default()
        };
        let cur = paused.final_cursor.or(baseline.final_cursor);
        if !same_outcome {
            b.issue(AuditIssue {
                category: IssueCategory::ResumeDivergence,
                cursor: cur,
                random_id: None,
                phase: None,
                position: pos.clone(),
                after_steps: paused.consumed_steps,
                detail: format!("outcome diverged: baseline={:?} paused={:?}", baseline.outcome, paused.outcome),
            });
        }
        for detail in session_diffs {
            b.issue(AuditIssue {
                category: IssueCategory::ResumeDivergence,
                cursor: cur,
                random_id: None,
                phase: None,
                position: pos.clone(),
                after_steps: paused.consumed_steps,
                detail,
            });
        }
    }

    let has_regression = b.issues.iter().any(|i| i.category != IssueCategory::BaselineGap);
    let verdict = if has_regression {
        AuditVerdict::Regression
    } else if has_baseline_gap {
        AuditVerdict::CleanWithBaselineGap
    } else {
        AuditVerdict::Clean
    };

    let crit_draws = baseline.draws.iter().filter(|d| d.id.kind == RandomKind::Crit).count();
    let first_issue = b
        .issues
        .iter()
        .find(|i| i.category != IssueCategory::BaselineGap)
        .or_else(|| b.issues.first())
        .cloned();
    let policy_draws = baseline.draws.iter().filter(|d| d.source != RandomSource::Natural).count();

    BranchAuditReport {
        schema_version: AUDIT_SCHEMA_VERSION,
        stage_id,
        seed,
        verdict,
        dynamic: DynamicAuditSummary {
            baseline: baseline.to_summary(),
            paused: paused.to_summary(),
            deterministic_no_draw: DeterministicNoDrawSummary {
                expected_crit: options.entry_controls.expected_crit,
                round_robin_all: options.entry_controls.round_robin_all,
                total_damage_hits: baseline.damage_hits,
                expected_crit_hits: baseline.expected_crit_hits,
                crit_draws,
                deterministic_no_draw_hits: baseline
                    .damage_hits
                    .saturating_sub(baseline.expected_crit_hits)
                    .saturating_sub(crit_draws),
                first_zero_crit: paused.first_zero_crit,
                policy_draws,
                single_outcome_draws,
                continuous_draws,
            },
            by_kind: b.by_kind,
            by_phase: b.by_phase,
            immutability_checks: paused.immutability_checks,
            first_issue,
            issues: b.issues,
        },
        static_reachability,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_id(kind: RandomKind, ability: &str, path: &[usize]) -> RandomId {
        RandomId {
            kind,
            wave: 1,
            turn: 1,
            attack: 10,
            actor: "UID_1501".into(),
            spawn: 1,
            ability: ability.into(),
            path: path.to_vec(),
            target: Some("Monster_1".into()),
            target_spawn: 5,
            occurrence: 0,
        }
    }

    fn cand(value: &str, probability: f64) -> RandomCandidate {
        RandomCandidate { value: value.into(), probability }
    }

    fn event(id: RandomId, cursor: u64, candidates: Vec<RandomCandidate>, selected: usize, source: RandomSource) -> RandomEvent {
        RandomEvent { id, cursor, candidates, selected, source, continuous: None }
    }

    fn stop_for(ev: &RandomEvent) -> CapturedStop {
        CapturedStop {
            point: RandomPoint { id: ev.id.clone(), cursor: ev.cursor, candidates: ev.candidates.clone() },
            draws_before_stop: ev.cursor as usize,
            after_steps: 1,
            phase: DrawPhase::PlayerAction,
            position: TaskPosition::from_id(&ev.id),
        }
    }

    fn synth(draws: Vec<RandomEvent>, stops: Vec<CapturedStop>) -> ExecutedRun {
        let n = draws.len();
        ExecutedRun {
            outcome: OutcomeLabel::Victory,
            consumed_steps: 2,
            total_steps: 2,
            draw_meta: vec![(1, DrawPhase::PlayerAction); n],
            damage_hits: n,
            final_av: Some(12.5),
            final_wave: Some(1),
            final_cursor: Some(n as u64),
            draws,
            stops,
            ..Default::default()
        }
    }

    #[test]
    fn validate_candidates_handles_valid_single_outcome_and_malformed() {
        let crit = sample_id(RandomKind::Crit, "Ab", &[0]);
        assert!(validate_candidates(&crit, &[cand("true", 0.75), cand("false", 0.25)], Some(0)).is_none());
        assert!(validate_candidates(&crit, &[cand("true", 1e-18), cand("false", 1.0)], Some(1)).is_none());
        assert!(validate_candidates(&crit, &[cand("true", 1e-18), cand("false", 1.0)], Some(0)).is_none());
        assert!(validate_candidates(&crit, &[cand("true", 1.0_f64.next_down()), cand("false", 1.0 - 1.0_f64.next_down())], Some(0)).is_none());
        assert!(validate_candidates(&crit, &[cand("true", 1.0), cand("false", 0.0)], Some(0)).is_some());
        assert!(validate_candidates(&crit, &[cand("true", 0.0), cand("false", 1.0)], Some(1)).is_some());
        assert!(validate_candidates(&crit, &[cand("true", 1e-10), cand("false", 1.0)], Some(1)).is_some());
        assert!(validate_candidates(&crit, &[cand("true", 0.5), cand("true", 0.5)], Some(0)).is_some());

        let rc = sample_id(RandomKind::RandomConfig, "Gluttony", &[0, 0, 0, 2]);
        let single = [cand("0", 0.0), cand("1", 1.0)];
        assert!(validate_candidates(&rc, &single, Some(1)).is_none());
        assert!(validate_candidates(&rc, &single, Some(0)).is_some());
        assert!(validate_candidates(&rc, &[cand("a", 0.4), cand("b", 0.4)], Some(0)).is_some());
    }

    #[test]
    fn uncaught_draw_reports_exact_cursor_and_task() {
        let d0 = event(sample_id(RandomKind::Crit, "AbCrit", &[1, 2]), 0, vec![cand("true", 0.5), cand("false", 0.5)], 0, RandomSource::Natural);
        let d1 = event(sample_id(RandomKind::Bounce, "AbBounce", &[3, 0]), 1, vec![cand("M1", 0.5), cand("M2", 0.5)], 1, RandomSource::Natural);
        let r = build_report(30512022, 71, BranchAuditOptions::default(), synth(vec![d0.clone(), d1.clone()], vec![]), synth(vec![d0.clone(), d1.clone()], vec![stop_for(&d0)]), vec![], None);
        assert_eq!((r.verdict, r.exit_code(false)), (AuditVerdict::Regression, 1));
        assert_eq!(r.kind_stats(RandomKind::Crit).unwrap().paused, 1);
        assert_eq!(r.kind_stats(RandomKind::Bounce).unwrap().uncaught, 1);
        let first = r.dynamic.first_issue.as_ref().unwrap();
        assert_eq!((first.category, first.cursor, first.random_id.as_ref()), (IssueCategory::UncaughtDraw, Some(1), Some(&d1.id)));
        assert_eq!((first.position.ability.as_deref(), first.position.path.as_slice()), (Some("AbBounce"), &[3, 0][..]));
    }

    #[test]
    fn resume_divergence_and_session_diff_are_caught() {
        let base_draw = event(sample_id(RandomKind::RandomConfig, "AbCfg", &[0, 2]), 0, vec![cand("0", 0.4), cand("1", 0.6)], 0, RandomSource::Natural);
        let mut paused_draw = base_draw.clone();
        paused_draw.selected = 1;
        let r = build_report(
            30128041,
            117,
            BranchAuditOptions::default(),
            synth(vec![base_draw.clone()], vec![]),
            synth(vec![paused_draw], vec![stop_for(&base_draw)]),
            vec!["damage[0] diverged between baseline and paused".into()],
            None,
        );
        assert_eq!(r.verdict, AuditVerdict::Regression);
        assert_eq!(r.kind_stats(RandomKind::RandomConfig).unwrap().issues, 1);
        assert!(r.dynamic.issues.iter().any(|i| i.detail.contains("damage[0] diverged")));
    }

    #[test]
    fn expected_crit_and_policy_draws_are_clean() {
        let rr = event(sample_id(RandomKind::Bounce, "AbBounce", &[0]), 0, vec![cand("M1", 0.5), cand("M2", 0.5)], 0, RandomSource::RoundRobin);
        let mut base = synth(vec![rr], vec![]);
        base.damage_hits = 12;
        base.expected_crit_hits = 8;
        let r = build_report(
            30128021,
            117,
            BranchAuditOptions {
                entry_controls: EntryControls { expected_crit: true, round_robin_all: true },
                include_static: false,
                check_fork_immutability: false,
            },
            base.clone(),
            base,
            vec![],
            None,
        );
        assert_eq!(r.verdict, AuditVerdict::Clean);
        assert_eq!((r.dynamic.deterministic_no_draw.expected_crit_hits, r.dynamic.deterministic_no_draw.deterministic_no_draw_hits), (8, 4));
        assert_eq!((r.kind_stats(RandomKind::Bounce).unwrap().policy, r.kind_stats(RandomKind::Bounce).unwrap().uncaught), (1, 0));
    }

    #[test]
    fn baseline_gap_vs_paused_failure_and_non_clean_stop() {
        let gap = GapSummary {
            source: "advance_strict_until".into(),
            detail: "unknown traversal order".into(),
            after_steps: 35,
            random_cursor: Some(386),
            position: TaskPosition { wave: Some(2), turn: Some(6), action: Some(44), ..Default::default() },
            pending_random: None,
            unresolved_target: None,
            data_sources: BTreeMap::new(),
        };
        let mut base = synth(vec![], vec![]);
        base.outcome = OutcomeLabel::Unknown;
        base.gap = Some(gap.clone());
        let r1 = build_report(30128121, 117, BranchAuditOptions::default(), base.clone(), base, vec![], None);
        assert_eq!((r1.verdict, r1.exit_code(true), r1.exit_code(false)), (AuditVerdict::CleanWithBaselineGap, 2, 0));

        let mut p_fail = synth(vec![], vec![]);
        p_fail.outcome = OutcomeLabel::Unknown;
        p_fail.gap = Some(gap);
        let r2 = build_report(30128121, 117, BranchAuditOptions::default(), synth(vec![], vec![]), p_fail, vec![], None);
        assert_eq!((r2.verdict, r2.exit_code(false)), (AuditVerdict::Regression, 1));

        let mut trunc = synth(vec![], vec![]);
        trunc.outcome = OutcomeLabel::Truncated;
        let r3 = build_report(30128121, 117, BranchAuditOptions::default(), trunc.clone(), trunc, vec![], None);
        assert_eq!((r3.verdict, r3.exit_code(true)), (AuditVerdict::CleanWithBaselineGap, 2));
    }

    #[test]
    fn continuous_sample_native_validation_and_paused_stop_contract() {
        let sample = ContinuousSample { min: 0.0, max: 1.0, value: 0.25 };
        let mut draw = event(sample_id(RandomKind::SetDynamicValueByRandom, "AbDyn", &[2]), 0, vec![cand("0.25", 0.0)], 0, RandomSource::Natural);
        draw.continuous = Some(sample.clone());
        assert!(validate_continuous_sample(&draw, &sample).is_none());
        assert!(validate_continuous_sample(&draw, &ContinuousSample { min: 0.0, max: 1.0, value: 1.0 }).is_some());
        let mut wrong_kind = draw.clone();
        wrong_kind.id.kind = RandomKind::Crit;
        assert!(validate_continuous_sample(&wrong_kind, &sample).is_some());
        let mut wrong_val = draw.clone();
        wrong_val.candidates[0].value = "0.5".into();
        assert!(validate_continuous_sample(&wrong_val, &sample).is_some());
        let mut forced = draw.clone();
        forced.source = RandomSource::Forced;
        assert!(validate_continuous_sample(&forced, &sample).is_some());

        let mut p_stop = synth(vec![], vec![]);
        p_stop.outcome = OutcomeLabel::Unknown;
        p_stop.gap = Some(GapSummary {
            source: "advance_strict_until".into(),
            detail: "continuous range is not exactly enumerable: [0, 1)".into(),
            after_steps: 1,
            random_cursor: Some(0),
            position: TaskPosition::default(),
            pending_random: None,
            unresolved_target: None,
            data_sources: BTreeMap::new(),
        });
        let r = build_report(30128021, 117, BranchAuditOptions::default(), synth(vec![draw.clone()], vec![]), p_stop, vec![], None);
        let kc = r.kind_stats(RandomKind::SetDynamicValueByRandom).unwrap();
        assert_eq!((r.verdict, kc.continuous, kc.uncaught, kc.issues), (AuditVerdict::Regression, 1, 0, 1));
        assert_eq!(r.dynamic.first_issue.as_ref().unwrap().category, IssueCategory::UnsupportedPause);

        let r_uncaught = build_report(30128021, 117, BranchAuditOptions::default(), synth(vec![draw.clone()], vec![]), synth(vec![draw], vec![]), vec![], None);
        assert_eq!(r_uncaught.dynamic.first_issue.as_ref().unwrap().category, IssueCategory::UncaughtDraw);
    }

    #[test]
    fn static_classifier_covers_alias_shuffle_suffix_and_retarget_list() {
        let mut by_kind = BTreeMap::new();
        for (short, val) in [
            ("RetargetList", serde_json::json!({ "ByRandom": true })),
            ("RetargetList", serde_json::json!({ "ByRandom": false })),
            ("TargetAlias", serde_json::json!({ "Alias": "ParamEntityList.Shuffle" })),
            ("TargetAlias", serde_json::json!({ "Alias": "AllLightTeam.Shuffle.Select1" })),
            ("TargetAlias", serde_json::json!({ "Alias": "AllEnemy.RemoveServant.Shuffle" })),
            ("TargetAlias", serde_json::json!({ "Alias": "TauntOrRandomEnemy.RemoveServant" })),
        ] {
            record_static_kinds(short, val.as_object().unwrap(), &mut by_kind);
        }
        assert_eq!(by_kind.get("Retarget").copied(), Some(2));
        assert_eq!(by_kind.get("TargetShuffle").copied(), Some(3));

        let (mut t, mut m, mut a, mut unexp) =
            (FxHashSet::default(), FxHashSet::default(), FxHashSet::default(), 0usize);
        let dyn_ref = serde_json::json!({ "Alias": { "IsDynamic": true } });
        collect_static_refs("TargetAlias", dyn_ref.as_object().unwrap(), &mut t, &mut m, &mut a, &mut unexp);
        assert_eq!(unexp, 1);
    }
}
