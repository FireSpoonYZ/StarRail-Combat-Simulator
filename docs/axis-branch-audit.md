# Native Random-Branch Coverage Audit (`axis_branch_audit`)

Repeatable Rust native-track audit (`hsr_kernel::axis::coverage`) that runs the same `(BattleInput, steps, seed, EntryControls)` twice:

1. **Uncontrolled baseline**: `Session::from_prepared_with_controls` (native entry + playback, no pause switches).
2. **Pre-entry all-kinds-paused**: `Session::from_prepared_before_entry` with all 7 `Session::pause_*` toggles enabled before the first entry callback (`Bounce`, `Crit`, `RandomConfig`, `ByRandomChance`, `EnemyTarget`, `ModifierChance`, `Retarget`), releasing every `Boundary::Chance(point)` naturally via `resolve_random(&point.id, None)`.

Both runs are compared natively on outcomes, consumed steps, every actual draw (`cursor`, `RandomId`, `candidates`, `selected`, `source`, `continuous`), receipts, turns, damage, BP, auto-ultras, target selections, non-audit controls, and final `Snapshot`.

## Fast vs Strict Commands

Set `HSR_AXIS_DATA` to the fixed 4.8.0 data directory (default: `target/tbg-480`):

```bash
export HSR_AXIS_DATA=D:/project/starrail-battle-engine/target/tbg-480

# Fast self-contained regression (no 4.8.0 data needed)
mise exec -- cargo test --offline --locked -p hsr_kernel --lib axis::coverage
mise exec -- cargo test --offline --locked -p hsr_kernel --test axis_branch_audit

# Fast CLI audit (skip bounded static hint + fork immutability probes, summary only)
mise exec -- cargo run --offline --locked -p hsr_kernel --example axis_branch_audit -- \
  --recording PATH/recording.json --no-static --no-immutability --summary-only

# Strict CLI audit (default: includes static hint + fork immutability probes; exits 2 on baseline gaps)
mise exec -- cargo run --offline --locked -p hsr_kernel --example axis_branch_audit -- \
  --recording PATH/recording.json
mise exec -- cargo run --offline --locked -p hsr_kernel --example axis_branch_audit -- \
  --config crates/hsr_kernel/examples/axis480-peak-12-extreme-max.json \
  --seed 71 --expected-crit --round-robin-all

# Built-in real 4.8.0 suite (+ optional external feedback recordings)
mise exec -- cargo run --offline --locked -p hsr_kernel --example axis_branch_audit -- \
  --suite --feedback-dir ../starrail/planner480/target/engine-feedback-480

# Same suite allowing known baseline gaps (still exits 1 on any paused regression)
mise exec -- cargo run --offline --locked -p hsr_kernel --example axis_branch_audit -- \
  --suite --feedback-dir ../starrail/planner480/target/engine-feedback-480 --allow-baseline-gap

# Full self-contained 4.8.0 integration tests (no dependency on planner480/target)
mise exec -- cargo test --offline --locked -p hsr_kernel --test axis_branch_audit -- --include-ignored --test-threads=1
```

When `--feedback-dir DIR` or `--recording PATH` is supplied, missing directories or files fail immediately with exit code `3`.

## Exit Codes

| Code | Verdict / Meaning |
|---:|---|
| `0` | `Clean` (or `CleanWithBaselineGap` only when `--allow-baseline-gap` is passed) |
| `1` | `Regression`: uncaught draw, unsupported kind/pause, candidate error, paused-only failure, fork immutability violation, or resume divergence |
| `2` | `CleanWithBaselineGap` in strict default mode: both runs hit the exact same baseline gap or non-clean replay stop (`WrongAnchor` / `Illegal` / `Truncated`) with 0 paused regressions |
| `3` | CLI usage, I/O, or JSON decode error |

## Report Scope & Interpretation Rules

`stdout` emits machine-readable JSON (`BranchAuditReport` or `SuiteReport`); `stderr` emits one concise summary line per case. Coverage is never reduced to a single percentage.

- **Native phase partition (`dynamic.byPhase`)**: classified strictly from `Session` boundaries (`Entry` during pre-advance entry, `PlayerAction` inside `submit` / incomplete `Receipt`, `WaveTransition` on wave advance, `Auto` for other automatic execution).
- **Per-kind breakdown (`dynamic.byKind`)**: covers all 10 `RandomKind` variants with `pauseControl` mapping (`TargetShuffle`/`RandomSelectInTargetList` → `Retarget`, `SetDynamicValueByRandom` → `RandomConfig`) and dynamic counters only (never conflated with static site counts).
- **0/1 deterministic no-draw, `expected_crit`, and `round_robin_all`**: deterministic 0/1 hits and `expected_crit` ordinary hits do not draw RNG and are counted in `deterministicNoDraw`, not missed draws; `RandomSource::RoundRobin` draws are verified for baseline/paused equivalence under `baselinePolicy`.
- **Single-outcome vs malformed candidates**: legal single-outcome draws (`sum == 1.0`, selected probability `> 0.0`) pass under `singleOutcomeNatural`; empty, non-finite, out-of-range, duplicate-value, sum ≠ 1, selected-zero, or 0/1 boolean draws fail as `CandidateError`.
- **Continuous non-enumerable draws (`RandomEvent.continuous`)**: validated natively via `ContinuousSample` (`Natural`/`Script`, `min <= value < max`, single zero-probability placeholder, `selected_candidate().is_none()`). Pausing on a continuous range must halt before draw (`UnsupportedPause`, `ContinuousNonEnumerable`) rather than silently drawing (`UncaughtDraw`) or failing as `CandidateError`.
- **Non-clean stops & prefix runs**: `WrongAnchor`, `Illegal`, and `Truncated` never return `Clean` (strict exit `2`); `Exhausted` explicitly marks a valid prefix audit, not full-battle victory.
- **Bounded static hint (`staticReachability`)**: uses `AbilityIndex::traversal()` + `visit_tasks` with `bounded: true` and `unexpandedDynamicRefs`; it is an indexed hint only, never a claim of complete static coverage, and consumes zero RNG.
- **Non-consumption guarantee**: `audit_prepared_branch_coverage`, `scan_static_random_sites`, and `probe_paused_immutability` take shared immutable references (`&PreparedBattle` / `&Session`) and never mutate or consume the caller's world.
