use super::{Boundary, Gap, Session, Step};
use crate::axis::{BattleInput, PreparedBattle};
use crate::simulator::strict::{Anchor, Reject};
use crate::stage::modes::{ModeScore, NativeOutcome};
use hsr_data::GameDataLoader;
use serde::Serialize;
use std::collections::HashSet;
use std::sync::Mutex;
use std::thread;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub enum Outcome<'cfg> {
    Victory(ModeScore),
    EarlyVictory(ModeScore),
    Defeat(ModeScore),
    WrongAnchor { expected: Anchor, actual: Anchor },
    Illegal { step: Step, reason: String },
    Exhausted { next: Anchor },
    Truncated,
    Unknown(Box<Gap<'cfg>>),
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Summary<'cfg> {
    pub seed: u64,
    pub consumed: usize,
    /// A v1 diagnostic cannot establish the provenance of the original inputs.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub legacy_diagnostic: bool,
    /// Supplied and validated history, never inferred from extreme-mode credit.
    pub active_knight_stars: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history_gap: Option<String>,
    pub outcome: Outcome<'cfg>,
}

fn check_sources(axis: &[Step], legacy: bool) -> Result<(), String> {
    if let Some(i) = axis
        .iter()
        .position(|s| s.anchor.source.is_none() != legacy)
    {
        return Err(if legacy {
            format!(
                "step {}: legacy diagnosis requires only source-free anchors",
                i + 1
            )
        } else {
            format!(
                "step {}: missing source anchor; v1 inputs are diagnostic only",
                i + 1
            )
        });
    }
    Ok(())
}

impl<'cfg> Session<'cfg> {
    fn play_fixed(&mut self, axis: &[Step], legacy: bool) -> Outcome<'cfg> {
        if let Err(e) = self.sim.world.require_natural_rng() {
            return Outcome::Unknown(self.gap("require_natural_rng", e, None));
        }
        loop {
            let next = axis.get(self.prefix.len());
            match self.advance() {
                Boundary::Terminal(score) => {
                    return match score.outcome() {
                        NativeOutcome::Win if next.is_some() => Outcome::EarlyVictory(score),
                        NativeOutcome::Win => Outcome::Victory(score),
                        NativeOutcome::Loss => Outcome::Defeat(score),
                    }
                }
                Boundary::Chance(_) => {
                    return Outcome::Unknown(self.gap(
                        "require_natural_rng",
                        "unexpected controlled draw during natural review".into(),
                        None,
                    ));
                }
                Boundary::Truncated => return Outcome::Truncated,
                Boundary::Unknown(gap) => return Outcome::Unknown(gap),
                Boundary::Decision(d) => {
                    let Some(step) = next else {
                        return Outcome::Exhausted { next: d.anchor };
                    };
                    // Only legacy diagnosis may supply the missing source. The original seven
                    // coordinates and the original command still go through strict submission.
                    let mut upgraded;
                    let input = if legacy {
                        upgraded = step.clone();
                        upgraded.anchor.source = d.anchor.source.clone();
                        &upgraded
                    } else {
                        step
                    };
                    match self.submit(input) {
                        Ok(_) | Err(Reject::Gap(_)) => continue, // next boundary includes any latched gap
                        Err(Reject::WrongAnchor) => {
                            return Outcome::WrongAnchor {
                                expected: step.anchor.clone(),
                                actual: d.anchor,
                            }
                        }
                        Err(Reject::Illegal(reason)) => {
                            return Outcome::Illegal {
                                step: step.clone(),
                                reason,
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Rebuild one run for inspection. No mutable search state or random controls are accepted.
pub fn replay_axis<'cfg>(
    config: &'cfg BattleInput,
    loader: &mut GameDataLoader,
    axis: &[Step],
    seed: u64,
) -> (Summary<'cfg>, Option<Session<'cfg>>) {
    run_axis(config, loader, axis, seed, false)
}

/// Diagnose a source-free v1 recording, never a holdout review. Only migrate the complete
/// accepted prefix on the original recording seed; freeze it before strict verification.
pub fn diagnose_legacy_axis<'cfg>(
    config: &'cfg BattleInput,
    loader: &mut GameDataLoader,
    axis: &[Step],
    recording_seed: u64,
) -> (Summary<'cfg>, Option<Session<'cfg>>) {
    run_axis(config, loader, axis, recording_seed, true)
}

fn run_axis<'cfg>(
    config: &'cfg BattleInput,
    loader: &mut GameDataLoader,
    axis: &[Step],
    seed: u64,
    legacy_diagnostic: bool,
) -> (Summary<'cfg>, Option<Session<'cfg>>) {
    let built = check_sources(axis, legacy_diagnostic)
        .map_err(|detail| {
            Gap::before_battle(
                config,
                loader.ability_index.as_deref(),
                seed,
                "axis::session::check_sources",
                detail,
            )
        })
        .and_then(|_| Session::new(config, loader, seed));
    play_session(built, axis, legacy_diagnostic)
}

fn play_session<'cfg>(
    built: Result<Session<'cfg>, Box<Gap<'cfg>>>,
    axis: &[Step],
    legacy_diagnostic: bool,
) -> (Summary<'cfg>, Option<Session<'cfg>>) {
    match built {
        Ok(mut session) => {
            let outcome = session.play_fixed(axis, legacy_diagnostic);
            let consumed = session.prefix.len();
            (
                Summary {
                    seed: session.seed,
                    consumed,
                    legacy_diagnostic,
                    active_knight_stars: session.judge.active_knight_stars(),
                    history_gap: session.judge.history_gap().map(str::to_owned),
                    outcome,
                },
                Some(session),
            )
        }
        Err(gap) => (
            Summary {
                seed: gap.seed,
                consumed: 0,
                legacy_diagnostic,
                active_knight_stars: None,
                history_gap: None,
                outcome: Outcome::Unknown(gap),
            },
            None,
        ),
    }
}

fn check_verification(
    axis: &[Step],
    search_seeds: &[u64],
    verification_seeds: &[u64],
) -> Result<(), String> {
    check_sources(axis, false)?;
    if verification_seeds.is_empty() {
        return Err("no verification seeds".into());
    }
    let mut used: HashSet<_> = search_seeds.iter().copied().collect();
    for &seed in verification_seeds {
        if !used.insert(seed) {
            return Err(format!("reused search or verification seed: {seed}"));
        }
    }
    Ok(())
}

/// Validate the entire holdout set before running anything. Unknown runs stay in their original slots.
/// Multi-seed reviews prepare once. Use [`PreparedBattle::verify_axis`] to reuse that work across batches.
pub fn verify_axis<'cfg>(
    config: &'cfg BattleInput,
    loader: &mut GameDataLoader,
    axis: &[Step],
    search_seeds: &[u64],
    verification_seeds: &[u64],
) -> Result<Vec<Summary<'cfg>>, String> {
    check_verification(axis, search_seeds, verification_seeds)?;
    if let &[seed] = verification_seeds {
        return Ok(vec![
            play_session(Session::new(config, loader, seed), axis, false).0,
        ]);
    }
    match config.prepare(loader) {
        Ok(prepared) => Ok(prepared.verify_checked(axis, verification_seeds)),
        Err(detail) => Ok(verification_seeds
            .iter()
            .map(|&seed| {
                let gap = Gap::before_battle(
                    config,
                    loader.ability_index.as_deref(),
                    seed,
                    "BattleInput::build_with_judge",
                    detail.clone(),
                );
                play_session(Err(gap), axis, false).0
            })
            .collect()),
    }
}

impl<'cfg> PreparedBattle<'cfg> {
    /// Repeat a strict review on the same prepared input. No live world or controls are reused.
    /// At most 16 workers including the caller; small batches, single-core and Wasm run serially.
    pub fn verify_axis(
        &self,
        axis: &[Step],
        search_seeds: &[u64],
        verification_seeds: &[u64],
    ) -> Result<Vec<Summary<'cfg>>, String> {
        check_verification(axis, search_seeds, verification_seeds)?;
        Ok(self.verify_checked(axis, verification_seeds))
    }

    fn verify_checked(&self, axis: &[Step], seeds: &[u64]) -> Vec<Summary<'cfg>> {
        let review = |prepared: &Self, seed| {
            play_session(Session::from_prepared(prepared, seed), axis, false).0
        };
        let workers = if cfg!(target_family = "wasm") || seeds.len() < 4 {
            1
        } else {
            thread::available_parallelism()
                .map_or(1, |n| n.get())
                .min(16)
                .min(seeds.len() / 2)
        };
        if workers == 1 {
            return seeds.iter().map(|&seed| review(self, seed)).collect();
        }

        // Hand out disjoint output slots, not worlds. Only the next job needs the lock.
        let mut rows = vec![None; seeds.len()];
        let jobs = Mutex::new(seeds.iter().zip(&mut rows));
        let work = |prepared: &Self| loop {
            let Some((&seed, slot)) = jobs.lock().unwrap().next() else {
                break;
            };
            *slot = Some(review(prepared, seed));
        };
        thread::scope(|scope| {
            for _ in 1..workers {
                let prepared = self.clone();
                let work = &work;
                if thread::Builder::new()
                    .stack_size(32 * 1024 * 1024)
                    .spawn_scoped(scope, move || work(&prepared))
                    .is_err()
                {
                    break; // The caller and any already-started workers drain the same queue.
                }
            }
            work(self);
        });
        rows.into_iter().map(Option::unwrap).collect()
    }
}
