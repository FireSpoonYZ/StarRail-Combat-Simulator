//! Seeded, world-local VM draws. Observing a point never reserves a draw.
use super::{
    ir::DynamicFloatSpec,
    target_alias::ExecutionContext,
    world::{BattleWorld, Shared},
};
use crate::damage::CritMode;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::VecDeque, sync::Arc};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RandomKind {
    Crit,
    ByRandomChance,
    ModifierChance,
    RandomConfig,
    Retarget,
    Bounce,
    TargetShuffle,
    EnemyTarget,
    SetDynamicValueByRandom,
    RandomSelectInTargetList,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RandomId {
    pub kind: RandomKind,
    pub wave: i32,
    pub turn: i64,
    pub attack: u64,
    pub actor: String,
    pub spawn: usize,
    pub ability: String,
    pub path: Vec<usize>,
    pub target: Option<String>,
    pub target_spawn: usize,
    pub occurrence: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RandomCandidate {
    pub value: String,
    pub probability: f64,
}

/// A deterministic, eligible non-critical hit. `cursor` is the next draw, not a consumed one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZeroCrit {
    pub id: RandomId,
    pub cursor: u64,
    pub rate: f64,
}

/// Inputs at an unresolved enemy selector, never a sampled event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnresolvedTarget {
    pub id: RandomId,
    pub cursor: u64,
    pub skill: String,
    pub selector: String,
    pub config: Value,
    pub candidates: Vec<TargetCandidate>,
    pub missing: Vec<String>,
}

/// Deterministic enemy selection, separate from subsequent random tasks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TargetSelection {
    pub id: RandomId,
    pub cursor: u64,
    pub skill: String,
    pub selector: String,
    pub config: Value,
    pub candidates: Vec<TargetCandidate>,
    pub selected: usize,
    pub rule: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TargetCandidate {
    pub entity: String,
    pub spawn: usize,
    pub hp: f64,
    pub shield: f64,
    pub probability: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RandomPoint {
    pub id: RandomId,
    pub cursor: u64,
    pub candidates: Vec<RandomCandidate>,
}

/// The random variable is a slot, not a deduplicated entity ID.
pub(crate) fn target_slot_values(pool: &[String]) -> impl ExactSizeIterator<Item = String> + '_ {
    let mut seen = FxHashSet::default();
    let repeated = pool.iter().any(|name| !seen.insert(name));
    pool.iter().enumerate().map(move |(i, name)| {
        if repeated {
            format!("{i}:{name}")
        } else {
            name.clone()
        }
    })
}

pub(super) enum RetargetMatches {
    Ready(Vec<String>),
    Paused(RetargetDraw),
}

/// `next` counts the finalized prefix (limited selection) or suffix (full shuffle).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct RetargetDraw {
    pool: Vec<String>,
    next: usize,
    cap: usize,
    reverse: bool,
}

impl RetargetDraw {
    pub(in crate::vm) fn valid_checkpoint(&self, point: &RandomPoint) -> bool {
        let len = self.pool.len();
        if self.next >= self.cap || self.cap > len || len - self.next < 2
            || (self.reverse && self.cap != len)
        {
            return false;
        }
        let live = if self.reverse { &self.pool[..len - self.next] } else { &self.pool[self.next..] };
        let p = 1.0 / live.len() as f64;
        live.len() == point.candidates.len()
            && live.iter().zip(&point.candidates).all(|(name, c)| name == &c.value && c.probability == p)
    }

    pub(super) fn shuffle(pool: Vec<String>) -> Self {
        let cap = pool.len();
        Self {
            pool,
            next: 0,
            cap,
            reverse: true,
        }
    }

    pub(super) fn accept(&mut self, index: usize) -> Result<(), String> {
        let remaining = self.pool.len().saturating_sub(self.next);
        if remaining < 2 || index >= remaining || self.next >= self.cap {
            return Err("invalid retarget draw position".into());
        }
        if self.reverse {
            self.pool.swap(remaining - 1, index);
        } else {
            self.pool[self.next..=self.next + index].rotate_right(1);
        }
        self.next += 1;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RandomSource {
    Natural,
    Forced,
    Script,
    RoundRobin,
}

/// Observed value in [min, max), not a finite probability distribution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContinuousSample {
    pub min: f64,
    pub max: f64,
    pub value: f64,
}

impl ContinuousSample {
    pub(crate) fn valid(&self) -> bool {
        self.min.is_finite() && self.max.is_finite() && (self.min..self.max).contains(&self.value)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RandomEvent {
    pub id: RandomId,
    pub cursor: u64,
    pub candidates: Vec<RandomCandidate>,
    pub selected: usize,
    pub source: RandomSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuous: Option<ContinuousSample>,
}

impl RandomEvent {
    /// A continuous sample has no discrete candidate to pin, weigh or branch on.
    pub fn selected_candidate(&self) -> Option<&RandomCandidate> {
        if self.continuous.is_some() {
            None
        } else {
            self.candidates.get(self.selected)
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct RandomState {
    events: super::history::History<RandomEvent>,
    // A fork detaches the touched turn's counters, not the immutable names and paths.
    counts: FxHashMap<i64, Shared<FxHashMap<Arc<RandomId>, u64>>>,
    forced: FxHashMap<RandomId, String>,
    script: Option<VecDeque<f64>>,
    round_robin: FxHashMap<String, usize>,
    // All-caster rotation reads each caster's last committed bounce since activation.
    round_robin_all_from: Option<usize>,
    controlled_history: bool,
    natural_only: bool,
    pause_configs: bool,
    pause_bounces: bool,
    pause_retargets: bool,
    pause_crits: bool,
    expected_crit: bool,
    audit_deterministic_crits: bool,
    first_zero_crit: Option<Box<ZeroCrit>>,
    pause_random_chances: bool,
    pause_modifier_chances: bool,
    pause_enemy_targets: bool,
    #[serde(default)]
    pause_resumable: bool,
    pending: Option<RandomPoint>,
    error: Option<String>,
    unresolved_target: Option<Box<UnresolvedTarget>>,
    target_selections: Shared<Vec<TargetSelection>>,
    previous_crit: Option<CritMode>,
}

impl RandomState {
    pub(crate) fn valid_checkpoint(&self) -> bool {
        let n = self.events.len();
        if self.round_robin_all_from.is_some_and(|start| start > n || !self.round_robin.is_empty())
            || self.round_robin.values().any(|&i| i > n)
            || self.script.as_ref().is_some_and(|rolls| self.rotating() || !self.forced.is_empty()
                || rolls.iter().any(|r| !(0.0..1.0).contains(r)))
            || self.forced.keys().any(|id| self.rounds_bounce(id))
            || self.first_zero_crit.as_ref().is_some_and(|hit| !self.audit_deterministic_crits
                || hit.cursor > n as u64 || !hit.rate.is_finite() || hit.rate > 0.0)
        {
            return false;
        }
        // Deterministic enemy selections also advance occurrence counters, but not the draw cursor.
        let mut counts = FxHashMap::default();
        let mut selections = self.target_selections.iter().peekable();
        let mut record = |id: &RandomId| {
            let mut key = id.clone();
            let occurrence = std::mem::take(&mut key.occurrence);
            let next = counts.entry(key).or_insert(0u64);
            *next += 1;
            occurrence == *next - 1
        };
        for (i, event) in self.events.iter().map(Some).chain([None]).enumerate() {
            while let Some(t) = selections.next_if(|t| t.cursor == i as u64) {
                if t.selected >= t.candidates.len() || !record(&t.id) { return false; }
            }
            if event.is_some_and(|e| e.cursor != i as u64 || self.forced.contains_key(&e.id) || !record(&e.id)) {
                return false;
            }
        }
        if selections.next().is_some() || self.counts.values().map(|turn| turn.len()).sum::<usize>() != counts.len()
            || !counts.iter().all(|(id, count)| self.counts.get(&id.turn).and_then(|turn| turn.get(id)) == Some(count))
        {
            return false;
        }
        self.pending.as_ref().is_none_or(|point| {
            let mut key = point.id.clone();
            let occurrence = std::mem::take(&mut key.occurrence);
            point.cursor == n as u64 && occurrence == counts.get(&key).copied().unwrap_or(0)
        })
    }

    fn record_occurrence(&mut self, mut id: RandomId) -> RandomId {
        let occurrence = std::mem::take(&mut id.occurrence);
        let turn = self.counts.entry(id.turn).or_default();
        if let Some(count) = turn.get_mut(&id) {
            *count += 1;
        } else {
            turn.insert(Arc::new(id.clone()), 1);
        }
        id.occurrence = occurrence;
        id
    }

    fn roll(
        &mut self,
        seed: u64,
        cursor: u64,
        id: &RandomId,
    ) -> Result<(f64, RandomSource), String> {
        if let Some(script) = &mut self.script {
            let roll = script
                .pop_front()
                .ok_or_else(|| format!("random script exhausted: {id:?}"))?;
            Ok((roll, RandomSource::Script))
        } else {
            Ok((sample(seed, cursor), RandomSource::Natural))
        }
    }

    fn rotating(&self) -> bool {
        self.round_robin_all_from.is_some() || !self.round_robin.is_empty()
    }

    fn rounds_bounce(&self, id: &RandomId) -> bool {
        id.kind == RandomKind::Bounce
            && (self.round_robin_all_from.is_some() || self.round_robin.contains_key(&id.actor))
    }

    fn next_bounce(&self, point: &RandomPoint, since: usize) -> Result<usize, String> {
        let pool = &point.candidates;
        let last = self.events.iter_from(since).rev().find(|e| {
            e.id.kind == RandomKind::Bounce
                && e.id.actor == point.id.actor
                && e.id.spawn == point.id.spawn
        });
        let start = if let Some(e) = last {
            let previous = &e.selected_candidate().ok_or("invalid bounce history")?.value;
            if let Some(i) = pool.iter().position(|c| c.value == *previous) {
                i + 1
            } else {
                // If the last target left, its next surviving neighbour moves into its slot.
                e.candidates[e.selected + 1..]
                    .iter()
                    .find_map(|next| pool.iter().position(|c| c.value == next.value))
                    .unwrap_or(0)
            }
        } else {
            0
        };
        (start..pool.len())
            .chain(0..start)
            .find(|&i| pool[i].probability > 0.0)
            .ok_or_else(|| "bounce has no legal target".into())
    }
}

// The dev SplitMix64 sequence, indexed by committed draws (including controlled ones).
fn sample(seed: u64, cursor: u64) -> f64 {
    let mut z = seed.wrapping_add((cursor + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    ((z >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
}

impl BattleWorld {
    pub fn set_free_run_rng_seed(&mut self, seed: Option<u64>) {
        let state: &mut RandomState = self.random.get_mut();
        if state.natural_only || state.pending.is_some() {
            state
                .error
                .get_or_insert_with(|| "cannot reseed a verified or suspended world".into());
            return;
        }
        let previous = state.previous_crit.unwrap_or(self.crit_mode);
        *state = RandomState {
            controlled_history: state.controlled_history,
            ..Default::default()
        };
        self.free_run_rng_seed = seed;
        self.crit_mode = if seed.is_some() {
            state.previous_crit = Some(previous);
            CritMode::Sample
        } else {
            previous
        };
    }

    pub fn random_cursor(&self) -> u64 {
        self.random.borrow().events.len() as u64
    }

    pub fn random_events(&self) -> Vec<RandomEvent> {
        self.random.borrow().events.to_vec()
    }

    pub(crate) fn random_history(&self) -> super::history::History<RandomEvent> {
        self.random.borrow().events.clone()
    }

    pub fn pending_random(&self) -> Option<RandomPoint> {
        self.random.borrow().pending.clone()
    }

    pub fn remaining_random_script(&self) -> Option<usize> {
        self.random.borrow().script.as_ref().map(VecDeque::len)
    }

    pub fn unresolved_target(&self) -> Option<UnresolvedTarget> {
        self.random.borrow().unresolved_target.as_deref().cloned()
    }

    pub fn target_selections(&self) -> Vec<TargetSelection> {
        self.random.borrow().target_selections.to_vec()
    }

    pub(crate) fn target_restricted(&self, name: &str) -> bool {
        let engine = &self.modifier_engine;
        ["Taunt", "TauntForAutoLock", "Charm"]
            .iter()
            .any(|flag| engine.has_behavior_flag(name, flag, None))
            || engine
                .owner_modifier_uids_slice(name, None)
                .iter()
                .any(|&uid| {
                    engine.get_modifier(uid).is_some_and(|m| {
                        self.bundle
                            .lookup_instance_modifier(
                                m.def_id,
                                &m.name,
                                &m.reference_mod_name,
                                &m.ability_name,
                            )
                            .is_some_and(|def| {
                                def.target_select_restrict.is_some()
                                    || !def.target_select_restrict_type.is_empty()
                            })
                    })
                })
    }

    // 4.8.0 dde48a7 Config/ConfigAI/Monster_W5_Gluttony_00_AI.json:246,349,
    // Config/ConfigCharacter/Monster/Monster_W5_Gluttony_02_Config.json:54-72
    // and hsr_data::stage::verified_hp_shield_ai establish the inputs only.
    // Player evidence, not an official algorithm: https://www.miyoushe.com/sr/article/
    // 80497357 and 80469085; 79892480 notes taunts; 80478341 reply
    // 2135747269252542464 distinguishes current HP from max. No tie/cap evidence.
    fn unique_hp_shield_target(
        &self,
        actor: &str,
        pool: &[TargetCandidate],
    ) -> Result<usize, &'static str> {
        if self.in_charm_action
            || self.charm_target_override.is_some()
            || self.charm_active_target.is_some()
            || self.pending_charm_skill.is_some()
            || self.target_restricted(actor)
            || pool.iter().any(|c| self.target_restricted(&c.entity))
        {
            return Err("forced-target or charm precedence");
        }
        if pool.iter().any(|c| {
            !self.get_entity(&c.entity).is_some_and(|e| {
                !e.is_enemy
                    && e.avatar_id > 0
                    && !e.is_memosprite
                    && !e.is_infinite_hp
                    && !e.in_deathrattle_limbo
                    && !e.vm_phase_change_pending
                    && !e.not_in_formation
            })
        }) {
            return Err("non-avatar or transitional target eligibility");
        }
        if pool
            .iter()
            .any(|c| !(1.0..100000.0).contains(&c.hp) || !(0.0..100000.0).contains(&c.shield))
        {
            return Err("out-of-range HP or shield mapping");
        }
        let (index, best) = pool
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| (a.hp + a.shield).total_cmp(&(b.hp + b.shield)))
            .ok_or("empty filtered target pool")?;
        // Evidence envelope only: integer display uncertainty must not change the winner.
        if pool.iter().enumerate().any(|(i, other)| {
            i != index
                && best.hp.floor() + best.shield.floor() <= other.hp.ceil() + other.shield.ceil()
        }) {
            return Err("tie or ambiguous current HP + personal shield ranking");
        }
        Ok(index)
    }

    pub(crate) fn target_candidates(
        &self,
        ctx: &ExecutionContext,
        pool: &[String],
    ) -> Result<Vec<TargetCandidate>, String> {
        let mut candidates = Vec::with_capacity(pool.len());
        for name in pool {
            let Some(entity) = self.get_entity(name) else {
                return Err(self.random_gap(
                    ctx,
                    RandomKind::EnemyTarget,
                    &format!("missing candidate {name}"),
                ));
            };
            candidates.push(TargetCandidate {
                entity: name.clone(),
                spawn: entity.spawn_seq,
                hp: entity.current_hp,
                shield: entity.shield,
                probability: None,
            });
        }
        Ok(candidates)
    }

    pub(crate) fn unresolved_ai_target(
        &self,
        ctx: &ExecutionContext,
        skill: &str,
        selector: &str,
        config: &Value,
        candidates: Vec<TargetCandidate>,
        missing: &str,
    ) -> String {
        let target = UnresolvedTarget {
            id: self.random_id(ctx, RandomKind::EnemyTarget, None),
            cursor: self.random_cursor(),
            skill: skill.to_owned(),
            selector: selector.to_owned(),
            config: config.clone(),
            candidates,
            missing: vec![missing.to_owned()],
        };
        let detail = format!("{selector}: unknown distribution for {skill}: {config}; candidates={:?}; missing={:?}; {:?}", target.candidates, target.missing, target.id);
        self.random.borrow_mut().unresolved_target = Some(Box::new(target));
        self.record_random_error(detail)
    }

    pub(crate) fn select_complex_target(
        &self,
        ctx: &ExecutionContext,
        skill: &str,
        selector: &str,
        config: &Value,
        pool: &[String],
        verified: bool,
    ) -> Result<String, String> {
        if let Some(error) = self.random_error() {
            return Err(error);
        }
        let candidates = self.target_candidates(ctx, pool)?;
        let id = self.random_id(ctx, RandomKind::EnemyTarget, None);
        let cursor = self.random_cursor();
        let result = if verified && !config.is_null() {
            self.unique_hp_shield_target(&ctx.caster_id, &candidates)
        } else {
            Err("unverified selector, skill source, factor mapping or combination rule")
        };
        match result {
            Ok(selected) => {
                let mut state = self.random.borrow_mut();
                let id = state.record_occurrence(id);
                state.target_selections.push(TargetSelection {
                    id,
                    cursor,
                    skill: skill.to_owned(),
                    selector: selector.to_owned(),
                    config: config.clone(),
                    candidates,
                    selected,
                    rule: "unique maximum CurrentHP + personal Shield".into(),
                });
                Ok(pool[selected].clone())
            }
            Err(reason) => {
                Err(self.unresolved_ai_target(ctx, skill, selector, config, candidates, reason))
            }
        }
    }

    pub fn random_error(&self) -> Option<String> {
        if let Some(error) = &self.random.borrow().error {
            return Some(error.clone());
        }
        if self.free_run_rng_seed.is_some() {
            if self.crit_mode != CritMode::Sample {
                return Some("seeded simulation requires CritMode::Sample".into());
            }
            let o = &self.oracle;
            if o.random_chance_oracle_enabled
                || o.v2_modifier_oracle_enabled
                || o.aha_active
                || !o.crit_oracle_queues.is_empty()
                || !o.random_config_oracle.borrow().is_empty()
                || !o.random_chance_oracle.borrow().is_empty()
                || !o.random_chance_mod_oracle.borrow().is_empty()
                || !o.enemy_target_plan.is_empty()
                || !o.enemy_retarget_oracle.borrow().is_empty()
                || !o.ally_retarget_oracle.borrow().is_empty()
                || !o.bound_followup_retarget_oracle.borrow().is_empty()
                || !o.battle_event_retarget_oracle.borrow().is_empty()
                || !o.mod_add_retarget_oracle.borrow().is_empty()
                || !o.enemy_death_order_oracle.is_empty()
                || !o.enemy_action_delay_deltas.is_empty()
                || !o.v2_modifier_timeline.borrow().is_empty()
                || !o.v2_enemy_spawns.is_empty()
                || !o.card_buff_confirmed_light.is_empty()
                || !o.card_buff_observed_dark.is_empty()
            {
                return Some("seeded simulation cannot use replay oracles".into());
            }
        }
        None
    }

    fn controllable_rng(&mut self) -> Result<&mut RandomState, String> {
        if let Some(error) = self.random_error() {
            return Err(error);
        }
        let state = self.random.get_mut();
        if self.free_run_rng_seed.is_none() || state.natural_only {
            return Err("random controls require an exploratory seeded world".into());
        }
        Ok(state)
    }

    pub fn force_random(&mut self, id: RandomId, value: String) -> Result<(), String> {
        let state = self.controllable_rng()?;
        if state.script.is_some()
            || state.rounds_bounce(&id)
            || state.forced.contains_key(&id)
            || state.events.iter().any(|e| e.id == id)
        {
            return Err(format!("conflicting or consumed random event: {id:?}"));
        }
        if let Some(p) = state.pending.as_ref().filter(|p| p.id == id) {
            p.index(&value)?;
        }
        state.forced.insert(id, value);
        Ok(())
    }

    pub fn set_random_script(&mut self, rolls: Vec<f64>) -> Result<(), String> {
        let state = self.controllable_rng()?;
        if state.script.is_some()
            || state.rotating()
            || !state.forced.is_empty()
            || rolls.iter().any(|v| !(0.0..1.0).contains(v))
        {
            return Err("script requires no other controls and rolls in [0,1)".into());
        }
        state.script = Some(rolls.into());
        Ok(())
    }

    pub fn finish_random_controls(&mut self) -> Result<(), String> {
        if let Some(error) = self.random_error() {
            return Err(error);
        }
        let state = self.random.get_mut();
        if let Some(id) = state.forced.keys().next() {
            return Err(format!("unmatched random event: {id:?}"));
        }
        if let Some(rest) = state.script.as_ref().filter(|s| !s.is_empty()) {
            return Err(format!("unused random script values: {}", rest.len()));
        }
        state.script = None;
        state.round_robin.clear();
        state.round_robin_all_from = None;
        Ok(())
    }

    /// Only changes the selected index on the named actor's native bounce draws.
    pub fn round_robin_bounces(&mut self, actor: Option<String>) -> Result<(), String> {
        self.round_robin_bounces_for(actor.as_slice())
    }

    /// Replace the entire rotation atomically; each caster starts at index zero.
    pub fn round_robin_bounces_for(&mut self, actors: &[String]) -> Result<(), String> {
        let mut rotations = FxHashMap::default();
        for actor in actors {
            if self.get_entity(actor).is_none() {
                return Err(format!("unknown bounce actor: {actor}"));
            }
            if rotations.insert(actor.clone(), 0).is_some() {
                return Err(format!("duplicate bounce actor: {actor}"));
            }
        }
        self.set_bounce_rotation(rotations, false)
    }

    /// Include future casters without guessing a roster from the opening lineup.
    pub fn round_robin_all_bounces(&mut self, enabled: bool) -> Result<(), String> {
        self.set_bounce_rotation(FxHashMap::default(), enabled)
    }

    fn set_bounce_rotation(
        &mut self,
        rotations: FxHashMap<String, usize>,
        all: bool,
    ) -> Result<(), String> {
        let state = self.controllable_rng()?;
        if ((all || !rotations.is_empty()) && state.script.is_some())
            || state.forced.keys().any(|id| {
                id.kind == RandomKind::Bounce && (all || rotations.contains_key(&id.actor))
            })
        {
            return Err("bounce control conflicts with active script or forced event".into());
        }
        state.round_robin_all_from = all.then_some(state.events.len());
        state.round_robin = rotations;
        Ok(())
    }

    pub fn require_natural_rng(&mut self) -> Result<(), String> {
        if let Some(error) = self.random_error() {
            return Err(error);
        }
        let state = self.random.get_mut();
        if self.free_run_rng_seed.is_none()
            || state.pause_configs
            || state.pause_bounces
            || state.pause_retargets
            || state.pause_crits
            || state.pause_random_chances
            || state.pause_modifier_chances
            || state.pause_enemy_targets
            || state.pause_resumable
            || state.pending.is_some()
            || !state.forced.is_empty()
            || state.script.is_some()
            || state.rotating()
            || state.controlled_history
        {
            return Err("verification requires an uncontrolled seeded world".into());
        }
        state.natural_only = true;
        Ok(())
    }

    pub(crate) fn pause_resumable(&mut self, enabled: bool) -> Result<(), String> {
        self.controllable_rng()?.pause_resumable = enabled;
        Ok(())
    }

    pub fn pause_random_configs(&mut self, enabled: bool) -> Result<(), String> {
        self.controllable_rng()?.pause_configs = enabled;
        Ok(())
    }

    pub fn pause_bounces(&mut self, enabled: bool) -> Result<(), String> {
        self.controllable_rng()?.pause_bounces = enabled;
        Ok(())
    }

    pub fn pause_retargets(&mut self, enabled: bool) -> Result<(), String> {
        self.controllable_rng()?.pause_retargets = enabled;
        Ok(())
    }

    pub fn pause_crits(&mut self, enabled: bool) -> Result<(), String> {
        self.controllable_rng()?.pause_crits = enabled;
        Ok(())
    }

    // This is a whole-run approximation, not a draw override that Finish can undo.
    pub(crate) fn expect_ordinary_crits(&mut self) -> Result<(), String> {
        let state = self.controllable_rng()?;
        state.expected_crit = true;
        state.controlled_history = true;
        Ok(())
    }

    pub(crate) fn expects_ordinary_crits(&self) -> bool {
        self.random.borrow().expected_crit
    }

    pub(crate) fn audit_deterministic_crits(&mut self) -> Result<(), String> {
        self.controllable_rng()?.audit_deterministic_crits = true;
        Ok(())
    }

    pub(crate) fn first_zero_crit(&self) -> Option<ZeroCrit> {
        self.random.borrow().first_zero_crit.as_deref().cloned()
    }

    pub fn pause_random_chances(&mut self, enabled: bool) -> Result<(), String> {
        self.controllable_rng()?.pause_random_chances = enabled;
        Ok(())
    }

    pub fn pause_modifier_chances(&mut self, enabled: bool) -> Result<(), String> {
        self.controllable_rng()?.pause_modifier_chances = enabled;
        Ok(())
    }

    pub fn pause_enemy_targets(&mut self, enabled: bool) -> Result<(), String> {
        self.controllable_rng()?.pause_enemy_targets = enabled;
        Ok(())
    }

    fn random_id(
        &self,
        ctx: &ExecutionContext,
        kind: RandomKind,
        target: Option<&str>,
    ) -> RandomId {
        // TemplateParamEntityList initially points at the first pool element, not a chosen target.
        let target = match kind {
            RandomKind::Bounce
            | RandomKind::TargetShuffle
            | RandomKind::Retarget
            | RandomKind::RandomSelectInTargetList
            | RandomKind::EnemyTarget => None,
            _ => target.or(ctx.modifier_owner_id.as_deref()),
        };
        let mut id = RandomId {
            kind,
            wave: self.current_wave,
            turn: self.current_turn_id,
            attack: self.attack_seq,
            actor: ctx.caster_id.clone(),
            spawn: self.get_entity(&ctx.caster_id).map_or(0, |e| e.spawn_seq),
            ability: ctx.ability_name.clone(),
            path: self.task_path.clone(),
            target: target.map(str::to_owned),
            target_spawn: target
                .and_then(|t| self.get_entity(t))
                .map_or(0, |e| e.spawn_seq),
            occurrence: 0,
        };
        id.occurrence = self
            .random
            .borrow()
            .counts
            .get(&id.turn)
            .and_then(|turn| turn.get(&id))
            .copied()
            .unwrap_or(0);
        id
    }

    pub(crate) fn random_gap(
        &self,
        ctx: &ExecutionContext,
        kind: RandomKind,
        reason: &str,
    ) -> String {
        let id = self.random_id(ctx, kind, ctx.param_entity_id.as_deref());
        self.record_random_error(format!("{reason}: {id:?}"))
    }

    fn record_random_error(&self, error: String) -> String {
        self.random.borrow_mut().error.get_or_insert(error).clone()
    }

    pub(crate) fn random_number(
        &self,
        ctx: &ExecutionContext,
        kind: RandomKind,
        spec: Option<&Value>,
    ) -> Result<f64, String> {
        let Some(spec) = spec else {
            return Err(self.random_gap(ctx, kind, "missing random parameter"));
        };
        let number = DynamicFloatSpec::from_json(spec, f64::NAN);
        let mut missing = None;
        let result = number.eval(
            |hash| {
                let value = self.resolve_hash_value_or(hash, ctx, f64::NAN);
                if !value.is_finite() {
                    missing = Some(hash);
                }
                value
            },
            f64::NAN,
        );
        if !result.is_finite()
            || missing.is_some()
            || matches!(&number, DynamicFloatSpec::Postfix(e) if e.ops.is_empty())
        {
            return Err(self.random_gap(
                ctx,
                kind,
                &format!("unknown random parameter {spec}, missing hash {missing:?}"),
            ));
        }
        Ok(result)
    }

    pub(crate) fn pick_random_chance(
        &self,
        ctx: &ExecutionContext,
        spec: Option<&Value>,
        can_suspend: bool,
    ) -> Result<Option<bool>, String> {
        let kind = RandomKind::ByRandomChance;
        let chance = self.random_number(ctx, kind, spec)?;
        self.pick_chance(
            ctx,
            kind,
            ctx.param_entity_id.as_deref(),
            chance,
            can_suspend,
        )
    }

    pub(crate) fn pick_modifier_chance(
        &self,
        ctx: &ExecutionContext,
        target: &str,
        name: &str,
        base: f64,
        can_suspend: bool,
    ) -> Result<Option<bool>, String> {
        use crate::status::StatType;
        let kind = RandomKind::ModifierChance;
        let gap = |why: &str| self.random_gap(ctx, kind, &format!("{why}: {name} on {target}"));
        let Some(def) = self.bundle.lookup_modifier(name, &ctx.ability_name) else {
            return Err(gap("missing AddModifier definition"));
        };
        let (Some(source), Some(owner)) =
            (self.get_entity(&ctx.caster_id), self.get_entity(target))
        else {
            return Err(gap("missing AddModifier caster or target"));
        };
        // A self-applied empty marker (e.g. Sushang's Sword Stance roll) is not a debuff.
        if target == ctx.caster_id && def.empty_marker && self.bundle.get_modifier_status_type(def).is_empty() {
            return self.pick_chance(ctx, kind, Some(target), base, can_suspend);
        }
        let flags = &def.behavior_flags;
        let status = self.bundle.get_modifier_status_type(def);
        let has = |flag| self.modifier_engine.has_behavior_flag(target, flag, None);
        // GameCoreConstValue: immunity short-circuits before the status roll.
        if (status == "Debuff" && (has("ImmuneDebuff") || has("Dodge")))
            || (matches!(status, "Debuff" | "Buff" | "Other") && has("STAT_ResistAll"))
            || (flags.contains("STAT_CTRL") && ["Endurance", "EnduranceLogicOnly", "EnduranceEnemyOnly",
                "EnduranceEnemyLogicOnly", "STAT_ForceActionable"].into_iter().any(has))
            || (flags.contains("STAT_DOT") && has("ImmuneDot"))
            || (flags.contains("STAT_AttachWeakness") && has("MuteAttachWeakness"))
            || (flags.contains("STAT_Knowledge") && has("STAT_ImmuneKnowledge"))
        {
            return Ok(Some(false));
        }
        // An explicit Chance may live on the effect carrier rather than its visible status.
        let carrier = status.is_empty() && !def.callbacks_by_event.is_empty();
        if (status != "Debuff" && !carrier)
            || source.is_battle_event || owner.is_battle_event
            || def.dependency_on_add.is_some()
            // Only a mechanical callback needs separate resisted and missed outcomes.
            || [("OnModifierResist", Some(target)), ("OnListenModifierResist", None)]
                .into_iter().any(|(event, owner)| {
                    self.modifier_engine.any_event_callback(&self.bundle, event, owner, |cb| {
                        cb.tasks.iter().any(|task| !task["$type"].as_str()
                            .is_some_and(crate::vm::prunable::is_prunable_presentation_task))
                    })
                })
        {
            return Err(gap("unsupported AddModifier hit or resistance rule"));
        }
        let mut flag_res = 0.0_f64;
        for flag in flags {
            if let Some(&value) = owner.debuff_resist.get(flag.as_str()) {
                if !value.is_finite() {
                    return Err(gap("non-finite AddModifier hit or resistance stat"));
                }
                flag_res = flag_res.max(value.clamp(0.0, 1.0));
            }
        }
        let ehr = self.calculate_entity_stat_ref(&ctx.caster_id, StatType::Ehr, false, None);
        let resistance = self.calculate_entity_stat_ref(target, StatType::EffectRes, false, None);
        if !ehr.is_finite() || !resistance.is_finite() {
            return Err(gap("non-finite AddModifier hit or resistance stat"));
        }
        let chance = base
            * (1.0 + ehr)
            * (1.0 - resistance).max(0.0)
            * (1.0 - flag_res).max(0.0);
        self.pick_chance(ctx, kind, Some(target), chance, can_suspend)
    }

    pub(crate) fn pick_chance(
        &self,
        ctx: &ExecutionContext,
        kind: RandomKind,
        target: Option<&str>,
        chance: f64,
        can_suspend: bool,
    ) -> Result<Option<bool>, String> {
        if !chance.is_finite() {
            return Err(self.random_gap(ctx, kind, "unknown probability"));
        }
        if chance <= 0.0 || chance >= 1.0 {
            if kind == RandomKind::Crit && chance <= 0.0 && self.random.borrow().audit_deterministic_crits
                && self.random.borrow().first_zero_crit.is_none()
            {
                let hit = ZeroCrit {
                    id: self.random_id(ctx, kind, target),
                    cursor: self.random_cursor(),
                    rate: chance,
                };
                self.random.borrow_mut().first_zero_crit = Some(Box::new(hit));
            }
            return Ok(Some(chance >= 1.0));
        }
        let point = RandomPoint {
            id: self.random_id(ctx, kind, target),
            cursor: self.random_cursor(),
            candidates: vec![
                RandomCandidate {
                    value: "true".into(),
                    probability: chance,
                },
                RandomCandidate {
                    value: "false".into(),
                    probability: 1.0 - chance,
                },
            ],
        };
        Ok(self.draw_or_pause(ctx, point, can_suspend)?.map(|i| i == 0))
    }

    pub(crate) fn pick_random_config(
        &self,
        task: &Value,
        ctx: &ExecutionContext,
        can_suspend: bool,
    ) -> Result<Option<usize>, String> {
        let kind = RandomKind::RandomConfig;
        let (Some(tasks), Some(odds)) = (task["TaskList"].as_array(), task["OddsList"].as_array())
        else {
            return Err(self.random_gap(ctx, kind, "missing TaskList or OddsList"));
        };
        if tasks.len() != odds.len() || tasks.iter().any(|v| !v.is_array() && !v.is_object()) {
            return Err(self.random_gap(ctx, kind, "invalid TaskList or OddsList length"));
        }
        if (task.get("RandomCount").is_some()
            && self.random_number(ctx, kind, task.get("RandomCount"))? != 1.0)
            || task.get("RandomMaskKey").is_some()
            || task.get("ContinuousNotRepeat").is_some_and(|v| v != false)
        {
            return Err(self.random_gap(ctx, kind, "unsupported multiple or masked random draws"));
        }
        let weights = odds
            .iter()
            .enumerate()
            .map(|(i, v)| Ok((i.to_string(), self.random_number(ctx, kind, Some(v))?)))
            .collect::<Result<Vec<_>, String>>()?;
        // 4.8 wire 2204, 0x18EFDE340..367, 648..6F5: one roll in [0,sum),
        // first *signed* cumulative weight above it. Only newly covered intervals win.
        if weights.iter().any(|(_, w)| *w < 0.0) {
            let total: f64 = weights.iter().map(|(_, w)| w).sum();
            if !total.is_finite() || total <= 0.0 {
                return Err(self.random_gap(
                    ctx,
                    kind,
                    &format!("invalid random weights {weights:?}"),
                ));
            }
            let mut covered = 0.0;
            let mut cumulative = 0.0;
            let candidates = weights
                .into_iter()
                .map(|(value, weight)| {
                    cumulative += weight;
                    let upper = cumulative.min(total).max(covered);
                    let probability = (upper - covered) / total;
                    covered = upper;
                    RandomCandidate { value, probability }
                })
                .collect();
            let point = RandomPoint {
                id: self.random_id(ctx, kind, ctx.param_entity_id.as_deref()),
                cursor: self.random_cursor(),
                candidates,
            };
            return self.draw_or_pause(ctx, point, can_suspend);
        }
        self.draw_weighted(ctx, kind, weights, can_suspend)
    }

    pub(crate) fn draw_weighted(
        &self,
        ctx: &ExecutionContext,
        kind: RandomKind,
        weights: Vec<(String, f64)>,
        can_suspend: bool,
    ) -> Result<Option<usize>, String> {
        let total: f64 = weights.iter().map(|(_, w)| w).sum();
        if !total.is_finite() || total <= 0.0 || weights.iter().any(|(_, w)| *w < 0.0) {
            return Err(self.random_gap(ctx, kind, &format!("invalid random weights {weights:?}")));
        }
        // UseSkill calls NextDouble even when only one aggro weight is positive.
        if kind != RandomKind::EnemyTarget && weights.iter().filter(|(_, w)| *w > 0.0).count() == 1 {
            return Ok(weights.iter().position(|(_, w)| *w > 0.0));
        }
        let point = RandomPoint {
            id: self.random_id(ctx, kind, ctx.param_entity_id.as_deref()),
            cursor: self.random_cursor(),
            candidates: weights
                .into_iter()
                .map(|(value, weight)| RandomCandidate {
                    value,
                    probability: weight / total,
                })
                .collect(),
        };
        self.draw_or_pause(ctx, point, can_suspend)
    }

    /// System.Random.Next draws even for a one-slot range or target list.
    pub(crate) fn pick_uniform_index(
        &self,
        ctx: &ExecutionContext,
        kind: RandomKind,
        values: impl ExactSizeIterator<Item = String>,
        can_suspend: bool,
    ) -> Result<Option<usize>, String> {
        if values.len() == 0 {
            return Err(self.random_gap(ctx, kind, "empty random index pool"));
        }
        let probability = 1.0 / values.len() as f64;
        let point = RandomPoint {
            id: self.random_id(ctx, kind, ctx.param_entity_id.as_deref()),
            cursor: self.random_cursor(),
            candidates: values
                .map(|value| RandomCandidate { value, probability })
                .collect(),
        };
        self.draw_or_pause(ctx, point, can_suspend)
    }

    pub(super) fn sample_continuous_range(
        &self,
        ctx: &ExecutionContext,
        min: f64,
        max: f64,
    ) -> Result<f64, String> {
        let kind = RandomKind::SetDynamicValueByRandom;
        let id = self.random_id(ctx, kind, ctx.param_entity_id.as_deref());
        if let Some(error) = self.random_error() {
            return Err(error);
        }
        let seed = self.free_run_rng_seed.ok_or("unseeded random event")?;
        let cursor = self.random_cursor();
        if self.random.borrow().pause_configs {
            return Err(self.random_gap(
                ctx,
                kind,
                &format!("continuous range is not exactly enumerable: [{min}, {max})"),
            ));
        }
        if self.random.borrow().forced.contains_key(&id) || self.random.borrow().pending.is_some() {
            return Err(self.random_gap(ctx, kind, "cannot force or override a continuous sample"));
        }
        let span = max - min;
        if !span.is_finite() || span <= 0.0 {
            return Err(self.random_gap(ctx, kind, "invalid continuous random span"));
        }
        let mut state = self.random.borrow_mut();
        let (roll, source) = state
            .roll(seed, cursor, &id)
            .map_err(|error| state.error.get_or_insert(error).clone())?;
        // 4.8 0x18C9AE8E2 -> 0x18FB93B50. Rounding the sum in f64 may reach max.
        let value = (min + roll * span).min(max.next_down());
        let sample = ContinuousSample { min, max, value };
        debug_assert!(sample.valid());
        state.controlled_history |= source != RandomSource::Natural;
        let id = state.record_occurrence(id);
        state.events.push(RandomEvent {
            id,
            cursor,
            candidates: vec![RandomCandidate {
                value: value.to_string(),
                probability: 0.0,
            }],
            selected: 0,
            source,
            continuous: Some(sample),
        });
        Ok(value)
    }

    fn draw_or_pause(
        &self,
        ctx: &ExecutionContext,
        point: RandomPoint,
        can_suspend: bool,
    ) -> Result<Option<usize>, String> {
        let kind = point.id.kind;
        let pause = match kind {
            RandomKind::RandomConfig | RandomKind::SetDynamicValueByRandom => {
                self.random.borrow().pause_configs
            }
            RandomKind::Bounce => self.random.borrow().pause_bounces,
            RandomKind::Retarget
            | RandomKind::TargetShuffle
            | RandomKind::RandomSelectInTargetList => self.random.borrow().pause_retargets,
            RandomKind::Crit => self.random.borrow().pause_crits,
            RandomKind::ByRandomChance => self.random.borrow().pause_random_chances,
            RandomKind::ModifierChance => self.random.borrow().pause_modifier_chances,
            RandomKind::EnemyTarget => self.random.borrow().pause_enemy_targets,
        };
        if pause || (can_suspend && self.random.borrow().pause_resumable) {
            if !can_suspend {
                return Err(self.random_gap(ctx, kind, "unsupported random continuation"));
            }
            if self.random.borrow().pending.is_some() {
                return Err(self.random_gap(ctx, kind, "random continuation already pending"));
            }
            self.random.borrow_mut().pending = Some(point);
            return Ok(None);
        }
        self.commit_draw(point, None)
            .map(Some)
            .map_err(|e| self.record_random_error(e))
    }

    pub(super) fn select_retarget(
        &self,
        map: &serde_json::Map<String, Value>,
        ctx: &ExecutionContext,
        mut matched: Vec<String>,
        can_suspend: bool,
    ) -> Result<RetargetMatches, String> {
        let kind = if map.get("$type").and_then(Value::as_str) == Some("GLOABNLLLEL") {
            RandomKind::Bounce
        } else {
            RandomKind::Retarget
        };
        let Some(max) = map.get("MaxNumber") else {
            // Retain the old no-draw convention only for the already proven inert/commuting visits.
            if matched.len() > 1
                && map
                    .get("TaskList")
                    .and_then(Value::as_array)
                    .is_some_and(|tasks| {
                        !self.presentation_visit(tasks, Some(ctx))
                            && !self.independent_stance_visit(tasks, ctx, &matched)
                            && !self.independent_marker_clear(map, tasks, ctx, &matched)
                    })
            {
                // 4.8 wire 2336: absent MaxNumber is a negative sentinel (0x19F444979).
                // 0x18F983D9B..3DF3 shuffles first and truncates only on a positive limit.
                if map.get("$type").and_then(Value::as_str) == Some("RPG.GameCore.Retarget") {
                    return self.draw_retarget(
                        ctx,
                        kind,
                        RetargetDraw::shuffle(matched),
                        can_suspend,
                    );
                }
                return Err(self.random_gap(
                    ctx,
                    kind,
                    "unknown ByRandom traversal order without MaxNumber",
                ));
            }
            return Ok(RetargetMatches::Ready(matched));
        };
        let limit = self.random_number(ctx, kind, Some(max))?;
        if limit < 0.0 || limit.fract() != 0.0 {
            return Err(self.random_gap(ctx, kind, "invalid random MaxNumber"));
        }
        let cap = limit as usize;
        if cap == 1 {
            if let Some(forced) = self
                .charm_target_override
                .as_ref()
                .filter(|name| matched.contains(name))
            {
                matched.retain(|name| name == forced);
                return Ok(RetargetMatches::Ready(matched));
            }
        }
        let draw = RetargetDraw {
            cap: cap.min(matched.len()),
            pool: matched,
            next: 0,
            reverse: false,
        };
        self.draw_retarget(
            ctx,
            kind,
            draw,
            can_suspend && (cap == 1 || kind == RandomKind::Retarget),
        )
    }

    pub(super) fn draw_retarget(
        &self,
        ctx: &ExecutionContext,
        kind: RandomKind,
        mut draw: RetargetDraw,
        can_suspend: bool,
    ) -> Result<RetargetMatches, String> {
        // 4.8 0x19872C60B..6B4: TargetShuffle and uncapped Retarget each swap the
        // random index with m-1, shrinking the live prefix without a final singleton roll.
        while draw.next < draw.cap.min(draw.pool.len().saturating_sub(1)) {
            let pool = if draw.reverse {
                &draw.pool[..draw.pool.len() - draw.next]
            } else {
                &draw.pool[draw.next..]
            };
            let Some(index) =
                self.pick_uniform_index(ctx, kind, pool.iter().cloned(), can_suspend)?
            else {
                return Ok(RetargetMatches::Paused(draw));
            };
            draw.accept(index)?;
        }
        draw.pool.truncate(draw.cap);
        Ok(RetargetMatches::Ready(draw.pool))
    }

    // No ordering draw is needed for a full sweep with at most one effective removal.
    // The executor still runs every task and the original removal lifecycle.
    fn independent_marker_clear(
        &self,
        map: &serde_json::Map<String, Value>,
        tasks: &[Value],
        ctx: &ExecutionContext,
        matched: &[String],
    ) -> bool {
        let [remove] = tasks else { return false };
        let Some(name) = remove["ModifierName"]["Value"].as_str() else {
            return false;
        };
        if name.is_empty()
            || name == "ParamModifier"
            || map.len() != 4
            || map.get("$type").and_then(Value::as_str) != Some("RPG.GameCore.Retarget")
            || !map.contains_key("TargetType")
            || *remove
                != serde_json::json!({"$type":"RPG.GameCore.RemoveModifier",
                "TargetType":{"$type":"RPG.GameCore.TargetAlias","Alias":"ParamEntity"},
                "ModifierName":{"Value":name}})
            || !self
                .bundle
                .lookup_modifier(name, &ctx.ability_name)
                .is_some_and(|def| def.empty_marker)
        {
            return false;
        }
        let engine = &self.modifier_engine;
        let mut active = matched
            .iter()
            .flat_map(|owner| engine.owner_modifier_uids_slice(owner, Some(name)))
            .filter_map(|&uid| engine.get_modifier(uid));
        let Some(m) = active.next() else { return true };
        let owner = &m.owner_id;
        if active.next().is_some()
            || !self
                .bundle
                .get_modifier_by_id(m.def_id)
                .is_some_and(|def| def.empty_marker && def.name == name)
            || m.stats_detached
            || !m.reference_mod_name.is_empty()
            || !m.status_type.is_empty()
            || !m.properties.is_empty()
            || !m.convert_properties.is_empty()
            || !m.behavior_flags.is_empty()
            || !m.dynamic_values.is_empty()
            || !m.custom_strings.is_empty()
            || m.shield_value != 0.0
            || m.team_block_cur != 0.0
            || m.single_block_cur != 0.0
            || m.attached_departed
            || m.attached_unselectable
            || !m.attached_unselectable_team_entries.is_empty()
            || m.enabled_negative_hp
            || m.applied_lock_action_delay
            || !m.stacked_weaknesses.is_empty()
            || !m.weak_resistance_deltas.is_empty()
            || !m.stacked_status_resistance.is_empty()
            || m.stacked_red_stance != (0.0, 0)
            || !m.attached_blocked_commands.is_empty()
            || m.is_halo
            || m.halo_parent_uid.is_some()
            || !m.sub_modifier_links.is_empty()
            || m.dependency_on_remove.is_some()
            || !engine
                .collect_dependency_on_remove_uids(owner, name, m.uid, false)
                .is_empty()
            || engine.has_event_listeners("OnModifierRemove", Some(owner))
            || self
                .pending_clamped_prop_deltas
                .keys()
                .any(|(target, _)| target == owner)
        {
            return false;
        }
        // destroy_modifier_with_lifecycle also polls the owner's property watchers.
        for &uid in engine.apc_watcher_slice_for_owner(owner) {
            let Some(watch) = engine.get_modifier(uid) else {
                continue;
            };
            let Some(def) = self.bundle.get_modifier_by_id(watch.def_id) else {
                return false;
            };
            if def
                .on_property_change
                .iter()
                .enumerate()
                .any(|(index, prop)| {
                    self.last_apc_val.get(&(uid, index))
                        != Some(&self.read_property(owner, &prop.property))
                })
            {
                return false;
            }
        }
        use super::ir::{CompiledPred, CompiledPredNode, CompiledTask};
        let callbacks = engine.collect_event_callbacks_compact(
            &self.bundle,
            "OnListenModifierRemove",
            None,
            None,
            Some(owner),
            None,
            None,
            None,
            Some(&self.entities),
            false,
        );
        callbacks.into_iter().all(|cb| {
            cb.compiled_tasks.iter().all(|task| {
                let CompiledTask::PredicateTaskList { pred, failed, .. } = task else {
                    return false;
                };
                let CompiledPredNode::And { items, inverse: false } = pred.as_ref() else {
                    return false;
                };
                // The first conjunction term must reject this name before any other predicate runs.
                let Some(CompiledPredNode::Any { items: names, inverse: false }) = items.first() else {
                    return false;
                };
                failed.is_empty() && !names.is_empty() && names.iter().all(|leaf| {
                    matches!(leaf, CompiledPredNode::Leaf {
                        pred: CompiledPred::CheckModifierCallBackName { mod_name, inverse: false }, ..
                    } if mod_name.as_ref() != name)
                })
            })
        })
    }

    // Only the param entity changes when a single, owner-sourced hit cannot break
    // any of the matched bars and no pre-stance callback observes the visit order.
    fn independent_stance_visit(
        &self,
        tasks: &[Value],
        ctx: &ExecutionContext,
        matched: &[String],
    ) -> bool {
        let (Some((first, rest)), Some(owner)) =
            (tasks.split_first(), ctx.modifier_owner_id.as_deref())
        else {
            return false;
        };
        if first["$type"] != "RPG.GameCore.PredicateTaskList"
            || first["Predicate"]["$type"] != "RPG.GameCore.ByCompareDynamicValue"
            || !self.presentation_visit(rest, None)
        {
            return false;
        }
        ["SuccessTaskList", "FailedTaskList"].iter().all(|key| {
            let Some([hit]) = first[*key].as_array().map(Vec::as_slice) else {
                return false;
            };
            if hit["$type"] != "RPG.GameCore.DamageStance"
                || hit["AttackerTargetType"]["Alias"] != "ModifierOwnerEntity"
                || hit.get("TargetType").is_some()
                || hit.get("DefenderTargetType").is_some()
            {
                return false;
            }
            let value = self.stance_damage_value(hit.as_object().unwrap(), ctx, owner);
            matched.iter().all(|name| {
                self.get_entity(name)
                    .is_some_and(|e| !e.is_broken && e.current_toughness - value > 1e-6)
                    && self.inert_stance_listeners(name, owner)
            })
        })
    }

    fn inert_stance_listeners(&self, target: &str, attacker: &str) -> bool {
        use super::ir::{CompiledPred, CompiledPredNode, CompiledTargetAlias, CompiledTask};
        let callbacks = self.modifier_engine.collect_event_callbacks_compact(
            &self.bundle,
            "OnBeforeBeingStanceDamage",
            Some(target),
            None,
            Some(attacker),
            None,
            None,
            None,
            Some(&self.entities),
            false,
        );
        // The common super-break counter only runs if one of its behavior flags is present.
        callbacks.into_iter().all(|cb| {
            cb.compiled_tasks.iter().all(|task| {
                let CompiledTask::PredicateTaskList { pred, failed, .. } = task else {
                    return false;
                };
                let CompiledPredNode::Any {
                    items,
                    inverse: false,
                } = pred.as_ref()
                else {
                    return false;
                };
                failed.is_empty()
                    && items.iter().all(|p| {
                        let CompiledPredNode::Leaf {
                            pred:
                                CompiledPred::ContainBehaviorFlag {
                                    target: alias,
                                    flag,
                                    inverse: false,
                                },
                            ..
                        } = p
                        else {
                            return false;
                        };
                        let name = match alias {
                            CompiledTargetAlias::ModifierOwnerEntity => target,
                            CompiledTargetAlias::ParamEntity => attacker,
                            _ => return false,
                        };
                        !self.modifier_engine.has_behavior_flag(name, flag, None)
                    })
            })
        })
    }

    // Uncapped visits to UI markers do not specify a combat draw. Never assume that
    // an arbitrary sequence of effects (e.g. damage on each target) commutes.
    fn presentation_visit(&self, tasks: &[Value], marker_ctx: Option<&ExecutionContext>) -> bool {
        tasks
            .iter()
            .all(|task| match task["$type"].as_str().unwrap_or_default() {
                "RPG.GameCore.PredicateTaskList" => {
                    ["SuccessTaskList", "FailedTaskList", "FailTaskList"]
                        .iter()
                        .all(|k| {
                            task.get(k).is_none_or(|branch| {
                                branch
                                    .as_array()
                                    .is_some_and(|tasks| self.presentation_visit(tasks, marker_ctx))
                            })
                        })
                }
                "RPG.GameCore.AddModifier" if marker_ctx.is_some() => {
                    let name = super::predicates::str_val(task.get("ModifierName"));
                    self.bundle
                        .lookup_modifier(&name, &marker_ctx.unwrap().ability_name)
                        .is_some_and(|m| {
                            !m.ui_priority.is_empty()
                                && m.static_properties.is_empty()
                                && m.sub_modifiers.is_empty()
                                && m.on_property_change.is_empty()
                                && m.on_dynamic_value_change.is_empty()
                                && m.on_elation_point_change.is_empty()
                                && m.behavior_flags.iter().all(|f| {
                                    matches!(
                                        f.as_str(),
                                        "ListenBattleEventSkill" | "RemoveWhenCasterDead"
                                    )
                                })
                                && m.callbacks_by_event
                                    .values()
                                    .flatten()
                                    .all(|cb| self.presentation_visit(&cb.tasks, None))
                        })
                }
                other => super::prunable::is_prunable_presentation_task(other),
            })
    }

    pub(crate) fn sample_targets(
        &self,
        ctx: &ExecutionContext,
        pool: &mut Vec<String>,
    ) -> Result<(), String> {
        let draw = RetargetDraw::shuffle(std::mem::take(pool));
        let RetargetMatches::Ready(shuffled) =
            self.draw_retarget(ctx, RandomKind::TargetShuffle, draw, false)?
        else {
            return Err("unexpected synchronous target shuffle suspension".into());
        };
        *pool = shuffled;
        Ok(())
    }

    pub(crate) fn resolve_enemy_target(
        &mut self,
        id: &RandomId,
        choice: Option<&str>,
    ) -> Result<Vec<String>, String> {
        if id.kind != RandomKind::EnemyTarget {
            return Err(format!("expected an enemy target event: {id:?}"));
        }
        let index = self.resolve_random(id, choice)?;
        // Use the committed pool, never run the AI or filter the team a second time.
        let state = self.random.get_mut();
        let event = state.events.last().expect("resolved enemy target");
        Ok(vec![event.candidates[index].value.clone()])
    }

    pub(crate) fn resolve_random(
        &mut self,
        id: &RandomId,
        choice: Option<&str>,
    ) -> Result<usize, String> {
        let point = self.pending_random().ok_or("no pending random event")?;
        if &point.id != id {
            return Err(format!("wrong random event: {id:?}"));
        }
        let index = self.commit_draw(point, choice)?;
        self.random.get_mut().pending = None;
        Ok(index)
    }

    fn commit_draw(&self, point: RandomPoint, choice: Option<&str>) -> Result<usize, String> {
        if let Some(error) = self.random_error() {
            return Err(error);
        }
        let seed = self.free_run_rng_seed.ok_or("unseeded random event")?;
        let mut state = self.random.borrow_mut();
        if point.cursor != state.events.len() as u64
            || state.pending.as_ref().is_some_and(|p| p != &point)
        {
            return Err(format!("stale or unresolved random event: {:?}", point.id));
        }
        let forced = state.forced.get(&point.id).map(String::as_str);
        if choice.is_some()
            && (state.natural_only
                || state.script.is_some()
                || forced.is_some()
                || state.rounds_bounce(&point.id))
        {
            return Err("random choice conflicts with active controls".into());
        }
        let (selected, source) = if let Some(value) = choice.or(forced) {
            (point.index(value)?, RandomSource::Forced)
        } else if let Some(since) = state
            .round_robin_all_from
            .filter(|_| point.id.kind == RandomKind::Bounce)
        {
            (state.next_bounce(&point, since)?, RandomSource::RoundRobin)
        } else if let Some(next) = state
            .round_robin
            .get_mut(&point.id.actor)
            .filter(|_| point.id.kind == RandomKind::Bounce)
        {
            let index = *next % point.candidates.len();
            *next += 1;
            (index, RandomSource::RoundRobin)
        } else {
            let (roll, source) = state.roll(seed, point.cursor, &point.id)?;
            let uniform = match point.id.kind {
                RandomKind::SetDynamicValueByRandom
                | RandomKind::RandomSelectInTargetList
                | RandomKind::TargetShuffle
                | RandomKind::Retarget => true,
                RandomKind::EnemyTarget => point
                    .candidates
                    .windows(2)
                    .all(|pair| pair[0].probability == pair[1].probability),
                _ => false,
            };
            let selected = if uniform {
                (roll * point.candidates.len() as f64) as usize
            } else {
                let mut sum = 0.0;
                let mut selected = 0;
                for (i, candidate) in point.candidates.iter().enumerate() {
                    if candidate.probability == 0.0 {
                        continue;
                    }
                    selected = i;
                    sum += candidate.probability;
                    if roll < sum {
                        break;
                    }
                }
                selected
            };
            (selected, source)
        };
        state.controlled_history |= source != RandomSource::Natural;
        state.forced.remove(&point.id);
        let id = state.record_occurrence(point.id);
        state.events.push(RandomEvent {
            id,
            cursor: point.cursor,
            candidates: point.candidates,
            selected,
            source,
            continuous: None,
        });
        Ok(selected)
    }
}

impl RandomPoint {
    fn index(&self, value: &str) -> Result<usize, String> {
        self.candidates
            .iter()
            .position(|c| c.value == value && c.probability > 0.0)
            .ok_or_else(|| format!("invalid random choice {value:?}: {:?}", self.id))
    }
}

#[cfg(test)]
mod rules_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::{Entity, EntityId};
    use serde_json::json;

    pub(super) fn seeded() -> BattleWorld {
        let mut world = BattleWorld::new();
        world.set_free_run_rng_seed(Some(71));
        world
    }

    #[test]
    fn exploratory_pauses_preserve_synchronous_draws_and_strict_errors() {
        let ctx = ExecutionContext::new("actor", "skill");
        let mut search = seeded();
        search.pause_resumable(true).unwrap();
        assert!(search.require_natural_rng().is_err());
        let baseline = seeded();
        for can_suspend in [false, true] {
            let draw = |w: &BattleWorld| {
                w.pick_chance(&ctx, RandomKind::ByRandomChance, None, 0.5, can_suspend).unwrap()
            };
            let expected = draw(&baseline);
            let observed = draw(&search);
            if can_suspend {
                assert_eq!(observed, None);
                let point = search.pending_random().unwrap();
                let i = search.resolve_random(&point.id, None).unwrap();
                assert_eq!(Some(i == 0), expected);
            } else {
                assert_eq!(observed, expected);
            }
            assert_eq!(search.random_events(), baseline.random_events());
        }
        search.pause_random_chances(true).unwrap();
        assert!(search.pick_chance(&ctx, RandomKind::ByRandomChance, None, 0.5, false).is_err());
    }

    #[test]
    fn observing_draws_retains_the_original_candidates_across_later_commits() {
        let world = seeded();
        let ctx = ExecutionContext::new("actor", "skill");
        let draw = || {
            world
                .pick_chance(&ctx, RandomKind::ByRandomChance, None, 0.5, false)
                .unwrap()
        };
        draw();
        let before = world.random_history();
        let mut edited = world.random_history();
        edited[0].candidates.clear();
        draw();
        let after = world.random_history();
        assert_eq!(
            (before.len(), after.len(), world.random_cursor()),
            (1, 2, 2)
        );
        assert_eq!(before[0].candidates.len(), 2);
        assert_eq!(after.iter().next(), before.last());
        let original = world.random_events();
        assert_eq!(after, original);
        assert_eq!(
            serde_json::to_vec(&after).unwrap(),
            serde_json::to_vec(&original).unwrap()
        );
        assert_eq!(after.into_iter().collect::<Vec<_>>(), original);
    }

    #[test]
    fn add_modifier_chance_samples_each_live_target_and_preserves_task_tails() {
        let mut world = seeded();
        let mut caster = Entity::new(EntityId(1), "enemy", 100.0, 1000.0, true);
        caster.base_effect_hit_rate = 0.36;
        world.add_entity(caster);
        for (i, resistance) in [0.5, 0.7944000115, 1.0, 0.0].into_iter().enumerate() {
            let mut ally = Entity::new(
                EntityId(i as u32 + 2),
                format!("hero{i}"),
                100.0,
                1000.0,
                false,
            );
            ally.base_effect_res = resistance;
            world.add_entity(ally);
        }
        world
            .bundle_mut()
            .modifier_status_types
            .insert("down".into(), "Debuff".into());
        world.bundle_mut().load_global_modifier_value("down", &json!({"BehaviorFlagList":["STAT_DefenceDown"], "_CallbackList":[{
            "Event":"OnStack", "CallbackConfig":[{"$type":"RPG.GameCore.StackProperty", "TargetType":{"Alias":"ModifierOwnerEntity"}, "Property":"DefenceAddedRatio", "PropertyValue":-0.15}]
        }]}));
        let task = json!({"$type":"RPG.GameCore.AddModifier", "TargetType":{"Alias":"AllEnemy"}, "ModifierName":{"Value":"down"},
            "Chance":{"IsDynamic":true, "PostfixExpr":{"OpCodes":"AQAR", "FixedValues":[], "DynamicHashes":[242280286]}},
            "SuccessTaskList":[{"$type":"RPG.GameCore.ModifyTeamBoostPoint", "AddValue":1}],
            "FailTaskList":[{"$type":"RPG.GameCore.ModifyTeamBoostPoint", "AddValue":-1}]
        });
        let mut ctx = ExecutionContext::new("enemy", "cast");
        ctx.local_dynamics.insert(242280286, 1.0);
        let run = |w: &mut BattleWorld, task: &Value| w.execute_task(task, &mut ctx.clone());
        let mut gate = world.clone();
        gate.pause_modifier_chances(true).unwrap();
        assert!(gate.require_natural_rng().is_err());
        assert!(gate
            .pick_modifier_chance(&ctx, "hero0", "down", 1.0, true)
            .unwrap()
            .is_none());
        let point = gate.pending_random().unwrap();
        assert_eq!(point.id.target.as_deref(), Some("hero0"));
        assert_eq!(point.id.kind, RandomKind::ModifierChance);
        assert_eq!(gate.random_cursor(), 0);
        assert_eq!(gate.resolve_random(&point.id, Some("false")), Ok(1));
        let mut controlled = world.clone();
        controlled.set_random_script(vec![0.9, 0.2]).unwrap();
        run(&mut controlled, &task).unwrap();
        controlled.finish_random_controls().unwrap();
        let draws = controlled.random_events();
        assert_eq!(draws.len(), 2);
        for (i, probability) in [0.68, 0.27961598436].into_iter().enumerate() {
            assert_eq!(draws[i].id.kind, RandomKind::ModifierChance);
            assert_eq!(draws[i].id.target, Some(format!("hero{i}")));
            assert!((draws[i].candidates[0].probability - probability).abs() < 1e-12);
            assert_eq!(draws[i].selected, 1 - i);
        }
        assert_eq!(controlled.sp.current_sp, 3);
        for (i, applied) in [false, true, false, true].into_iter().enumerate() {
            let owner = format!("hero{i}");
            assert_eq!(
                controlled
                    .modifier_engine
                    .has_modifier(&owner, "down", None),
                applied
            );
            assert_eq!(
                controlled
                    .modifier_engine
                    .get_modifier_property_sum(&owner, "DefenceAddedRatio"),
                if applied { -0.15 } else { 0.0 }
            );
        }
        let mut forced = world.clone();
        forced
            .force_random(draws[1].id.clone(), "false".into())
            .unwrap();
        run(&mut forced, &task).unwrap();
        forced.finish_random_controls().unwrap();
        assert!(!forced.modifier_engine.has_modifier("hero1", "down", None));
        let mut natural = world.clone();
        natural.require_natural_rng().unwrap();
        assert!(natural.pause_modifier_chances(true).is_err());
        run(&mut natural, &task).unwrap();
        assert!(natural
            .random_events()
            .iter()
            .all(|e| e.source == RandomSource::Natural));
        let mut invalid = task.clone();
        invalid["Chance"]["PostfixExpr"]["DynamicHashes"][0] = json!(999);
        assert!(run(&mut world.clone(), &invalid)
            .unwrap_err()
            .contains("missing hash"));
        for unsupported in ["ResistedTaskList", "InheritCaster", "MaxTargetCount"] {
            let mut invalid = task.clone();
            invalid[unsupported] = json!(true);
            assert!(run(&mut world.clone(), &invalid).is_err());
        }
        let mut protected = world.clone();
        protected
            .get_entity_mut("hero0")
            .unwrap()
            .debuff_resist
            .insert("STAT_DefenceDown".into(), 0.25);
        protected.pause_modifier_chances(true).unwrap();
        assert!(protected
            .pick_modifier_chance(&ctx, "hero0", "down", 1.0, true)
            .unwrap()
            .is_none());
        let reduced = protected.pending_random().unwrap();
        assert!((reduced.candidates[0].probability - 0.68 * 0.75).abs() < 1e-12);
        let mut neg_resist = world.clone();
        neg_resist
            .get_entity_mut("hero0")
            .unwrap()
            .debuff_resist
            .insert("STAT_DefenceDown".into(), -0.25);
        run(&mut neg_resist, &task).unwrap();
        assert!((neg_resist.random_events()[0].candidates[0].probability - 0.68).abs() < 1e-12);
        let mut immune = world.clone();
        immune.bundle_mut().load_global_modifier_value("guard", &json!({"BehaviorFlagList":["ImmuneDebuff"]}));
        immune.grant_modifier_simple("hero0", "hero0", "guard").unwrap();
        assert_eq!(immune.pick_modifier_chance(&ctx, "hero0", "down", 1.0, true), Ok(Some(false)));
        assert_eq!(immune.random_cursor(), 0);
        for event in ["OnModifierResist", "OnListenModifierResist"] {
            let mut observed = world.clone();
            let mut tasks = vec![json!({"$type":"RPG.GameCore.DebugLog", "Message":"_"})];
            for name in ["trace", "effect"] {
                observed.bundle_mut().load_global_modifier_value(name, &json!({
                    "_CallbackList":[{"Event":event, "CallbackConfig":tasks}]
                }));
                observed.grant_modifier_simple("hero0", "hero0", name).unwrap();
                let mut branch = observed.clone();
                if name == "trace" {
                    branch.pause_modifier_chances(true).unwrap();
                    assert_eq!(branch.pick_modifier_chance(&ctx, "hero0", "down", 1.0, true), Ok(None));
                    assert_eq!(branch.pending_random(), Some(point.clone()));
                } else {
                    assert!(run(&mut branch, &task).unwrap_err().contains("resistance rule"));
                    assert_eq!(branch.random_cursor(), 0);
                }
                tasks.push(json!({"$type":"RPG.GameCore.ModifyTeamBoostPoint", "AddValue":1}));
            }
        }
        let mut plain = task;
        plain.as_object_mut().unwrap().remove("Chance");
        run(&mut world, &plain).unwrap();
        assert!(world.modifier_engine.has_modifier("hero2", "down", None));
        assert_eq!(world.random_cursor(), 0);
    }

    #[test]
    fn taunt_resistance_marker_is_reset_per_target_and_never_used_for_other_failure_tails() {
        let mut world = seeded();
        let mut enemy = Entity::new(EntityId(1), "enemy", 100.0, 1000.0, true);
        enemy.base_effect_hit_rate = 0.144;
        world.add_entity(enemy);
        for (i, name) in ["first", "second"].into_iter().enumerate() {
            let mut ally = Entity::new(EntityId(i as u32 + 2), name, 100.0, 1000.0, false);
            ally.base_effect_res = 0.5;
            world.add_entity(ally);
        }
        world.bundle_mut().load_global_modifier_value("taunt", &json!({"StatusType":"Debuff",
            "BehaviorFlagList":["Taunt","RemoveWhenCasterDead","RemoveWhenCasterUnstage"],
            "TargetSelectRestrictType":"EnemySelect", "TargetSelectRestrict":{"$type":"RPG.GameCore.TargetAlias","Alias":"Caster"}}));
        let reset = json!({"$type":"RPG.GameCore.DefineDynamicValue", "ContextScope":"TargetEntity",
            "TargetType":{"$type":"RPG.GameCore.TargetAlias","Alias":"Caster"}, "DynamicKey":{"Value":"ResistedFlag"}});
        let mut set = reset.clone();
        set["ResetValue"] = json!({"IsDynamic":false,"FixedValue":{"Value":1}});
        let task = json!({"$type":"RPG.GameCore.AddModifier", "TargetType":{"Alias":"AbilityTargetEntity"},
            "Chance":0.5, "ModifierName":"taunt", "LifeTime":2,
            "ResistedTaskList":[set], "FailTaskList":[{"$type":"RPG.GameCore.PredicateTaskList",
                "Predicate":{"$type":"RPG.GameCore.ByCompareDynamicValue", "ContextScope":"TargetEntity",
                    "DynamicKey":{"Value":"ResistedFlag"}, "CompareType":"Equal", "CompareValue":{"IsDynamic":false,"FixedValue":{"Value":0}}},
                "SuccessTaskList":[],"FailedTaskList":[]}]});
        world.set_random_script(vec![0.9, 0.2]).unwrap();
        let mut ctx = ExecutionContext::new("enemy", "taunt-cast");
        let key = ("enemy".to_owned(), crate::expr::dotnet_hash("ResistedFlag"));
        for (name, applied) in [("first", false), ("second", true)] {
            ctx.ability_target_ids = vec![name.to_owned()];
            let mut stale = world.clone();
            assert!(stale.execute_task(&task, &mut ctx.clone()).is_err());
            assert_eq!(stale.random_cursor(), world.random_cursor());
            world.execute_task(&reset, &mut ctx).unwrap();
            assert_eq!(world.entity_dynamics.get(&key), Some(&0.0));
            let mut invalid = task.clone();
            invalid["FailTaskList"][0]["SuccessTaskList"] = json!([reset]);
            assert!(world
                .clone()
                .execute_task(&invalid, &mut ctx.clone())
                .is_err());
            world.execute_task(&task, &mut ctx).unwrap();
            assert_eq!(
                world.modifier_engine.has_modifier(name, "taunt", None),
                applied
            );
            assert_eq!(
                world.entity_dynamics.get(&key).copied(),
                Some(if applied { 0.0 } else { 1.0 })
            );
        }
        world.finish_random_controls().unwrap();
        assert_eq!(world.random_cursor(), 2);
        assert_eq!(world.random_events()[0].candidates[0].probability, 0.286);
    }

    #[test]
    fn sampled_damage_and_predicate_are_reproducible_without_observer_draws() {
        let mut world = seeded();
        let mut actor = Entity::new(EntityId(1), "actor", 100.0, 1000.0, false);
        actor.base_atk = 100.0;
        actor.base_crit_rate = 0.25;
        actor.base_crit_dmg = 1.0;
        world.add_entity(actor);
        world.add_entity(Entity::new(EntityId(2), "target", 100.0, 10000.0, true));
        world.bundle_mut().load_ability_value("hit", &json!({"OnStart":[
            {"$type":"RPG.GameCore.PredicateTaskList", "Predicate":{"$type":"RPG.GameCore.ByRandomChance", "Chance":0.4},
             "SuccessTaskList":[{"$type":"RPG.GameCore.ModifyTeamBoostPoint","AddValue":1}]},
            {"$type":"RPG.GameCore.DamageByAttackProperty","TargetType":{"Alias":"AbilityTargetEntity"},
             "AttackProperty":{"DamageProperty":"Attack","DamagePercentage":1.0}}]}));
        let hit = |w: &mut BattleWorld| {
            let mut ctx = ExecutionContext::new("actor", "hit");
            ctx.ability_target_ids.push("target".into());
            w.execute_ability("hit", ctx, "OnStart").unwrap();
        };
        let mut branch = world.clone();
        hit(&mut branch);
        let events = branch.random_events();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].id.kind, RandomKind::ByRandomChance);
        assert_eq!(events[1].id.kind, RandomKind::Crit);
        assert_eq!(events[1].candidates[0].probability, 0.25);
        assert_eq!(world.random_cursor(), 0);
        assert!(world.random_events().is_empty() && world.pending_random().is_none());
        for (roll, sp, multiplier) in [(0.99, 3, 1.0), (0.0, 4, 2.0)] {
            let mut scripted = world.clone();
            scripted.set_random_script(vec![roll; 2]).unwrap();
            hit(&mut scripted);
            scripted.finish_random_controls().unwrap();
            assert_eq!(scripted.sp.current_sp, sp);
            assert_eq!(scripted.damage_log[0].breakdown.crit_mult, multiplier);
            assert!(scripted.require_natural_rng().is_err());
        }
        hit(&mut world);
        assert_eq!(events, world.random_events());
        assert_eq!(world.random_cursor(), 2);
        world.require_natural_rng().unwrap();
        assert!(world
            .force_random(events[0].id.clone(), "true".into())
            .is_err());
        assert!(world.set_random_script(vec![0.1]).is_err());
        assert!(world.pause_random_configs(true).is_err());
    }

    #[test]
    fn missing_weights_and_unfulfilled_controls_do_not_silently_fall_back() {
        let mut ctx = ExecutionContext::new("caster", "test");
        let draw = |weights: Value| json!({"$type":"RPG.GameCore.RandomConfig", "OddsList":weights, "TaskList":[[],[]]});
        let mut w = seeded();
        w.execute_task(&draw(json!([0, 2])), &mut ctx).unwrap();
        assert_eq!(w.random_cursor(), 0);
        for odds in [
            json!([0, 0]),
            json!([1]),
            json!([-1, 1]),
            json!([1,{"IsDynamic":true,"DynamicKey":{"Hash":123}}]),
        ] {
            let mut bad = w.clone();
            assert!(bad.execute_task(&draw(odds), &mut ctx).is_err());
            assert!(bad.random_error().unwrap().contains("RandomConfig"));
            assert_eq!(bad.random_cursor(), 0);
        }
        let mut bad = w.clone();
        assert!(bad.execute_task(&json!({"$type":"RPG.GameCore.PredicateTaskList","Predicate":{"$type":"RPG.GameCore.ByRandomChance"}}), &mut ctx).is_err());
        assert!(bad.random_error().unwrap().contains("ByRandomChance"));
        let task = draw(json!([1, 1]));
        let mut scripted = w.clone();
        scripted.set_random_script(vec![0.4]).unwrap();
        assert_eq!(scripted.remaining_random_script(), Some(1));
        assert!(scripted.finish_random_controls().is_err());
        scripted.execute_task(&task, &mut ctx).unwrap();
        assert_eq!(scripted.remaining_random_script(), Some(0));
        assert_eq!(w.remaining_random_script(), None);
        assert!(scripted
            .execute_task(&task, &mut ctx)
            .unwrap_err()
            .contains("exhausted"));
        let mut id = scripted.random_events()[0].id.clone();
        id.wave += 1;
        w.force_random(id, "0".into()).unwrap();
        w.execute_task(&task, &mut ctx).unwrap();
        assert!(w
            .finish_random_controls()
            .unwrap_err()
            .contains("unmatched"));
        assert_eq!(w.random_events()[0].source, RandomSource::Natural);
    }

    #[test]
    fn prepared_point_validates_before_advancing() {
        let mut world = seeded();
        world.pause_random_configs(true).unwrap();
        let task = json!({"OddsList":[3,25],"TaskList":[[],[]]});
        let ctx = ExecutionContext::new("caster", "ability");
        assert_eq!(world.pick_random_config(&task, &ctx, true).unwrap(), None);
        let point = world.pending_random().unwrap();
        assert!(world.resolve_random(&point.id, Some("2")).is_err());
        assert_eq!(world.pending_random().as_ref(), Some(&point));
        assert_eq!(world.random_cursor(), 0);
        for (value, index) in [("1", 1), ("0", 0)] {
            let mut branch = world.clone();
            assert_eq!(
                branch.resolve_random(&point.id, Some(value)).unwrap(),
                index
            );
            assert_eq!(branch.random_cursor(), 1);
            assert!(branch.pending_random().is_none());
        }
        assert_eq!(world.random_cursor(), 0);
        let replay = seeded();
        let picked = replay
            .pick_random_config(&task, &ctx, false)
            .unwrap()
            .unwrap();
        assert_eq!(world.resolve_random(&point.id, None).unwrap(), picked);
        assert_eq!(world.random_events(), replay.random_events());
    }

    #[test]
    fn random_chance_gate_reads_live_values_and_refuses_unsupported_callers() {
        use crate::vm::predicates::eval_predicate;
        let mut world = seeded();
        world.pause_random_chances(true).unwrap();
        assert!(world.require_natural_rng().is_err());
        let mut ctx = ExecutionContext::new("actor", "listener");
        ctx.param_entity_id = Some("spender".into());
        // 4.8.0 Avatar_SilverWolf999_00_Ability.json:10057-68, TriggerItemChance.
        let pred = json!({"$type":"RPG.GameCore.ByRandomChance", "Chance":{"IsDynamic":true,
            "PostfixExpr":{"OpCodes":"AQAR", "FixedValues":[], "DynamicHashes":[-982773681]}}});
        let spec = pred.get("Chance");
        assert!(world.clone().pick_random_chance(&ctx, spec, true).is_err());
        ctx.local_dynamics.insert(-982773681, 0.0);
        assert_eq!(world.pick_random_chance(&ctx, spec, true), Ok(Some(false)));
        assert!(world.pending_random().is_none());
        ctx.local_dynamics.insert(-982773681, 0.625);
        let unsupported = world.clone();
        assert!(eval_predicate(&unsupported, Some(&pred), &ctx).is_err());
        assert!(unsupported
            .random_error()
            .unwrap()
            .contains("unsupported random continuation"));
        let mut direct = world.clone();
        direct.pause_random_chances(false).unwrap();
        direct.require_natural_rng().unwrap();
        assert!(direct.pause_random_chances(true).is_err());
        let natural = eval_predicate(&direct, Some(&pred), &ctx).unwrap();
        assert_eq!(world.pick_random_chance(&ctx, spec, true), Ok(None));
        let point = world.pending_random().unwrap();
        assert_eq!(point.id.target.as_deref(), Some("spender"));
        assert_eq!(point.candidates[0].probability, 0.625);
        assert_eq!(point.cursor, 0);
        assert_eq!(world.resolve_random(&point.id, None).unwrap() == 0, natural);
        assert_eq!(world.random_events(), direct.random_events());
    }

    #[test]
    fn occurrence_counts_are_local_to_each_fork_and_keep_old_turns() {
        let mut root = seeded();
        let ctx = ExecutionContext::new("actor", "attack");
        let draw = |world: &mut BattleWorld, turn| {
            world.current_turn_id = turn;
            world
                .pick_chance(&ctx, RandomKind::Crit, None, 0.5, false)
                .unwrap();
            world.random.borrow().events.last().unwrap().id.occurrence
        };
        assert_eq!(draw(&mut root, 1), 0);
        assert_eq!(draw(&mut root, 2), 0);
        let mut branch = root.clone();
        assert_eq!(draw(&mut branch, 2), 1);
        assert!(Arc::ptr_eq(
            &root.random.borrow().counts[&1].0,
            &branch.random.borrow().counts[&1].0,
        ));
        assert!(Arc::ptr_eq(
            root.random.borrow().counts[&2].keys().next().unwrap(),
            branch.random.borrow().counts[&2].keys().next().unwrap(),
        ));
        for occurrence in 2..=256 {
            assert_eq!(draw(&mut branch, 2), occurrence);
        }
        assert_eq!(draw(&mut branch, 1), 1);
        assert_eq!(draw(&mut root, 1), 1);
        assert_eq!(draw(&mut root, 2), 1);
    }

    #[test]
    fn crit_gate_uses_live_chance_and_never_licenses_a_verification_lock() {
        let mut world = seeded();
        let ctx = ExecutionContext::new("actor", "attack");
        let kind = RandomKind::Crit;
        world.pause_crits(true).unwrap();
        assert!(world.require_natural_rng().is_err());
        assert_eq!(
            world.pick_chance(&ctx, kind, Some("a"), 1.0, true),
            Ok(Some(true))
        );
        assert_eq!(
            world.pick_chance(&ctx, kind, Some("b"), 0.0, true),
            Ok(Some(false))
        );
        assert!(world.pending_random().is_none());
        let bad = world.clone();
        assert!(bad.pick_chance(&ctx, kind, Some("a"), 0.4, false).is_err());
        assert!(bad
            .random_error()
            .unwrap()
            .contains("unsupported random continuation"));
        assert_eq!(
            world.pick_chance(&ctx, kind, Some("b"), 0.4, true),
            Ok(None)
        );
        let point = world.pending_random().unwrap();
        assert_eq!(point.id.target.as_deref(), Some("b"));
        assert_eq!(point.candidates[0].probability, 0.4);
        assert!(world.resolve_random(&point.id, Some("1")).is_err());
        assert_eq!(world.pending_random().unwrap(), point);
        for (i, choice) in ["true", "false"].iter().enumerate() {
            let mut branch = world.clone();
            assert_eq!(branch.resolve_random(&point.id, Some(choice)), Ok(i));
            branch.pause_crits(false).unwrap();
            assert!(branch.require_natural_rng().is_err());
        }
        assert_eq!(world.random_cursor(), 0);
        world.resolve_random(&point.id, None).unwrap();
        world.pause_crits(false).unwrap();
        world.require_natural_rng().unwrap();
        assert!(world.pause_crits(true).is_err());
    }

    #[test]
    fn aggro_draw_uses_filtered_pool_and_refuses_unknown_ai() {
        use crate::simulator::{EnemySkillMeta, TurnSimulator};
        let mut sim = TurnSimulator::new();
        sim.world = seeded();
        for (i, name) in ["actor", "blocked", "partner", "summon", "enemy"]
            .iter()
            .enumerate()
        {
            let mut unit = Entity::new(
                EntityId(i as u32 + 1),
                *name,
                100.0,
                100.0,
                *name == "enemy",
            );
            unit.is_memosprite = *name == "summon";
            if *name == "blocked" {
                unit.unselectable_by_teams.insert("TeamDark".into());
            }
            if *name == "actor" {
                unit.base_aggro = 300.0;
            }
            sim.world.add_entity(unit);
        }
        let mut sk = EnemySkillMeta {
            target_type: "EnemySelect".into(),
            allow_enemy_servant: "Forbidden".into(),
            ..Default::default()
        };
        let ordinary = sim.world.clone();
        sim.world.pause_enemy_targets(true).unwrap();
        assert!(sim.world.require_natural_rng().is_err());
        let mut single = sim.clone();
        assert_eq!(single.pick_enemy_skill_targets("enemy", &sk, &["actor".into()], 0, None, true), Ok(None));
        let p = single.world.pending_random().unwrap();
        assert_eq!(p.candidates.len(), 1);
        assert_eq!(single.world.resolve_enemy_target(&p.id, None).unwrap(), ["actor"]);
        assert_eq!(single.world.random_cursor(), 1);
        assert_eq!(
            sim.pick_enemy_skill_targets("enemy", &sk, &[], 0, None, true),
            Ok(None)
        );
        let point = sim.world.pending_random().unwrap();
        assert_eq!(point.id.kind, RandomKind::EnemyTarget);
        assert_eq!(point.cursor, 0);
        assert_eq!(point.candidates.len(), 2);
        assert_eq!(point.candidates[0].probability, 0.75);
        assert!(sim
            .world
            .resolve_enemy_target(&point.id, Some("blocked"))
            .is_err());
        assert_eq!(sim.world.pending_random(), Some(point.clone()));
        for (index, name) in ["actor", "partner"].iter().enumerate() {
            let mut branch = sim.world.clone();
            assert_eq!(
                branch.resolve_enemy_target(&point.id, Some(name)).unwrap(),
                [*name]
            );
            assert_eq!(branch.random_events()[0].selected, index);
            assert_eq!(branch.random_cursor(), 1);
            assert!(branch.pending_random().is_none());
            assert!(branch.resolve_enemy_target(&point.id, None).is_err());
        }
        assert_eq!(sim.world.random_cursor(), 0);
        let mut resumed = std::mem::replace(&mut sim.world, ordinary);
        assert_eq!(
            resumed.resolve_enemy_target(&point.id, None).unwrap(),
            sim.resolve_enemy_skill_targets("enemy", &sk, &[], 0, None)
                .unwrap()
        );
        assert_eq!(resumed.random_events(), sim.world.random_events());
        resumed.pause_enemy_targets(false).unwrap();
        resumed.require_natural_rng().unwrap();
        assert!(resumed.pause_enemy_targets(true).is_err());
        sim.world.set_free_run_rng_seed(Some(71));
        sim.world.set_random_script(vec![0.75]).unwrap();
        let target = sim
            .resolve_enemy_skill_targets("enemy", &sk, &[], 0, None)
            .unwrap();
        assert_eq!(target, ["partner"]);
        let events = sim.world.random_events();
        assert_eq!(events[0].id.kind, RandomKind::EnemyTarget);
        assert_eq!(events[0].candidates.len(), 2);
        assert_eq!(events[0].candidates[0].probability, 0.75);
        sim.world.finish_random_controls().unwrap();
        sk.complex_skill_ai = Some(json!({"Groups":[{"GroupName":"BattleEvent20030_Ultra"}]}));
        sk.trigger_key = "Skill03".into();
        sk.entry_ability = "entry".into();
        sim.world.get_entity_mut("partner").unwrap().shield = 42.5;
        let before = sim.world.clone();
        let mut preselected = sim.clone();
        preselected.world.pause_enemy_targets(true).unwrap();
        preselected.pick_enemy_skill_targets("enemy", &sk, &["partner".into(), "actor".into()], 1, None, true).unwrap();
        let pre = preselected.world.pending_random().unwrap();
        assert_eq!(pre.candidates[0].value, "partner");
        assert_eq!(pre.candidates[0].probability, 0.5);
        assert!(sim
            .resolve_enemy_skill_targets("enemy", &sk, &[], 1, None)
            .unwrap_err()
            .contains("BattleEvent20030_Ultra"));
        let gap = sim.world.unresolved_target().unwrap();
        assert_eq!(gap.skill, "Skill03");
        assert_eq!(gap.id.ability, "entry");
        assert_eq!(gap.cursor, 1);
        assert_eq!(gap.candidates.len(), 2);
        assert_eq!(gap.candidates[1].shield, 42.5);
        assert_eq!(gap.candidates[1].hp, 100.0);
        assert!(gap.candidates.iter().all(|c| c.probability.is_none()));
        assert_eq!(sim.world.random_events(), before.random_events());
        assert!(before.unresolved_target().is_none());
        assert!(sim.world.pending_random().is_none());
    }

    #[test]
    fn enemy_ai_does_not_replace_unknown_selectors_or_failed_predicates_with_aggro() {
        use crate::simulator::TurnSimulator;
        let mut sim = TurnSimulator::new();
        sim.world = seeded();
        for (i, name) in ["enemy", "first", "second"].into_iter().enumerate() {
            sim.world.add_entity(Entity::new(
                EntityId(i as u32 + 1),
                name,
                100.0,
                1000.0,
                i == 0,
            ));
        }
        sim.world.get_entity_mut("second").unwrap().current_hp = 100.0;
        let check = |decision: Value, detail: &str| {
            let mut branch = sim.clone();
            branch.set_enemy_ai_json("enemy", &json!({"decisions":[decision], "skills_by_key":{
                "Skill11":{"trigger_key":"Skill11","entry_ability":"entry","target_type":"EnemySelect"}
            }}).to_string()).unwrap();
            let err = branch.execute_enemy_ai_turn("enemy").unwrap_err();
            assert!(err.contains(detail), "{err}");
            assert!(branch.turn_log.is_empty());
            assert_eq!(branch.world.random_cursor(), 0);
        };
        // Reject unsupported property/strategy, empty ID list, and unsupported SortConfig.
        for (selector, detail) in [
            (
                json!({"$type":"RPG.GameCore.AIPropertySelector", "Property":"MaxHP", "PropertyStrategy":"Max"}),
                "AIPropertySelector",
            ),
            (
                json!({"$type":"RPG.GameCore.AIComposeSelector", "SelectorList":[
                {"$type":"RPG.GameCore.AIModifierNameSelector", "ModifierName":"missing"},
                {"$type":"RPG.GameCore.AIMonsterIDSelector", "MonsterIDList":[]}]}),
                "unsupported SelectAISkillTarget selector",
            ),
            (
                json!({"$type":"RPG.GameCore.AIModifierNameSelector", "ModifierName":"mark", "SortConfig":{"SortRule":"Unknown"}}),
                "SortConfig",
            ),
        ] {
            let node = json!({"$type":"RPG.GameCore.SelectAISkillTarget", "SkillName":"Skill11", "Selector":selector});
            check(
                json!({"use_skills":["Skill11"], "ai_flag_condition":1, "root_task":node}),
                detail,
            );
        }
        let unknown = json!({"$type":"RPG.GameCore.UnknownPredicate"});
        for node in ["PredicateTaskList", "Retarget"] {
            check(
                json!({"ai_flag_condition":1,"use_skills":["Skill11"],"root_task":{
                "$type":format!("RPG.GameCore.{node}"),"TargetType":{"Alias":"Caster"},"Predicate":unknown}}),
                "UnknownPredicate",
            );
        }
        check(
            json!({"use_skills":["Skill11"], "condition_predicates":[unknown]}),
            "UnknownPredicate",
        );
        check(
            json!({"use_skills":["Skill11"], "ai_flag_condition":2}),
            "no eligible enemy AI decision",
        );
    }

    #[test]
    fn friend_select_intersects_exact_monster_ids_and_marks_before_use_skill() {
        use crate::simulator::{EnemySkillMeta, TurnSimulator};
        let mut sim = TurnSimulator::new();
        sim.world = seeded();
        for (i, (name, id, template)) in [
            ("actor", 100202022, 1002020),
            ("excluded", 1002020, 1002020),
            ("first", 101201012, 1012010),
            ("second", 101201014, 1012010),
            ("marked", 100202022, 1002020),
        ]
        .into_iter()
        .enumerate()
        {
            let mut enemy = Entity::new(EntityId(i as u32 + 1), name, 100.0, 1000.0, true);
            enemy.monster_id = id;
            enemy.monster_template_id = template;
            sim.world.add_entity(enemy);
        }
        sim.world
            .bundle_mut()
            .load_global_modifier_value("mark", &json!({}));
        sim.world
            .grant_modifier_simple("marked", "actor", "mark")
            .unwrap();
        let mut skills = FxHashMap::default();
        skills.insert(
            "Skill02".into(),
            EnemySkillMeta {
                trigger_key: "Skill02".into(),
                entry_ability: "entry".into(),
                skill_target_type: "FriendSelect".into(),
                target_type: "SkillTargetEntityList".into(),
                ..Default::default()
            },
        );
        let select = |s: &mut TurnSimulator, selector: Value| {
            let task = json!({"$type":"RPG.GameCore.SelectAISkillTarget","SkillName":"Skill02","Selector":selector});
            let mut selected = Vec::new();
            s.eval_ai_root_task(
                "actor",
                &task,
                &skills,
                &mut ExecutionContext::new("actor", "ai"),
                &mut vec![],
                &mut false,
                &mut false,
                &mut 1,
                &mut selected,
            )?;
            Ok::<_, String>(selected)
        };
        let ids =
            |list: Value| json!({"$type":"RPG.GameCore.AIMonsterIDSelector", "MonsterIDList":list});
        assert_eq!(
            select(&mut sim, ids(json!([101201014]))).unwrap(),
            ["second"]
        );
        assert_eq!(
            select(&mut sim, ids(json!([1002020]))).unwrap(),
            ["excluded"]
        );
        for bad in [
            json!([]),
            json!([0]),
            json!([1.5]),
            json!([2147483648u64]),
            json!(["101201012"]),
        ] {
            assert!(select(&mut sim.clone(), ids(bad))
                .unwrap_err()
                .contains("unsupported"));
        }
        // 4.8.0 Monster_W1_Soldier01_03_AI.json:52-78, Inverse applies to each current pool.
        let compose = json!({"$type":"RPG.GameCore.AIComposeSelector","SelectorList":[
            {"$type":"RPG.GameCore.AITaskTargetTypeSelector","TargetType":{"$type":"RPG.GameCore.TargetAlias","Alias":"AllTeammate"}},
            {"$type":"RPG.GameCore.AIMonsterIDSelector", "MonsterIDList":[1002020], "InverseResultFlag":true},
            {"$type":"RPG.GameCore.AIModifierNameSelector","ModifierName":"mark", "InverseResultFlag":true}
        ]});
        let mut one = sim.clone();
        one.world.get_entity_mut("second").unwrap().is_departed = true;
        assert_eq!(select(&mut one, compose.clone()).unwrap(), ["first"]);
        assert_eq!(select(&mut sim, compose).unwrap(), ["first", "second"]);
        assert_eq!(sim.world.random_cursor(), 0);
        assert!(sim.world.pending_random().is_none());
        assert!(sim.world.target_selections().is_empty());
    }

    #[test]
    fn friend_select_needs_an_eligible_target_not_a_first_teammate_fallback() {
        use crate::simulator::{EnemySkillMeta, TurnSimulator};
        let mut sim = TurnSimulator::new();
        sim.world = seeded();
        for (i, name) in ["actor", "other", "event", "removed", "hero"]
            .into_iter()
            .enumerate()
        {
            let mut e = Entity::new(EntityId(i as u32 + 1), name, 100.0, 1000.0, name != "hero");
            e.is_battle_event = name == "event";
            e.removed_from_battle = name == "removed";
            sim.world.add_entity(e);
        }
        let mut sk = EnemySkillMeta {
            skill_target_type: "AllTeamMember".into(),
            target_type: "Caster".into(),
            ..Default::default()
        };
        let resolve = |sim: &mut TurnSimulator, sk: &EnemySkillMeta, targets: &[String]| {
            sim.resolve_enemy_skill_targets("actor", sk, targets, 0, None)
        };
        assert_eq!(resolve(&mut sim.clone(), &sk, &[]).unwrap(), ["actor", "other"]);
        sk.skill_target_type = "FriendSelect".into();
        sk.friend_select_caster = true;
        assert!(resolve(&mut sim.clone(), &sk, &[]).is_err());
        assert_eq!(
            resolve(&mut sim.clone(), &sk, &["other".into()]).unwrap(),
            ["other"]
        );
        let mut plain = sk.clone();
        plain.plain_friend_select = true;
        let mut branch = sim.clone();
        branch.world.set_random_script(vec![0.5]).unwrap();
        assert_eq!(resolve(&mut branch, &plain, &[]).unwrap(), ["other"]);
        assert_eq!(branch.world.random_events()[0].candidates.len(), 2);
        branch.world.finish_random_controls().unwrap();
        let mut restricted = sim.clone();
        restricted.world.charm_target_override = Some("other".into());
        assert!(resolve(&mut restricted, &plain, &["other".into()]).is_err());
        assert_eq!(restricted.world.random_cursor(), 0);
        sim.world.get_entity_mut("other").unwrap().is_departed = true;
        assert!(resolve(&mut sim.clone(), &sk, &["other".into()]).is_err());
        assert!(resolve(&mut sim.clone(), &plain, &["other".into()]).is_err());
        assert_eq!(resolve(&mut sim, &sk, &[]).unwrap(), ["actor"]);
        sk.friend_select_caster = false;
        assert!(resolve(&mut sim.clone(), &sk, &[]).is_err());
        sk.friend_select_caster = true;
        sim.world.get_entity_mut("actor").unwrap().is_unselectable = true;
        assert!(resolve(&mut sim, &sk, &[]).is_err());
        assert_eq!(sim.world.random_cursor(), 1);
    }

    #[test]
    fn hp_shield_selector_uses_live_unambiguous_values_and_rejects_restrictions() {
        use crate::simulator::{EnemySkillMeta, TurnSimulator};
        let mut sim = TurnSimulator::new();
        sim.world = seeded();
        for (i, name) in ["enemy", "first", "second", "departed", "pet"]
            .into_iter()
            .enumerate()
        {
            let mut e = Entity::new(EntityId(i as u32 + 1), name, 100.0, 1000.0, i == 0);
            e.avatar_id = i as u32;
            e.is_memosprite = name == "pet";
            e.is_departed = name == "departed";
            sim.world.add_entity(e);
        }
        sim.world.get_entity_mut("first").unwrap().current_hp = 600.0;
        sim.world.get_entity_mut("second").unwrap().current_hp = 500.0;
        let mut skills = FxHashMap::default();
        skills.insert(
            "grab".into(),
            EnemySkillMeta {
                trigger_key: "grab".into(),
                entry_ability: "entry".into(),
                skill_target_type: "EnemySelect".into(),
                allow_enemy_servant: "Forbidden".into(),
                complex_skill_ai: Some(json!({"Groups":[{"GroupName":"BattleEvent20030_Ultra"}]})),
                verified_hp_shield_ai: true,
                ..Default::default()
            },
        );
        let select = |s: &mut TurnSimulator, source: &str| {
            let task = json!({"$type":"RPG.GameCore.SelectAISkillTarget", "SkillName":"grab",
                "Selector":{"$type":"RPG.GameCore.AIComplexSkillAISelector", "UseSourceInSkillConfig":source}});
            let mut selected = Vec::new();
            s.eval_ai_root_task(
                "enemy",
                &task,
                &skills,
                &mut ExecutionContext::new("enemy", "ai"),
                &mut vec![],
                &mut false,
                &mut false,
                &mut 1,
                &mut selected,
            )?;
            Ok::<_, String>(selected)
        };
        assert_eq!(select(&mut sim, "grab").unwrap(), ["first"]);
        sim.world.get_entity_mut("second").unwrap().shield = 125.5;
        assert_eq!(select(&mut sim, "grab").unwrap(), ["second"]);
        let selections = sim.world.target_selections();
        assert_eq!(selections[1].selected, 1);
        assert_eq!(selections[1].candidates.len(), 2);
        assert_eq!(selections[1].id.occurrence, 1);
        assert_eq!(selections[1].cursor, 0);
        let mut child = sim.clone();
        assert!(Arc::ptr_eq(
            &sim.world.random.borrow().target_selections.0,
            &child.world.random.borrow().target_selections.0,
        ));
        let id = &selections[1].id;
        let ctx = ExecutionContext::new(&id.actor, &id.ability);
        child.world.pause_enemy_targets(true).unwrap();
        let weights = vec![("first".into(), 1.0), ("second".into(), 1.0)];
        assert_eq!(
            child.world.draw_weighted(&ctx, id.kind, weights, true),
            Ok(None)
        );
        let point = child.world.pending_random().unwrap();
        assert_eq!(point.id.occurrence, 2);
        child
            .world
            .resolve_random(&point.id, Some("first"))
            .unwrap();
        assert_eq!(select(&mut child, "grab").unwrap(), ["second"]);
        let child_selections = child.world.target_selections();
        assert_eq!(child_selections[2].id.occurrence, 3);
        assert_eq!(child_selections[2].cursor, 1);
        assert_eq!(sim.world.target_selections(), selections);
        assert_eq!(sim.world.random_cursor(), 0);
        assert!(selections[1]
            .candidates
            .iter()
            .all(|c| c.probability.is_none()));
        for shield in [100.0, 100.5, 100000.0, -1.0] {
            let mut branch = sim.clone();
            branch.world.get_entity_mut("second").unwrap().shield = shield;
            assert!(select(&mut branch, "grab").is_err());
            assert_eq!(
                branch.world.unresolved_target().unwrap().candidates[1].shield,
                shield
            );
            assert_eq!(branch.world.target_selections(), selections);
            assert_eq!(branch.world.random_cursor(), 0);
        }
        assert!(select(&mut sim.clone(), "other").is_err());
        for def in [
            json!({"BehaviorFlagList":["Taunt"]}),
            json!({"TargetSelectRestrictType":"EnemySelect",
            "TargetSelectRestrict":{"$type":"RPG.GameCore.TargetAlias","Alias":"Caster"}}),
        ] {
            let mut branch = sim.clone();
            branch
                .world
                .bundle_mut()
                .load_global_modifier_value("restrict", &def);
            branch
                .world
                .add_modifier_with_lifecycle(
                    "enemy",
                    "restrict",
                    "",
                    None,
                    None,
                    None,
                    false,
                    None,
                    false,
                    FxHashMap::default(),
                    FxHashMap::default(),
                    false,
                    &ExecutionContext::new("first", "test"),
                )
                .unwrap()
                .unwrap();
            assert!(select(&mut branch, "grab")
                .unwrap_err()
                .contains("forced-target"));
            assert_eq!(branch.world.target_selections(), selections);
        }
        assert!(sim.world.unresolved_target().is_none());
        assert_eq!(sim.world.random_cursor(), 0);
    }

    #[test]
    fn round_robin_and_explicit_bounce_choices_are_mutually_exclusive() {
        let mut world = seeded();
        world.add_entity(Entity::new(EntityId(1), "actor", 100.0, 1000.0, false));
        world.pause_bounces(true).unwrap();
        world.round_robin_bounces(Some("actor".into())).unwrap();
        let draw = |world: &BattleWorld, actor: &str| {
            let ctx = ExecutionContext::new(actor, "hit");
            let choices = vec![("a".into(), 1.0), ("b".into(), 1.0)];
            assert_eq!(
                world.draw_weighted(&ctx, RandomKind::Bounce, choices, true),
                Ok(None)
            );
            world.pending_random().unwrap()
        };
        let point = draw(&world, "actor");
        assert!(world.force_random(point.id.clone(), "b".into()).is_err());
        assert!(world.resolve_random(&point.id, Some("b")).is_err());
        assert_eq!(world.pending_random().as_ref(), Some(&point));
        assert_eq!(world.random_cursor(), 0);
        assert_eq!(world.resolve_random(&point.id, None), Ok(0));
        let other = draw(&world, "other");
        assert_eq!(world.resolve_random(&other.id, Some("a")), Ok(0));
        let next = draw(&world, "actor");
        assert_eq!(world.resolve_random(&next.id, None), Ok(1));
        assert_eq!(
            world
                .random_events()
                .iter()
                .map(|e| e.source)
                .collect::<Vec<_>>(),
            [
                RandomSource::RoundRobin,
                RandomSource::Forced,
                RandomSource::RoundRobin
            ]
        );
    }

    #[test]
    fn round_robin_bounces_keep_each_actor_and_fork_on_its_own_live_pool() {
        let mut world = seeded();
        for (i, actor) in ["one", "two"].into_iter().enumerate() {
            world.add_entity(Entity::new(
                EntityId(i as u32 + 1),
                actor,
                100.,
                1000.,
                false,
            ));
        }
        world.pause_bounces(true).unwrap();
        world
            .round_robin_bounces_for(&["one".into(), "two".into()])
            .unwrap();
        let pause = |w: &BattleWorld, actor: &str, pool: &[&str]| {
            let ctx = ExecutionContext::new(actor, "hit");
            let choices = pool.iter().map(|&v| (v.to_owned(), 1.)).collect();
            assert_eq!(
                w.draw_weighted(&ctx, RandomKind::Bounce, choices, true),
                Ok(None)
            );
            w.pending_random().unwrap().id
        };
        let first = pause(&world, "one", &["a", "b", "c"]);
        assert_eq!(world.resolve_random(&first, None), Ok(0));
        assert!(world
            .round_robin_bounces_for(&["one".into(), "missing".into()])
            .is_err());
        let second = pause(&world, "two", &["b", "c"]);
        assert!(world.resolve_random(&second, Some("c")).is_err());
        let mut fork = world.clone();
        for w in [&mut fork, &mut world] {
            assert_eq!(w.resolve_random(&second, None), Ok(0));
            for (actor, index) in [("one", 1), ("one", 0), ("two", 1)] {
                let id = pause(w, actor, &["c", "a"]);
                assert_eq!(w.resolve_random(&id, None), Ok(index));
            }
            assert!(w
                .random_events()
                .iter()
                .all(|e| e.source == RandomSource::RoundRobin));
        }
        assert_eq!(fork.random_events(), world.random_events());
        let id = pause(&world, "other", &["c", "a"]);
        world.resolve_random(&id, None).unwrap();
        assert_eq!(
            world.random_events().last().unwrap().source,
            RandomSource::Natural
        );
    }

    #[test]
    fn round_robin_all_uses_live_successors_and_leaves_other_draws_alone() {
        let mut world = seeded();
        let draw = |w: &BattleWorld, actor: &str, kind, pool: &[&str]| {
            let weights = pool.iter().map(|&v| (v.to_owned(), 1.)).collect();
            w.draw_weighted(&ExecutionContext::new(actor, "hit"), kind, weights, true)
                .unwrap()
                .unwrap()
        };
        world.round_robin_all_bounces(true).unwrap();
        assert!(world.require_natural_rng().is_err());
        assert!(world.set_random_script(vec![0.]).is_err());
        let pool = &["a", "b", "c"];
        assert_eq!(draw(&world, "one", RandomKind::Bounce, pool), 0);
        let mut fork = world.clone();
        for w in [&mut world, &mut fork] {
            assert_eq!(draw(w, "late", RandomKind::Bounce, pool), 0);
            assert_eq!(draw(w, "one", RandomKind::Bounce, &["b", "c"]), 0);
            draw(w, "one", RandomKind::Retarget, pool);
            assert_eq!(
                w.random_events().last().unwrap().source,
                RandomSource::Natural
            );
            assert_eq!(draw(w, "one", RandomKind::Bounce, pool), 2);
            assert_eq!(draw(w, "one", RandomKind::Bounce, pool), 0);
            assert_eq!(draw(w, "late", RandomKind::Bounce, pool), 1);
            w.pause_bounces(true).unwrap();
            let ctx = ExecutionContext::new("other", "hit");
            let weights = vec![("x".into(), 0.), ("a".into(), 1.), ("b".into(), 1.)];
            assert_eq!(
                w.draw_weighted(&ctx, RandomKind::Bounce, weights, true),
                Ok(None)
            );
            let id = w.pending_random().unwrap().id;
            assert!(w.force_random(id.clone(), "b".into()).is_err());
            assert!(w.resolve_random(&id, Some("b")).is_err());
            assert_eq!(w.resolve_random(&id, None), Ok(1));
            w.pause_bounces(false).unwrap();
        }
        assert_eq!(world.random_events(), fork.random_events());
        world.round_robin_all_bounces(false).unwrap();
        fork.finish_random_controls().unwrap();
        for w in [&mut world, &mut fork] {
            draw(w, "one", RandomKind::Bounce, pool);
            assert_eq!(
                w.random_events().last().unwrap().source,
                RandomSource::Natural
            );
            assert!(w.require_natural_rng().is_err());
        }
    }

    #[test]
    fn uncapped_marker_clear_preserves_lifecycle_and_requires_a_draw_for_sensitive_visits() {
        let mut world = seeded();
        for (i, name) in ["actor", "first", "second"].into_iter().enumerate() {
            world.add_entity(Entity::new(
                EntityId(i as u32 + 1),
                name,
                100.0,
                1000.0,
                i == 0,
            ));
        }
        world
            .bundle_mut()
            .load_global_modifier_value("mark", &json!({}));
        world.pause_retargets(true).unwrap();
        let sweep = json!({"$type":"RPG.GameCore.Retarget", "TargetType":{"$type":"RPG.GameCore.TargetAlias", "Alias":"AllLightTeam"}, "ByRandom":true,
            "TaskList":[{"$type":"RPG.GameCore.RemoveModifier", "TargetType":{"$type":"RPG.GameCore.TargetAlias", "Alias":"ParamEntity"}, "ModifierName":{"Value":"mark"}}]});
        let run = |w: &mut BattleWorld, spec: &Value| {
            w.execute_task(spec, &mut ExecutionContext::new("actor", "clear"))
        };
        let reject = |mut w: BattleWorld, spec: &Value| {
            assert!(run(&mut w, spec)
                .unwrap_err()
                .contains("unsupported random continuation"));
            assert_eq!(w.random_cursor(), 0);
            assert!(w.pending_random().is_none());
        };
        run(&mut world, &sweep).unwrap();
        let mut nonempty = world.clone();
        let pruned = hsr_data::prune_modifier_value(&json!({"_CallbackList":[{"Event":"OnDestroy",
            "CallbackConfig":[{"$type":"RPG.GameCore.ShowEntityFloatMessage"}]}]}));
        assert_eq!(pruned["_CallbackList"][0]["CallbackConfig"], json!([]));
        nonempty
            .bundle_mut()
            .load_global_modifier_value("mark", &pruned);
        nonempty
            .grant_modifier_simple("first", "actor", "mark")
            .unwrap();
        reject(nonempty, &sweep);
        let marker = world
            .grant_modifier_simple("second", "actor", "mark")
            .unwrap()
            .unwrap();
        let mut both = world.clone();
        both.grant_modifier_simple("first", "actor", "mark")
            .unwrap();
        reject(both, &sweep);
        let mut child = world.clone();
        child
            .modifier_engine
            .record_sub_modifier_link(marker, "second".into(), "child".into(), 50);
        reject(child, &sweep);
        let mut modified = world.clone();
        modified
            .modifier_engine
            .get_modifier_mut(marker)
            .unwrap()
            .shield_value = 10.0;
        reject(modified, &sweep);
        let mut dirty = world.clone();
        dirty
            .pending_clamped_prop_deltas
            .insert(("second".into(), "Speed".into()), 1.0);
        reject(dirty, &sweep);
        let mut extra = sweep.clone();
        extra["TaskList"]
            .as_array_mut()
            .unwrap()
            .push(sweep["TaskList"][0].clone());
        reject(world.clone(), &extra);
        let mut target = sweep.clone();
        target["TaskList"][0]["TargetType"]["Alias"] = json!("Caster");
        reject(world.clone(), &target);
        let listener = |event: &str, observed: &str, failed: Value| {
            json!({"_CallbackList":[{"Event":event,"CallbackConfig":[{
            "$type":"RPG.GameCore.PredicateTaskList", "Predicate":{"$type":"RPG.GameCore.ByAnd","PredicateList":[{
                "$type":"RPG.GameCore.ByAny", "PredicateList":[{"$type":"RPG.GameCore.ByCheckModifierCallBackName","ModifierName":{"Value":observed}}]}]},
            "SuccessTaskList":[{"$type":"RPG.GameCore.ModifyTeamBoostPoint","AddValue":1}],"FailedTaskList":failed}]}]})
        };
        for def in [
            json!({"AdditionConfig":{"DependencyOnRemove":{"DependentModifier":"mark"}}}),
            listener("OnModifierRemove", "other", json!([])),
            listener("OnListenModifierRemove", "mark", json!([])),
            listener(
                "OnListenModifierRemove",
                "other",
                json!([{"$type":"RPG.GameCore.ModifyTeamBoostPoint","AddValue":1}]),
            ),
        ] {
            let mut observed = world.clone();
            observed
                .bundle_mut()
                .load_global_modifier_value("watch", &def);
            observed
                .grant_modifier_simple("second", "actor", "watch")
                .unwrap();
            reject(observed, &sweep);
        }
        world.bundle_mut().load_global_modifier_value(
            "watch",
            &listener("OnListenModifierRemove", "other", json!([])),
        );
        world
            .grant_modifier_simple("actor", "actor", "watch")
            .unwrap();
        run(&mut world, &sweep).unwrap();
        assert!(!world.modifier_engine.has_modifier("second", "mark", None));
        assert_eq!(world.sp.current_sp, 3);
        assert_eq!(world.random_cursor(), 0);
        assert!(world.pending_random().is_none());
    }

    #[test]
    fn single_retarget_pauses_on_the_final_pool_without_extending_bounce_round_robin() {
        let mut world = seeded();
        for (i, name) in ["enemy", "first", "second"].into_iter().enumerate() {
            world.add_entity(Entity::new(
                EntityId(i as u32 + 1),
                name,
                100.0,
                1000.0,
                i == 0,
            ));
        }
        let task = json!({"$type":"RPG.GameCore.Retarget","ByRandom":true,"MaxNumber":1,
            "TargetType":{"$type":"RPG.GameCore.TargetAlias","Alias":"AllEnemy"},
            "TaskList":[{"$type":"RPG.GameCore.AddModifier", "TargetType":{"Alias":"ParamEntity"}, "ModifierName":"chosen"}]});
        world
            .bundle_mut()
            .load_global_modifier_value("chosen", &json!({}));
        world.bundle_mut().load_ability_value(
            "visit",
            &json!({"OnStart":[task,
            {"$type":"RPG.GameCore.ModifyTeamBoostPoint","AddValue":1}]}),
        );
        let ctx = ExecutionContext::new("enemy", "visit");
        let mut direct = world.clone();
        direct.require_natural_rng().unwrap();
        assert!(direct.pause_retargets(true).is_err());
        direct
            .execute_ability("visit", ctx.clone(), "OnStart")
            .unwrap();
        world.pause_retargets(true).unwrap();
        assert!(world.require_natural_rng().is_err());
        let mut multi = task.clone();
        multi["MaxNumber"] = json!(2);
        let mut unsupported = world.clone();
        assert!(unsupported
            .execute_task(&multi, &mut ctx.clone())
            .unwrap_err()
            .contains("unsupported random continuation"));
        assert_eq!(unsupported.random_cursor(), 0);
        let mut full = world.clone();
        full.bundle_mut()
            .load_ability_value("both", &json!({"OnStart":[multi]}));
        let mut rest = full
            .execute_resumable_ability("both", ctx.clone(), "OnStart")
            .unwrap();
        let first = full.pending_random().unwrap();
        full.resume_ability(&mut rest, &first.id, Some("second"))
            .unwrap();
        assert!(rest.is_none() && full.pending_random().is_none());
        assert_eq!(full.random_cursor(), 1); // The only remaining target is deterministic.
        for name in ["first", "second"] {
            assert!(full.modifier_engine.has_modifier(name, "chosen", None));
        }
        let mut pending = world
            .execute_resumable_ability("visit", ctx, "OnStart")
            .unwrap();
        let point = world.pending_random().unwrap();
        assert_eq!(point.id.kind, RandomKind::Retarget);
        assert_eq!(point.candidates, direct.random_events()[0].candidates);
        assert_eq!(world.random_cursor(), 0);
        assert_eq!(world.sp.current_sp, 3);
        for target in ["first", "second"] {
            let mut branch = world.clone();
            branch.round_robin_bounces(Some("enemy".into())).unwrap();
            branch
                .resume_ability(&mut pending.clone(), &point.id, Some(target))
                .unwrap();
            assert!(branch.modifier_engine.has_modifier(target, "chosen", None));
            assert_eq!(branch.random_events()[0].source, RandomSource::Forced);
            assert_eq!(branch.sp.current_sp, 4);
        }
        world.resume_ability(&mut pending, &point.id, None).unwrap();
        assert!(pending.is_none());
        assert_eq!(world.random_events(), direct.random_events());
        assert_eq!(world.sp.current_sp, direct.sp.current_sp);
    }

    #[test]
    fn target_shuffle_swaps_from_the_tail_and_rejects_unsupported_sync_pauses() {
        use crate::vm::target_alias::resolve_target_type;
        let mut world = seeded();
        let mut ctx = ExecutionContext::new("actor", "test");
        for (i, name) in ["a", "b", "c"].iter().enumerate() {
            world.add_entity(Entity::new(
                EntityId(i as u32 + 1),
                *name,
                100.0,
                100.0,
                true,
            ));
        }
        let seq = json!({"$type":"RPG.GameCore.TargetSequence", "Sequence":[
            {"$type":"RPG.GameCore.TargetAlias","Alias":"AllEnemy"}, {"$type":"RPG.GameCore.TargetShuffle"}]});
        let mut paused = world.clone();
        paused.pause_retargets(true).unwrap();
        assert!(resolve_target_type(&paused, Some(&seq), &ctx).is_empty());
        assert!(paused.random_error().unwrap().contains("TargetShuffle"));
        assert_eq!(paused.random_cursor(), 0);
        world.set_random_script(vec![0.99, 0.0]).unwrap();
        assert_eq!(
            resolve_target_type(&world, Some(&seq), &ctx),
            ["b", "a", "c"]
        );
        world.finish_random_controls().unwrap();
        assert_eq!(world.random_events()[1].candidates.len(), 2);
        assert_eq!(world.random_events()[1].candidates[1].probability, 0.5);
        let sweep = json!({"$type":"RPG.GameCore.Retarget", "TargetType":{"Alias":"AllEnemy"}, "ByRandom":true,
            "TaskList":[{"$type":"RPG.GameCore.DamageByAttackProperty"}]});
        world.pause_retargets(true).unwrap();
        assert!(world
            .execute_task(&sweep, &mut ctx)
            .unwrap_err()
            .contains("unsupported random continuation"));
        assert_eq!(world.random_cursor(), 2);
    }

    #[test]
    #[ignore = "needs dde48a7 HSR_AXIS_DATA"]
    fn bounce_480_rolls_after_filter_and_only_replaces_the_destination() {
        let data = data_480("Config/ConfigGlobalTaskListTemplate/GlobalTaskListTemplate.json");
        let bounce = data["TaskListTemplate"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["Name"] == "Bounce_SelectTarget")
            .unwrap();
        let mut world = seeded();
        let mut actor = Entity::new(EntityId(1), "actor", 100.0, 1000.0, false);
        actor.base_crit_rate = 0.0;
        actor.base_atk = 100.0;
        world.add_entity(actor);
        for (i, name) in ["a", "b", "c"].iter().enumerate() {
            world.add_entity(Entity::new(
                EntityId(i as u32 + 2),
                *name,
                100.0,
                1000.0,
                true,
            ));
        }
        world
            .bundle_mut()
            .load_global_template_value("Bounce_SelectTarget", bounce);
        let task = json!({"$type":"RPG.GameCore.IncludeTaskListTemplate", "Name":"Bounce_SelectTarget",
        "ParamTarget":{"Alias":"AllEnemy"}, "TemplateParamSequences":{"ParamTaskList":{"TaskList":[
            {"$type":"RPG.GameCore.DamageByAttackProperty","TargetType":{"Alias":"ParamEntity"},
             "AttackProperty":{"DamageProperty":"Attack","DamagePercentage":1.0}}
        ]}}});
        let mut ctx = ExecutionContext::new("actor", "test");
        let mut natural = world.clone();
        natural.execute_task(&task, &mut ctx).unwrap();
        let first = &natural.random_events()[0];
        assert_eq!(first.id.kind, RandomKind::Bounce);
        assert_eq!(first.candidates[0].probability, 1.0 / 3.0);
        assert_eq!(
            natural.damage_log[0].target_id,
            first.candidates[first.selected].value
        );
        let mut paused = world.clone();
        paused.pause_bounces(true).unwrap();
        paused.bundle_mut().load_ability_value("test", &json!({"OnStart":[task]}));
        let continuation = paused
            .execute_resumable_ability("test", ctx.clone(), "OnStart")
            .unwrap();
        assert!(continuation.is_some());
        assert_eq!(
            paused.pending_random().unwrap().candidates,
            first.candidates
        );
        assert_eq!(paused.random_cursor(), 0);
        world.round_robin_bounces(Some("actor".into())).unwrap();
        world.execute_task(&task, &mut ctx).unwrap();
        world.get_entity_mut("a").unwrap().current_hp = 0.0;
        world.execute_task(&task, &mut ctx).unwrap();
        assert_eq!(world.damage_log[0].target_id, "a");
        assert_eq!(world.damage_log[1].target_id, "c");
        assert_eq!(world.random_events()[1].candidates[0].value, "b");
        assert_eq!(world.random_events()[1].candidates[1].probability, 0.5);
        assert_eq!(world.random_events()[1].source, RandomSource::RoundRobin);
        world.finish_random_controls().unwrap();
        assert!(world.require_natural_rng().is_err());
        world.execute_task(&task, &mut ctx).unwrap();
        assert_eq!(world.random_events()[2].source, RandomSource::Natural);
        assert_eq!(world.damage_log.len(), 3);
    }

    pub(super) fn data_480(file: &str) -> Value {
        let base = std::env::var_os("HSR_AXIS_DATA")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480")
            });
        serde_json::from_slice(&std::fs::read(base.join(file)).unwrap()).unwrap()
    }

    #[test]
    #[ignore = "needs dde48a7 HSR_AXIS_DATA"]
    fn sparxie_480_draw_updates_live_prize_pool() {
        let data = data_480("Config/ConfigAbility/Avatar/Avatar_Sparxie_00_Ability.json");
        let ability = |name: &str| {
            data["AbilityList"]
                .as_array()
                .unwrap()
                .iter()
                .find(|a| a["Name"] == name)
                .unwrap()
        };
        let phase = "Avatar_Sparxie_00_Skill02_Phase02";
        let draw = &ability(phase)["OnStart"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["FailedTaskList"][0]["$type"] == "RPG.GameCore.RandomConfig")
            .unwrap()["FailedTaskList"][0];
        let mut world = seeded();
        let mut ctx = ExecutionContext::new("actor", phase);
        world.add_entity(Entity::new(EntityId(1), "actor", 100.0, 1000.0, false));
        // 150102 Lv10 ParamList[1,2], bound by Avatar_Sparxie_00_Config.json.
        ctx.local_dynamics
            .extend([(610649425, 28.0), (865794299, 3.0)]);
        let setup = &ability("Avatar_Sparxie_00_PassiveSkill01")["OnStart"]
            .as_array()
            .unwrap()[1..3];
        world.execute_tasks(setup, &mut ctx).unwrap();
        for branch in draw["TaskList"].as_array().unwrap() {
            let name = branch["Name"].as_str().unwrap();
            let template = data["GlobalTemplates"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["Name"] == name)
                .unwrap();
            world
                .bundle_mut()
                .load_global_template_value(name, template);
        }
        let mut natural = world.clone();
        natural.execute_task(draw, &mut ctx.clone()).unwrap();
        let first = &natural.random_events()[0];
        assert_eq!(first.candidates[0].probability, 3.0 / 28.0);
        for (value, left) in [("1", 3.0), ("0", 2.0)] {
            let mut branch = world.clone();
            let mut child = ctx.clone();
            branch.force_random(first.id.clone(), value.into()).unwrap();
            branch.execute_task(draw, &mut child).unwrap();
            branch.finish_random_controls().unwrap();
            branch.execute_task(draw, &mut child).unwrap();
            let events = branch.random_events();
            assert_eq!(events[0].source, RandomSource::Forced);
            assert_eq!(events[1].source, RandomSource::Natural);
            assert_eq!(events[1].candidates[0].probability, left / 27.0);
        }
        assert_eq!(world.random_cursor(), 0);
        world.execute_task(draw, &mut ctx).unwrap();
        assert_eq!(world.random_events(), natural.random_events());
    }
}
