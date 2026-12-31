//! Live, strict scheduling and fixed-axis review. No target selection or policy lives here.

mod checkpoint;
mod observe;
mod player;
mod replay;
#[cfg(test)]
mod tests;

pub use observe::{DamageTrace, Modifier, Snapshot, Trace, Unit};
pub use player::{PlayerAnchor, PlayerMarker, PlayerStep, PlayerUnit, PlayerView};
pub use replay::{diagnose_legacy_axis, replay_axis, verify_axis, Outcome, Summary};

use super::{setup::PendingEntry, BattleInput, PreparedBattle};
use crate::damage::CritMode;
use crate::simulator::strict::{Advance, Anchor, Command, Decision, Receipt, Reject};
use crate::simulator::TurnSimulator;
use crate::sp::SPRecord;
use crate::stage::modes::{ModeJudge, ModeScore};
use crate::vm::history::History;
use crate::vm::random::{
    RandomEvent, RandomId, RandomKind, RandomPoint, RandomSource, UnresolvedTarget, ZeroCrit,
};
use crate::vm::world::Shared;
use hsr_data::{AbilityIndex, GameDataLoader};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub anchor: Anchor,
    pub command: Command,
}

/// Optional exploration controls applied before the first entry callback.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EntryControls {
    pub expected_crit: bool,
    pub round_robin_all: bool,
}

/// Successful exploration settings, separate from player inputs and committed VM draws.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Control {
    Force {
        id: RandomId,
        value: String,
    },
    Script(Vec<f64>),
    RoundRobinBounces(Option<String>),
    RoundRobinActors(Vec<String>),
    RoundRobinAll(bool),
    /// From before entry callbacks, for the entire session including forks.
    ExpectedCrit,
    AuditDeterministicCrit,
    PauseResumable(bool),
    Pause {
        kind: RandomKind,
        enabled: bool,
    },
    Finish,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ControlChange {
    pub after_steps: usize,
    pub tasks: u64,
    pub random_cursor: u64,
    pub decision: Option<Anchor>,
    pub pending: Option<RandomId>,
    pub control: Control,
}

/// The exact accepted prefix is distinct from a command rejected during execution.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Gap<'cfg> {
    pub config: &'cfg BattleInput,
    pub seed: u64,
    pub prefix: Vec<Step>,
    pub attempted: Option<Step>,
    pub source: &'static str,
    pub detail: String,
    pub event: Option<Event>,
    pub data_sources: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub controls: Vec<ControlChange>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining_random_script: Option<usize>,
    pub controlled_draws: Vec<RandomEvent>,
    pub pending_random: Option<RandomPoint>,
    pub unresolved_target: Option<UnresolvedTarget>,
}

// The VM reports symbolic names, not file paths. Resolve only exact names present in its error.
fn data_sources(index: &AbilityIndex, detail: &str) -> BTreeMap<String, String> {
    detail
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter_map(|symbol| {
            let file = index.symbol_sources.get(symbol).or_else(|| {
                index
                    .ability_modifier_sources
                    .get(symbol)
                    .map(|(_, file)| file)
            })?;
            Some((symbol.to_owned(), file.clone()))
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub wave: i32,
    pub turn: i64,
    pub action: u64,
    pub av: f64,
    pub actor: Option<String>,
    pub skill_actor: String,
    pub skill: String,
    pub tasks: u64,
    pub random_cursor: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub enum Boundary<'cfg> {
    Decision(Decision),
    Chance(RandomPoint),
    Terminal(ModeScore),
    Truncated,
    Unknown(Box<Gap<'cfg>>),
}

/// A fork owns the complete mutable kernel state, including suspended continuations.
#[derive(Clone)]
pub struct Session<'cfg> {
    config: &'cfg BattleInput,
    seed: u64,
    sim: Box<TurnSimulator>,
    entry: Option<Box<PendingEntry>>,
    judge: Arc<ModeJudge>,
    index: Arc<AbilityIndex>,
    prefix: History<Step>,
    receipts: History<Receipt>,
    controls: History<ControlChange>,
    bp: Shared<Vec<SPRecord>>,
    stopped: Option<Arc<Boundary<'cfg>>>,
}

impl<'cfg> Gap<'cfg> {
    fn before_battle(
        config: &'cfg BattleInput,
        index: Option<&AbilityIndex>,
        seed: u64,
        source: &'static str,
        detail: String,
    ) -> Box<Self> {
        Box::new(Self {
            config,
            seed,
            prefix: vec![],
            attempted: None,
            source,
            data_sources: index
                .map(|index| data_sources(index, &detail))
                .unwrap_or_default(),
            detail,
            event: None,
            controls: vec![],
            remaining_random_script: None,
            controlled_draws: vec![],
            pending_random: None,
            unresolved_target: None,
        })
    }
}

impl<'cfg> Session<'cfg> {
    pub fn new(
        config: &'cfg BattleInput,
        loader: &mut GameDataLoader,
        seed: u64,
    ) -> Result<Self, Box<Gap<'cfg>>> {
        Self::new_with_controls(config, loader, seed, EntryControls::default())
    }

    /// Exploration only, from the first entry effect. Ordinary hits use expected damage
    /// without a draw. Critical triggers and local HP thresholds can still draw or pause.
    /// Replay from scratch with native RNG to check kills, phase timing and the outcome.
    pub fn new_expected(
        config: &'cfg BattleInput,
        loader: &mut GameDataLoader,
        seed: u64,
    ) -> Result<Self, Box<Gap<'cfg>>> {
        Self::new_with_controls(
            config,
            loader,
            seed,
            EntryControls {
                expected_crit: true,
                ..Default::default()
            },
        )
    }

    pub fn new_with_controls(
        config: &'cfg BattleInput,
        loader: &mut GameDataLoader,
        seed: u64,
        controls: EntryControls,
    ) -> Result<Self, Box<Gap<'cfg>>> {
        let built = config
            .prepare(loader)
            .and_then(|p| p.build_controlled(seed, controls));
        Self::from_build(config, loader.ability_index.as_ref(), seed, built, controls)
    }

    /// Exploration only: install controls before the first entry callback. Entry effects
    /// and any resulting gaps are reported by `advance`, unlike the eager constructors.
    pub fn new_before_entry(
        config: &'cfg BattleInput,
        loader: &mut GameDataLoader,
        seed: u64,
        controls: EntryControls,
    ) -> Result<Self, Box<Gap<'cfg>>> {
        let prepared = config.prepare(loader);
        Self::before_entry(config, loader.ability_index.as_ref(), prepared, seed, controls)
    }

    /// Like [`Self::new_before_entry`], reusing an immutable pre-entry setup.
    pub fn from_prepared_before_entry(
        prepared: &PreparedBattle<'cfg>,
        seed: u64,
        controls: EntryControls,
    ) -> Result<Self, Box<Gap<'cfg>>> {
        Self::before_entry(prepared.config, Some(&prepared.index), Ok(prepared.clone()), seed, controls)
    }

    fn before_entry(
        config: &'cfg BattleInput,
        index: Option<&Arc<AbilityIndex>>,
        prepared: Result<PreparedBattle<'cfg>, String>,
        seed: u64,
        controls: EntryControls,
    ) -> Result<Self, Box<Gap<'cfg>>> {
        let mut entry = None;
        let built = prepared.and_then(|p| {
            let (sim, judge, pending) = p.before_entry(seed, controls)?;
            entry = Some(pending);
            Ok((sim, judge))
        });
        let mut session = Self::from_build(config, index, seed, built, controls)?;
        session.entry = entry;
        Ok(session)
    }

    /// Build one battle and synchronously release the loader, including on setup failure.
    /// Pair with [`hsr_data::ExcelTables::compact`] to also reduce the initial loading peak.
    /// With an exclusive index only registered skills, all globals and all sources remain;
    /// an external `Arc` or `Weak` keeps the full index. Use [`Self::new`] to reuse a loader.
    pub fn new_compact(
        config: &'cfg BattleInput,
        mut loader: GameDataLoader,
        seed: u64,
    ) -> Result<Self, Box<Gap<'cfg>>> {
        let mut setup_only = AbilityIndex::default();
        let built = config.build_compact_with_judge(&mut loader, seed, &mut setup_only);
        let session = Self::from_build(
            config,
            loader.ability_index.as_ref(),
            seed,
            built,
            EntryControls::default(),
        );
        // Reuse the loader's parallel release only after entry and any Gap have finished.
        if !setup_only.abilities.is_empty() {
            loader.ability_index = Some(setup_only.into());
        }
        loader.release();
        session
    }

    /// Start a fresh world, including seeded entry effects, without recompiling the setup.
    pub fn from_prepared(
        prepared: &PreparedBattle<'cfg>,
        seed: u64,
    ) -> Result<Self, Box<Gap<'cfg>>> {
        Self::from_prepared_with_controls(prepared, seed, EntryControls::default())
    }

    /// Like [`Self::new_expected`], reusing only the immutable pre-entry setup.
    pub fn from_prepared_expected(
        prepared: &PreparedBattle<'cfg>,
        seed: u64,
    ) -> Result<Self, Box<Gap<'cfg>>> {
        Self::from_prepared_with_controls(
            prepared,
            seed,
            EntryControls {
                expected_crit: true,
                ..Default::default()
            },
        )
    }

    pub fn from_prepared_with_controls(
        prepared: &PreparedBattle<'cfg>,
        seed: u64,
        controls: EntryControls,
    ) -> Result<Self, Box<Gap<'cfg>>> {
        Self::from_build(
            prepared.config,
            Some(&prepared.index),
            seed,
            prepared.clone().build_controlled(seed, controls),
            controls,
        )
    }

    fn from_build(
        config: &'cfg BattleInput,
        index: Option<&Arc<AbilityIndex>>,
        seed: u64,
        built: Result<(TurnSimulator, ModeJudge), String>,
        entry: EntryControls,
    ) -> Result<Self, Box<Gap<'cfg>>> {
        let mut controls = Vec::new();
        let initial = |control| ControlChange {
            after_steps: 0,
            tasks: 0,
            random_cursor: 0,
            decision: None,
            pending: None,
            control,
        };
        if entry.expected_crit {
            controls.push(initial(Control::ExpectedCrit));
        }
        if entry.round_robin_all {
            controls.push(initial(Control::RoundRobinAll(true)));
        }
        let gap = |detail| {
            let mut gap = Gap::before_battle(
                config,
                index.map(Arc::as_ref),
                seed,
                "BattleInput::build_with_judge",
                detail,
            );
            gap.controls = controls.clone();
            gap
        };
        let (mut sim, judge) = built.map_err(gap)?;
        let index = index
            .cloned()
            .ok_or_else(|| gap("missing ability index".into()))?;
        let session = Self {
            config,
            seed,
            bp: Shared::new(std::mem::take(&mut sim.world.sp.history)),
            sim: Box::new(sim),
            entry: None,
            judge: Arc::new(judge),
            index,
            prefix: History::default(),
            receipts: History::default(),
            controls: controls.into(),
            stopped: None,
        };
        let w = &session.sim.world;
        if let Some(detail) = Self::vm_error(&session.sim) {
            return Err(session.gap("BattleInput::build_with_judge", detail, None));
        }
        if w.crit_mode != CritMode::Sample
            || w.expects_ordinary_crits() != entry.expected_crit
            || w.free_run_rng_seed != Some(seed)
            || !w.strict_unknown_tasks
            || !w.native_challenge
            || !session.sim.manual_pause_on_insert
            || session.sim.manual_assist_ultra() != config.manual_assist_ultra
            || session.sim.auto_ult
            || w.auto_ult
        {
            return Err(session.gap(
                "BattleInput::build_with_judge",
                "requires seeded Sample RNG, native mode, strict tasks and manual windows".into(),
                None,
            ));
        }
        Ok(session)
    }

    // Some VM callbacks cannot propagate Result; check their error ledgers at every boundary.
    fn vm_error(sim: &TurnSimulator) -> Option<String> {
        sim.world
            .first_task_error()
            .map(str::to_owned)
            .or_else(|| sim.world.random_error())
            .or_else(|| {
                let tasks = &sim.world.unhandled_task_counts;
                (!tasks.is_empty()).then(|| format!("unhandled tasks: {tasks:?}"))
            })
    }

    fn gap(
        &self,
        source: &'static str,
        detail: String,
        attempted: Option<&Step>,
    ) -> Box<Gap<'cfg>> {
        let w = &self.sim.world;
        Box::new(Gap {
            config: self.config,
            seed: self.seed,
            prefix: self.prefix.to_vec(),
            attempted: attempted.cloned(),
            source,
            data_sources: data_sources(&self.index, &detail),
            detail,
            event: Some(Event {
                wave: w.current_wave,
                turn: w.current_turn_id,
                action: self.sim.action_seq,
                av: w.current_av,
                actor: w.current_turn_entity.clone(),
                skill_actor: w.current_skill_actor.clone(),
                skill: w.current_skill_name.clone(),
                tasks: w.task_count,
                random_cursor: w.random_cursor(),
            }),
            controls: self.controls.to_vec(),
            remaining_random_script: w.remaining_random_script(),
            pending_random: w.pending_random(),
            unresolved_target: w.unresolved_target(),
            controlled_draws: w
                .random_events()
                .into_iter()
                .filter(|e| e.source != RandomSource::Natural)
                .collect(),
        })
    }

    pub fn decision(&self) -> Option<&Decision> {
        if self.stopped.is_some() {
            None
        } else {
            self.sim.decision()
        }
    }

    pub fn prefix(&self) -> &[Step] {
        &self.prefix
    }

    fn record_control(&mut self, control: Control) {
        let w = &self.sim.world;
        self.controls.push(ControlChange {
            after_steps: self.prefix.len(),
            tasks: w.task_count,
            random_cursor: w.random_cursor(),
            decision: self.decision().map(|d| d.anchor.clone()),
            pending: w.pending_random().map(|p| p.id),
            control,
        });
    }

    /// Exploratory controls affect future draws only and are unavailable on a verified world.
    pub fn force_random(&mut self, id: RandomId, value: String) -> Result<(), String> {
        self.sim.world.force_random(id.clone(), value.clone())?;
        self.record_control(Control::Force { id, value });
        Ok(())
    }

    pub fn set_random_script(&mut self, rolls: Vec<f64>) -> Result<(), String> {
        self.sim.world.set_random_script(rolls.clone())?;
        self.record_control(Control::Script(rolls));
        Ok(())
    }

    pub fn finish_random_controls(&mut self) -> Result<(), String> {
        self.sim.world.finish_random_controls()?;
        if !self.controls.is_empty() {
            self.record_control(Control::Finish);
        }
        Ok(())
    }

    pub fn round_robin_bounces(&mut self, actor: Option<String>) -> Result<(), String> {
        self.sim.world.round_robin_bounces(actor.clone())?;
        self.record_control(Control::RoundRobinBounces(actor));
        Ok(())
    }

    pub fn round_robin_bounces_for(&mut self, actors: &[String]) -> Result<(), String> {
        self.sim.world.round_robin_bounces_for(actors)?;
        self.record_control(Control::RoundRobinActors(actors.to_vec()));
        Ok(())
    }

    /// Replace the previous rotation for future draws, including newly spawned casters.
    pub fn round_robin_all_bounces(&mut self, enabled: bool) -> Result<(), String> {
        self.sim.world.round_robin_all_bounces(enabled)?;
        self.record_control(Control::RoundRobinAll(enabled));
        Ok(())
    }

    /// Search only. Sample synchronous and continuous draws normally. Explicit
    /// per-kind pause switches still require complete coverage for strict audits.
    pub fn pause_resumable(&mut self, enabled: bool) -> Result<(), String> {
        self.sim.world.pause_resumable(enabled)?;
        self.record_control(Control::PauseResumable(enabled));
        Ok(())
    }

    pub fn pause_random_configs(&mut self, enabled: bool) -> Result<(), String> {
        self.sim.world.pause_random_configs(enabled)?;
        self.record_control(Control::Pause {
            kind: RandomKind::RandomConfig,
            enabled,
        });
        Ok(())
    }

    pub fn pause_random_chances(&mut self, enabled: bool) -> Result<(), String> {
        self.sim.world.pause_random_chances(enabled)?;
        self.record_control(Control::Pause {
            kind: RandomKind::ByRandomChance,
            enabled,
        });
        Ok(())
    }

    pub fn pause_modifier_chances(&mut self, enabled: bool) -> Result<(), String> {
        self.sim.world.pause_modifier_chances(enabled)?;
        self.record_control(Control::Pause {
            kind: RandomKind::ModifierChance,
            enabled,
        });
        Ok(())
    }

    pub fn pause_retargets(&mut self, enabled: bool) -> Result<(), String> {
        self.sim.world.pause_retargets(enabled)?;
        self.record_control(Control::Pause {
            kind: RandomKind::Retarget,
            enabled,
        });
        Ok(())
    }

    pub fn pause_enemy_targets(&mut self, enabled: bool) -> Result<(), String> {
        self.sim.world.pause_enemy_targets(enabled)?;
        self.record_control(Control::Pause {
            kind: RandomKind::EnemyTarget,
            enabled,
        });
        Ok(())
    }

    pub fn pause_bounces(&mut self, enabled: bool) -> Result<(), String> {
        self.sim.world.pause_bounces(enabled)?;
        self.record_control(Control::Pause {
            kind: RandomKind::Bounce,
            enabled,
        });
        Ok(())
    }

    pub fn pause_crits(&mut self, enabled: bool) -> Result<(), String> {
        self.sim.world.pause_crits(enabled)?;
        self.record_control(Control::Pause {
            kind: RandomKind::Crit,
            enabled,
        });
        Ok(())
    }

    /// Record the first eligible hit with zero critical chance, without adding a draw.
    pub fn audit_deterministic_crits(&mut self) -> Result<(), String> {
        if self.stopped.is_some() || self.entry.as_ref().is_none_or(|e| e.tail.ability.is_some())
            || self.sim.world.expects_ordinary_crits()
        {
            return Err("critical audit requires a pre-entry session without expected crits".into());
        }
        self.sim.world.audit_deterministic_crits()?;
        self.record_control(Control::AuditDeterministicCrit);
        Ok(())
    }

    pub fn first_zero_crit(&self) -> Option<ZeroCrit> {
        self.sim.world.first_zero_crit()
    }

    /// None selects the kernel's ordinary draw. Automatic continuations have no player receipt.
    pub fn resolve_random(
        &mut self,
        id: &RandomId,
        choice: Option<&str>,
    ) -> Result<Option<Receipt>, Reject> {
        if self.stopped.is_some() {
            return Err(Reject::Illegal("session already stopped".into()));
        }
        if let Some(entry) = &mut self.entry {
            if self.sim.world.pending_random().is_none_or(|point| &point.id != id) {
                return Err(Reject::WrongAnchor);
            }
            let result = self.sim.world.resume_ability(&mut entry.tail.ability, id, choice);
            let result = if entry.tail.ability.is_some() {
                result.map_err(Reject::Illegal)
            } else {
                result.and_then(|_| self.advance_entry().map(|_| ())).map_err(Reject::Gap)
            };
            return self.check_result("resume_entry", result.map(|_| None), None);
        }
        let result = self.sim.resume_strict(id, choice);
        if let Ok(Some(receipt)) = &result {
            let Some(previous) = self.receipts.last_mut().filter(|r| !r.completed) else {
                return self.check_result(
                    "resume_strict",
                    Err(Reject::Gap(
                        "resume without a pending player receipt".into(),
                    )),
                    None,
                );
            };
            *previous = receipt.clone();
        }
        self.check_result("resume_strict", result, None)
    }

    // The private simulator only appends BP events. Keep the public trace slice contiguous
    // and shared across forks until a driver actually records another payment or gain.
    fn collect_bp(&mut self) {
        let events = &mut self.sim.world.sp.history;
        if !events.is_empty() {
            self.bp.append(events);
        }
    }

    pub fn advance(&mut self) -> Boundary<'cfg> {
        if let Some(done) = self.stopped.as_deref() {
            return done.clone();
        }
        let result = match self.advance_entry() {
            Err(detail) => Boundary::Unknown(self.gap("enter_battle", detail, None)),
            Ok(Some(point)) => Boundary::Chance(point),
            Ok(None) => self.advance_inner().unwrap_or_else(|detail| {
                Boundary::Unknown(self.gap("advance_strict_until", detail, None))
            }),
        };
        self.collect_bp();
        if !matches!(result, Boundary::Decision(_) | Boundary::Chance(_)) {
            self.stopped = Some(Arc::new(result.clone()));
        }
        result
    }

    fn advance_entry(&mut self) -> Result<Option<RandomPoint>, String> {
        let Some(entry) = &mut self.entry else { return Ok(None) };
        if entry.tail.ability.is_none() {
            entry.advance(&mut self.sim, &self.index)?;
        }
        if let Some(detail) = Self::vm_error(&self.sim) {
            return Err(detail);
        }
        if entry.tail.ability.is_some() {
            return self.sim.world.pending_random().map(Some)
                .ok_or_else(|| "missing pending entry draw".into());
        }
        self.entry = None;
        Ok(None)
    }

    fn advance_inner(&mut self) -> Result<Boundary<'cfg>, String> {
        let judge = &self.judge;
        let check = |sim: &TurnSimulator, side_ended| {
            if let Some(e) = Self::vm_error(sim) {
                return Err(e);
            }
            let ticks = judge
                .countdown_actor()
                .map_or(0, |actor| sim.countdown_ticks(actor));
            judge.check(sim, ticks, side_ended)
        };
        let mut stop = Ok(None);
        let next = self
            .sim
            .advance_strict_until(self.config.max_turns, |sim| {
                stop = check(sim, false);
                !matches!(stop, Ok(None))
            })
            .map_err(|detail| Self::vm_error(&self.sim).unwrap_or(detail))?;
        if let Some(score) = stop? {
            return Ok(Boundary::Terminal(score));
        }
        match next {
            Some(Advance::Decision(d)) => Ok(Boundary::Decision(d)),
            Some(Advance::Chance(p)) => Ok(Boundary::Chance(p)),
            Some(Advance::Truncated) => Ok(Boundary::Truncated),
            Some(Advance::SideEnded) => check(&self.sim, true)?
                .map(Boundary::Terminal)
                .ok_or_else(|| "ModeJudge: SideEnded without a native verdict".into()),
            None => Err("advance_strict_until stopped without a reason".into()),
        }
    }

    /// Submit using the full anchor captured when the menu was offered. The host can keep the
    /// `Decision` privately, send only `player_view()` to the player, and receive a menu index.
    /// A response for an old menu must never be rebound to the latest decision.
    ///
    /// ```
    /// use hsr_kernel::axis::session::{Session, Step};
    /// use hsr_kernel::simulator::strict::{Decision, Receipt, Reject};
    ///
    /// fn submit_index(session: &mut Session<'_>, offered: &Decision, index: usize)
    ///     -> Result<Receipt, Reject>
    /// {
    ///     let command = offered.legal.get(index)
    ///         .ok_or_else(|| Reject::Illegal("index outside offered menu".into()))?;
    ///     session.submit(&Step { anchor: offered.anchor.clone(), command: command.clone() })
    /// }
    ///
    /// fn recording(session: &Session<'_>) -> serde_json::Result<String> {
    ///     serde_json::to_string(session.prefix())
    /// }
    /// ```
    pub fn submit(&mut self, step: &Step) -> Result<Receipt, Reject> {
        if self.stopped.is_some() {
            return Err(Reject::Illegal("session already stopped".into()));
        }
        let result = self.sim.submit_strict(&step.anchor, &step.command);
        let attempted = if let Ok(receipt) = &result {
            self.prefix.push(step.clone());
            self.receipts.push(receipt.clone());
            None
        } else {
            Some(step)
        };
        self.check_result("submit_strict", result, attempted)
    }

    fn check_result<T>(
        &mut self,
        source: &'static str,
        result: Result<T, Reject>,
        attempted: Option<&Step>,
    ) -> Result<T, Reject> {
        self.collect_bp();
        let error = Self::vm_error(&self.sim).or_else(|| match &result {
            Err(Reject::Gap(detail)) => Some(detail.clone()),
            _ => None,
        });
        if let Some(detail) = error {
            self.stopped = Some(Arc::new(Boundary::Unknown(self.gap(
                source,
                detail.clone(),
                attempted,
            ))));
            return Err(Reject::Gap(detail));
        }
        result
    }

    pub fn fork(&self) -> Self {
        self.clone()
    }

    /// Lazy: the caller decides how many worlds to retain at once.
    pub fn fork_batch(&self, count: usize) -> impl Iterator<Item = Self> + '_ {
        (0..count).map(|_| self.fork())
    }

    pub fn release(self) {
        drop(self);
    }
}

/// One row in, one result out in input order. `None` advances without submitting a command.
pub fn advance_batch<'s, 'cfg: 's>(
    requests: impl IntoIterator<Item = (&'s mut Session<'cfg>, Option<&'s Step>)>,
) -> Vec<Result<Boundary<'cfg>, Reject>> {
    requests
        .into_iter()
        .map(|(session, step)| advance_one(session, step))
        .collect()
}

pub(super) fn advance_one<'cfg>(
    session: &mut Session<'cfg>,
    step: Option<&Step>,
) -> Result<Boundary<'cfg>, Reject> {
    if let Some(step) = step {
        match session.submit(step) {
            Ok(_) | Err(Reject::Gap(_)) => (), // advance returns the latched gap with its prefix
            Err(reject) => return Err(reject),
        }
    }
    Ok(session.advance())
}
