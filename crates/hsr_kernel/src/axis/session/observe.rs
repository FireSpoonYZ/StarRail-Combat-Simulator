//! Read-only projections, not a save format. A checkpoint is a live Session fork.

use super::{ControlChange, Session, Step};
use crate::diag::{collect_damage_diag, DamageDiagRecord};
use crate::entity::{DeathState, Entity};
use crate::scheduler::ScheduledActionIntent;
use crate::simulator::strict::{Decision, Receipt};
use crate::simulator::{AutoUltraRecord, TurnEventRecord};
use crate::sp::{SPRecord, SPSummary};
use crate::stage::modes::ModeProgress;
use crate::status::StatType;
use crate::vm::random::{RandomEvent, RandomPoint, TargetSelection};
use rustc_hash::FxHashMap;
use serde::Serialize;
use std::collections::VecDeque;

#[derive(Debug, Serialize)]
pub struct Unit<'s> {
    pub entity: &'s Entity,
    pub death_state: DeathState,
    pub max_hp: f64,
    pub speed: f64,
    pub remaining_av: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct Modifier<'s> {
    pub uid: u64,
    pub owner: &'s str,
    pub caster: &'s str,
    pub ability: &'s str,
    pub name: &'s str,
    pub layer: i32,
    pub max_layer: i32,
    pub life_time: Option<f64>,
    pub life_step_moment: &'s str,
    pub dynamic_values: &'s FxHashMap<i32, f64>,
}

#[derive(Debug, Serialize)]
pub struct Snapshot<'s> {
    pub stage_id: i64,
    pub seed: u64,
    pub wave: i32,
    pub pending_waves: usize,
    pub turn: i64,
    pub action: u64,
    pub av: f64,
    pub global_action_delay: f64,
    pub actor: Option<&'s str>,
    pub countdown_ticks: Option<u64>,
    pub challenge_turns_elapsed: u32,
    pub challenge_turn_limit: Option<u32>,
    pub active_knight_stars: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history_gap: Option<&'s str>,
    pub mode_progress: Result<ModeProgress, String>,
    pub avatar_deaths: &'s [String],
    pub mechanism_bars: &'s FxHashMap<i32, f64>,
    pub random_cursor: u64,
    pub pending_random: Option<RandomPoint>,
    pub bp: SPSummary,
    pub dirty_bp: i32,
    pub elation_points: f64,
    pub in_elation_time: bool,
    pub assist_energy: &'s FxHashMap<String, (f64, f64)>,
    pub boost_points: &'s FxHashMap<String, f64>,
    pub units: Vec<Unit<'s>>,
    pub modifiers: Vec<Modifier<'s>>,
    pub ready: &'s [String],
    pub staging: &'s [ScheduledActionIntent],
    pub immediate: &'s VecDeque<ScheduledActionIntent>,
    pub followup: &'s VecDeque<ScheduledActionIntent>,
    pub reserved: &'s VecDeque<ScheduledActionIntent>,
    pub voyage: &'s VecDeque<ScheduledActionIntent>,
    pub decision: Option<&'s Decision>,
}

#[derive(Debug, Serialize)]
pub struct Trace<'s> {
    pub seed: u64,
    pub prefix: &'s [Step],
    pub receipts: &'s [Receipt],
    pub turns: &'s [TurnEventRecord],
    #[serde(skip_serializing_if = "<[AutoUltraRecord]>::is_empty")]
    pub auto_ultras: &'s [AutoUltraRecord],
    pub bp: &'s [SPRecord],
    pub damage: Vec<DamageDiagRecord>,
    #[serde(skip_serializing_if = "<[ControlChange]>::is_empty")]
    pub controls: &'s [ControlChange],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining_random_script: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_random: Option<RandomPoint>,
    pub random: Vec<RandomEvent>,
    pub target_selections: Vec<TargetSelection>,
}

impl Session<'_> {
    /// A raw entity-owned counter. Missing keys are not inferred from other scopes or set to zero.
    pub fn entity_dynamic(&self, actor: &str, key_hash: i32) -> Option<f64> {
        self.sim.world.entity_dynamics.get_str(actor, key_hash)
    }

    pub(super) fn unit<'s>(&self, entity: &'s Entity) -> Unit<'s> {
        let w = &self.sim.world;
        let stat = |kind| w.calculate_entity_stat_ref(&entity.name, kind, false, None);
        let speed = stat(StatType::Speed);
        let av = entity.remaining_av(speed);
        Unit {
            entity,
            death_state: entity.death_state(),
            max_hp: stat(StatType::MaxHpPercent),
            speed,
            remaining_av: av.is_finite().then_some(av),
        }
    }

    /// Full diagnostics include hidden state. Use `player_view` for a player-facing client.
    pub fn snapshot(&self) -> Snapshot<'_> {
        let w = &self.sim.world;
        let units = w.entities.iter().map(|entity| self.unit(entity)).collect();
        let modifiers = w
            .modifier_engine
            .by_uid
            .values()
            .filter(|m| !m.destroyed)
            .map(|m| Modifier {
                uid: m.uid,
                owner: &m.owner_id,
                caster: &m.caster_id,
                ability: &m.ability_name,
                name: &m.name,
                layer: m.layer,
                max_layer: m.max_layer,
                life_time: m.life_time,
                life_step_moment: &m.life_step_moment,
                dynamic_values: &m.dynamic_values,
            })
            .collect();
        let q = &w.scheduler;
        Snapshot {
            stage_id: self.config.stage_id,
            seed: self.seed,
            wave: w.current_wave,
            pending_waves: w.pending_wave_count,
            turn: w.current_turn_id,
            action: self.sim.action_seq,
            av: w.current_av,
            global_action_delay: w.global_action_delay,
            actor: w.current_turn_entity.as_deref(),
            countdown_ticks: self
                .judge
                .countdown_actor()
                .map(|name| self.sim.countdown_ticks(name)),
            challenge_turns_elapsed: w.challenge_turns_elapsed,
            challenge_turn_limit: w.challenge_turn_limit,
            active_knight_stars: self.judge.active_knight_stars(),
            history_gap: self.judge.history_gap(),
            mode_progress: self.judge.progress(&self.sim),
            avatar_deaths: &w.challenge_avatar_deaths,
            mechanism_bars: &w.mechanism_bars,
            random_cursor: w.random_cursor(),
            pending_random: w.pending_random(),
            bp: w.sp.get_summary(),
            dirty_bp: w.sp.dirty_sp,
            elation_points: w.elation_points,
            in_elation_time: w.in_elation_time,
            assist_energy: &w.entity_assist_energy,
            boost_points: &w.entity_boost_points,
            units,
            modifiers,
            ready: &w.ready_queue,
            staging: &q.staging_intents,
            immediate: &q.immediate_queue,
            followup: &q.followup_queue,
            reserved: &q.reserved_queue,
            voyage: &q.voyage_queue,
            decision: self.decision(),
        }
    }

    /// Turn and passive auto-ultra ranges both index the same `damage` log.
    pub fn trace(&self) -> Trace<'_> {
        Trace {
            seed: self.seed,
            prefix: &self.prefix,
            receipts: &self.receipts,
            turns: &self.sim.turn_log,
            auto_ultras: &self.sim.auto_ultra_log,
            bp: &self.sim.world.sp.history,
            damage: collect_damage_diag(&self.sim.world.damage_log),
            controls: &self.controls,
            remaining_random_script: self.sim.world.remaining_random_script(),
            pending_random: self.sim.world.pending_random(),
            random: self.sim.world.random_events(),
            target_selections: self.sim.world.target_selections(),
        }
    }
}
