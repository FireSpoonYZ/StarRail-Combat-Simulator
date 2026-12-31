//! Read-only projections, not a save format. A checkpoint is a live Session fork.

use super::{ControlChange, Session, Step};
use crate::diag::DamageDiagRecord;
use crate::entity::{DeathState, Entity};
use crate::scheduler::ScheduledActionIntent;
use crate::simulator::strict::{Command, Decision, Receipt};
use crate::simulator::{AutoUltraRecord, TurnEventRecord};
use crate::sp::{SPRecord, SPSummary};
use crate::stage::modes::ModeProgress;
use crate::status::StatType;
use crate::vm::history::History;
use crate::vm::random::{RandomEvent, RandomPoint, TargetSelection};
use crate::vm::world::DamageEventRecord;
use rustc_hash::FxHashMap;
use serde::{ser::SerializeSeq, Serialize};
use std::collections::VecDeque;
use std::ops::Deref;
use std::sync::OnceLock;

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

/// Borrowed hits in absolute log order. `iter()` and serialization stream across forks;
/// indexing or borrowing a slice builds one contiguous projection, without copying names.
#[derive(Clone)]
pub struct DamageTrace<'s> {
    records: &'s History<DamageEventRecord>,
    slice: OnceLock<Vec<DamageDiagRecord<&'s str>>>,
}

impl<'s> DamageTrace<'s> {
    fn new(records: &'s History<DamageEventRecord>) -> Self {
        Self {
            records,
            slice: OnceLock::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = DamageDiagRecord<&'s str>> + 's {
        self.records.iter().map(DamageDiagRecord::from)
    }

    pub fn as_slice(&self) -> &[DamageDiagRecord<&'s str>] {
        self.slice.get_or_init(|| {
            let mut rows = Vec::with_capacity(self.len());
            rows.extend(self.iter());
            rows
        })
    }

    /// Independent, editable diagnostics that can outlive the session.
    pub fn to_vec(&self) -> Vec<DamageDiagRecord> {
        let mut rows = Vec::with_capacity(self.len());
        rows.extend(self.records.iter().map(DamageDiagRecord::from_event));
        rows
    }
}

impl<'s> Deref for DamageTrace<'s> {
    type Target = [DamageDiagRecord<&'s str>];

    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl<'a, 's> IntoIterator for &'a DamageTrace<'s> {
    type Item = &'a DamageDiagRecord<&'s str>;
    type IntoIter = std::slice::Iter<'a, DamageDiagRecord<&'s str>>;

    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

impl IntoIterator for DamageTrace<'_> {
    type Item = DamageDiagRecord;
    type IntoIter = std::vec::IntoIter<DamageDiagRecord>;

    fn into_iter(self) -> Self::IntoIter {
        self.to_vec().into_iter()
    }
}

impl PartialEq<DamageTrace<'_>> for DamageTrace<'_> {
    fn eq(&self, other: &DamageTrace<'_>) -> bool {
        self.len() == other.len() && self.iter().zip(other.iter()).all(|(a, b)| a == b)
    }
}

impl std::fmt::Debug for DamageTrace<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl Serialize for DamageTrace<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.len()))?;
        for hit in self.iter() {
            seq.serialize_element(&hit)?;
        }
        seq.end()
    }
}

/// `iter()` and serialization leave forked histories segmented. Request a slice
/// explicitly (e.g. `&trace.receipts[..]`) only when contiguous storage is needed.
#[derive(Debug, Serialize)]
pub struct Trace<'s> {
    pub seed: u64,
    pub prefix: &'s History<Step>,
    pub receipts: &'s History<Receipt>,
    pub turns: &'s History<TurnEventRecord>,
    #[serde(skip_serializing_if = "<[AutoUltraRecord]>::is_empty")]
    pub auto_ultras: &'s [AutoUltraRecord],
    pub bp: &'s [SPRecord],
    /// Use `damage.iter()` to stream or `damage.to_vec()` for standalone records.
    pub damage: DamageTrace<'s>,
    #[serde(skip_serializing_if = "<[ControlChange]>::is_empty")]
    pub controls: &'s [ControlChange],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining_random_script: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_random: Option<RandomPoint>,
    /// Shared event segments; `random.to_vec()` makes an independent copy.
    pub random: History<RandomEvent>,
    pub target_selections: Vec<TargetSelection>,
}

impl Session<'_> {
    /// Current panel value, not a hit-specific or future conditional damage projection.
    pub fn panel_stat(&self, entity: &str, stat: StatType) -> f64 {
        self.sim
            .world
            .calculate_entity_stat_ref(entity, stat, false, None)
    }

    /// Read only a displayed command's costs, targeting rule and skill level.
    pub fn command_info(&self, cmd: &Command) -> Option<(&str, i32, f64, f64, i64)> {
        use crate::priority_table::ActionKind;
        let Command::Cast {
            actor,
            kind,
            skill_key,
            ..
        } = cmd
        else {
            return None;
        };
        let sim = &self.sim;
        let skills = sim.skill_sets.get(actor);
        let event = sim
            .world
            .battle_event_skills
            .get(actor)
            .and_then(|m| m.get(skill_key));
        let target_type = event
            .and_then(|meta| meta.target_info.as_ref())
            .or_else(|| skills.and_then(|s| s.skill_target_infos.get(skill_key)))
            .and_then(|info| info["TargetType"].as_str())
            .unwrap_or("");
        let bp = match (kind, skills) {
            (ActionKind::Basic, Some(s)) => {
                sim.resolve_sp_delta(actor, skill_key, s.basic_sp_delta)
            }
            (ActionKind::Skill, Some(s)) => {
                sim.resolve_sp_delta(actor, skill_key, s.skill_sp_delta)
            }
            _ => 0,
        };
        let need = if *kind == ActionKind::Ultimate {
            sim.ultimate_energy_required(actor)
        } else {
            0.0
        };
        let base = skills
            .and_then(|s| s.skill_sp_bases.get(skill_key))
            .copied()
            .unwrap_or(0.);
        let level = sim
            .world
            .avatar_skill_level_dynamics
            .get(&(actor.clone(), skill_key.clone()))
            .map_or(0, |v| v.0);
        Some((target_type, bp, need, base, level))
    }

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
            bp: &self.bp,
            damage: DamageTrace::new(&self.sim.world.damage_log),
            controls: &self.controls,
            remaining_random_script: self.sim.world.remaining_random_script(),
            pending_random: self.sim.world.pending_random(),
            random: self.sim.world.random_history(),
            target_selections: self.sim.world.target_selections(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damage_trace_streams_forked_hits_and_borrows_names_in_slices() {
        let empty = History::default();
        let view = DamageTrace::new(&empty);
        assert!(view.is_empty());
        assert_eq!(serde_json::to_string(&view).unwrap(), "[]");
        assert!(view.as_slice().is_empty());

        let hit = |target: &str| DamageEventRecord {
            av: 17.0,
            attacker_id: "actor".into(),
            target_id: target.into(),
            ability_name: "ability".into(),
            element: "Ice".into(),
            skill_type: "Normal".into(),
            attack_type: "Direct".into(),
            toughness_damage: 25.0,
            is_dot: false,
            breakdown: crate::damage::calculate_damage(&Default::default()),
        };
        let root: History<_> = vec![hit("root"); 1024].into();
        let mut branch = root.clone();
        branch.push(hit("branch"));
        let mut leaf = branch.clone();
        leaf.push(hit("leaf"));
        let view = DamageTrace::new(&leaf);
        let mut owned: Vec<DamageDiagRecord> = view.to_vec();
        assert_eq!(view.len(), 1026);
        assert_eq!(view.iter().next().unwrap().target, "root");
        assert_eq!(view.iter().next_back().unwrap().target, "leaf");
        assert_eq!(
            serde_json::to_vec(&view).unwrap(),
            serde_json::to_vec(&owned).unwrap()
        );
        assert!(view.slice.get().is_none());
        assert_eq!(view.as_slice(), view.iter().collect::<Vec<_>>());
        assert_eq!(view[1024..].len(), 2);
        assert_eq!(view[1024].target, "branch");
        assert!(std::ptr::eq(view[0].actor, root[0].attacker_id.as_str()));
        owned[0].actor.clear();
        assert_eq!(view[0].actor, "actor");
        assert_eq!(DamageTrace::new(&branch).len(), 1025);
        assert_eq!(view, DamageTrace::new(&leaf));
    }
}
