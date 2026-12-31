//! Native challenge results. A scheduler stop, an HP projection and an AV budget are not results.

mod lineup;

use self::lineup::{deaths_match, Lineup};
use crate::entity::{DeathState, Entity};
use crate::simulator::TurnSimulator;
use crate::vm::death::is_challenge_avatar;
use hsr_data::stage::{
    load_challenge_rules, load_peak_rules, ChallengeCondition, ChallengeMode, ChallengeRules,
    ChallengeTarget, PeakRules, PeakTier, ShadowScoring,
};
use hsr_data::{AbilityIndex, CompiledStageSpec, GameDataLoader};
use serde::{Deserialize, Serialize};

pub(crate) fn load_challenge_stage(
    loader: &mut GameDataLoader,
    stage_id: i64,
) -> Result<CompiledStageSpec, String> {
    // The ordinary file loader may write .cache alongside the tables. Axis data is read-only.
    if loader.ability_index.is_none() && !loader.tables.is_memory() {
        let index = AbilityIndex::load_with_cache(loader.root(), None).map_err(|e| e.to_string())?;
        loader.ability_index = Some(index.into());
    }
    loader.load_stage(stage_id).map_err(|e| e.to_string())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum NativeOutcome {
    Win,
    Loss,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetResult {
    pub id: i64,
    pub threshold: Option<u32>,
    pub actual: Option<u32>,
    pub met: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeakScore {
    pub stage_id: i64,
    pub group_id: i64,
    pub level_id: i64,
    #[serde(default)]
    pub avatar_ids: Vec<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relic_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub light_cone_instance_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relic_instance_ids: Vec<String>,
    pub selected_buff_id: Option<i64>,
    pub outcome: NativeOutcome,
    pub reason: String,
    pub cycles: u32,
    pub avatar_deaths: Vec<String>,
    pub targets: Vec<TargetResult>,
    /// PeakDifficultyBossStar is not a count of ordinary PeakBossStar icons.
    pub stars: Option<u32>,
    pub hard_target: Option<bool>,
    pub credited_knight_stars: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct PeakJudge {
    rules: PeakRules,
    selected_buff_id: Option<i64>,
    countdown_actor: String,
    lineup: Lineup,
    active_stars: Option<u32>,
}

fn confirmed_dead(e: &Entity) -> bool {
    e.listen_die_dispatched && e.death_state() == DeathState::Dead && !e.deferred_listen_die
}

fn reached_final_phase(e: &Entity) -> bool {
    let max_phase = e.max_phase.max(e.phase_max_hps.len() as i32);
    e.max_phase >= 1 && (e.monster_phase == max_phase || (max_phase == 1 && e.monster_phase > 1))
}

fn native_result(
    sim: &TurnSimulator,
    side_ended: bool,
    timeout: bool,
    mode: Option<ChallengeMode>,
    wave_count: usize,
    final_wave: &[(i64, usize)],
) -> Result<Option<(NativeOutcome, &'static str)>, String> {
    let world = &sim.world;
    let signal = |key| world.triggered_custom_strings.iter().any(|s| s == key);
    let shadow = mode == Some(ChallengeMode::ApocalypticShadow);
    let win = signal("Stage_WriteLocalWin") || shadow && signal("Level_SpecialWin");
    let loss = signal("Stage_WriteLocalLose") || shadow && signal("Level_SpecialLose");
    if win && (loss || timeout) {
        return Err(format!(
            "stage {}: conflicting StageCommonTemplate result and countdown",
            world.stage_id
        ));
    }
    if signal("Stage_ManualBattleQuit") {
        return Err("Stage_ManualBattleQuit does not settle a challenge".into());
    }
    let result = if timeout {
        (
            NativeOutcome::Loss,
            match mode {
                None => "SetLevelChallengeTurnLimit(Lose)/LevelChallengeTurnAcc",
                Some(ChallengeMode::MemoryOfChaos) => "ChallengeCountDown/LevelChallengeTurnAcc",
                Some(ChallengeMode::ApocalypticShadow) => {
                    "StrongChallenge_Scoring_Ability_0002/TimeLimit"
                }
            },
        )
    } else if loss {
        (
            NativeOutcome::Loss,
            if signal("Stage_WriteLocalLose") {
                "Stage_WriteLocalLose"
            } else {
                "Level_SpecialLose"
            },
        )
    } else if win {
        (
            NativeOutcome::Win,
            if signal("Stage_WriteLocalWin") {
                "Stage_WriteLocalWin"
            } else {
                "Level_SpecialWin"
            },
        )
    } else if side_ended {
        settled_side(sim, mode.is_none(), wave_count, final_wave)?
    } else {
        return Ok(None);
    };
    Ok(Some(result))
}

// StageCommonTemplate: WaitInfiniteWaveRefresh -> WaitForTurnEnd -> Stage_PreLocalWin.
// A transient empty side during a phase change or pending insert is not that boundary.
fn settled_side(
    sim: &TurnSimulator,
    infinite: bool,
    wave_count: usize,
    final_wave: &[(i64, usize)],
) -> Result<(NativeOutcome, &'static str), String> {
    let world = &sim.world;
    let gap = |detail| format!("stage {} StageCommonTemplate: {detail}", world.stage_id);
    if world.scheduler.has_pending()
        || world.scheduler.continuous_action_hold()
        || world.scheduler.action_frame_depth != 0
        || sim.paused_insert_action.is_some()
        || world.attack_scope_depth != 0
        || world.pending_after_attack.is_some()
        || !world.pending_dying_entities.is_empty()
        || !world.pending_limbo_after_dying.is_empty()
        || !world.pending_skip_dead_enemies.is_empty()
        || world.pending_deathrattle_together != 0
    {
        return Err(gap("unfinished death, action or insert"));
    }
    let mut team = world
        .entities
        .iter()
        .filter(|e| is_challenge_avatar(e))
        .peekable();
    if team.peek().is_none() {
        return Err(gap("missing TeamLight roster"));
    }
    if team.clone().all(confirmed_dead) {
        return Ok((
            NativeOutcome::Loss,
            "ByLevelLoseCheck/TeamLight.OnListenCharacterDie",
        ));
    }
    if !team.any(|e| e.death_state() == DeathState::Alive && !e.is_departed) {
        return Err(gap("unsettled TeamLight lifecycle"));
    }
    if world.current_turn_entity.is_some()
        || !sim.pending_waves.is_empty()
        || world.pending_wave_count != 0
        || world.current_wave as usize != wave_count
        || world.is_infinite_wave != infinite
        || infinite
            && world.infinite_wave_cursor
                < world
                    .infinite_wave_pool
                    .len()
                    .min(world.infinite_wave_max_count)
    {
        return Err(gap("WaitInfiniteWaveRefresh/WaitForTurnEnd not proven"));
    }
    let mut required = final_wave.to_vec();
    for e in world
        .entities
        .iter()
        .filter(|e| e.is_enemy && !e.is_stage_controller && !e.is_battle_event && !e.is_countdown)
    {
        if !confirmed_dead(e) || !reached_final_phase(e) {
            return Err(gap(
                "missing final-phase OnListenCharacterDie for enemy or part",
            ));
        }
        if let Some(i) = required.iter().position(|&(id, phases)| {
            id == i64::from(e.monster_id) && phases == e.monster_phase as usize
        }) {
            required.swap_remove(i);
        }
    }
    if !required.is_empty() || final_wave.is_empty() {
        return Err(gap("missing required final wave monster or phase"));
    }
    Ok((
        NativeOutcome::Win,
        if infinite {
            "WaitInfiniteWaveRefresh/WaitForTurnEnd/OnListenCharacterDie"
        } else {
            "DarkTeamDestroyCheck/WaitForTurnEnd/OnListenCharacterDie"
        },
    ))
}

impl PeakJudge {
    pub fn load(
        loader: &mut GameDataLoader,
        stage_id: i64,
        selected_buff_id: Option<i64>,
    ) -> Result<Self, String> {
        let stage = load_challenge_stage(loader, stage_id)?;
        let rules = load_peak_rules(&mut loader.tables, &stage).map_err(|e| e.to_string())?;
        Self::new(rules, selected_buff_id)
    }

    pub fn new(rules: PeakRules, selected_buff_id: Option<i64>) -> Result<Self, String> {
        rules.validate_selection(selected_buff_id)?;
        Ok(Self {
            countdown_actor: format!("BattleEvent_{}", rules.battle_event_id),
            lineup: Lineup::default(),
            active_stars: None,
            rules,
            selected_buff_id,
        })
    }

    pub fn countdown_actor(&self) -> &str {
        &self.countdown_actor
    }

    fn rounds_left(&self, sim: &TurnSimulator) -> Result<u32, String> {
        let world = &sim.world;
        let cycles = world.challenge_turns_elapsed;
        if i64::from(world.stage_id) != self.rules.stage_id
            || !world.native_challenge
            || !world.get_entity(&self.countdown_actor).is_some_and(|e| {
                e.is_battle_event
                    && e.is_countdown
                    && e.battle_event_sub_type == "BattleVersusBarWarningEvent"
                    && i64::from(e.avatar_id) == self.rules.battle_event_id
            })
            || world.challenge_turn_limit != Some(self.rules.cycle_limit)
            || cycles > self.rules.cycle_limit
        {
            return Err(format!("stage {} {}: SetLevelChallengeTurnLimit {:?}, LevelChallengeTurnAcc {cycles}, expected limit {}", world.stage_id, self.countdown_actor, world.challenge_turn_limit, self.rules.cycle_limit));
        }
        Ok(self.rules.cycle_limit - cycles)
    }

    fn target_turns(&self, sim: &TurnSimulator) -> Result<Option<u32>, String> {
        let world = &sim.world;
        let completed = world
            .peak_turn_ends
            .iter()
            .filter(|(id, _)| i64::from(*id) == self.rules.battle_event_id)
            .count() as u32;
        if completed > world.challenge_turns_elapsed {
            return Err(format!(
                "{}: OnListenTurnEnd without a matching LevelChallengeTurnAcc",
                self.countdown_actor
            ));
        }
        // An opening ready event or an interrupted countdown need not reach TurnEnd.
        Ok((completed == world.challenge_turns_elapsed).then_some(completed))
    }

    /// Call after each completed VM boundary. Only the matching countdown actor may advance the clock.
    pub fn check(
        &self,
        sim: &TurnSimulator,
        countdown_ticks: u64,
        side_ended: bool,
    ) -> Result<Option<PeakScore>, String> {
        let world = &sim.world;
        let cycles = world.challenge_turns_elapsed;
        if countdown_ticks != u64::from(cycles) {
            return Err(format!(
                "{}: actor ticks {countdown_ticks} != LevelChallengeTurnAcc {cycles}",
                self.countdown_actor
            ));
        }
        let Some(result) = native_result(
            sim,
            side_ended,
            self.rounds_left(sim)? == 0,
            None,
            self.rules.wave_count,
            &self.rules.final_wave,
        )?
        else {
            return Ok(None);
        };
        self.score(
            result.0,
            result.1,
            cycles,
            self.target_turns(sim)?,
            &world.challenge_avatar_deaths,
        )
        .map(Some)
    }

    fn score(
        &self,
        outcome: NativeOutcome,
        reason: &str,
        cycles: u32,
        target_turns: Option<u32>,
        deaths: &[String],
    ) -> Result<PeakScore, String> {
        let won = outcome == NativeOutcome::Win;
        let extreme = self.rules.tier == PeakTier::Extreme;
        let mut targets = Vec::new();
        for target in &self.rules.targets {
            let actual = match target.condition {
                ChallengeCondition::TurnsAtMost => target_turns,
                ChallengeCondition::DeathsAtMost => Some(deaths.len() as u32),
                _ => return Err(format!("unsupported Peak target {}", target.id)),
            };
            targets.push(TargetResult {
                id: target.id,
                threshold: target.threshold,
                actual,
                met: if won {
                    actual
                        .zip(target.threshold)
                        .map(|(value, limit)| value <= limit)
                } else {
                    Some(false)
                },
            });
        }
        let achieved = targets
            .iter()
            .try_fold(0, |sum, t| Some(sum + u32::from(t.met?)));
        Ok(PeakScore {
            stage_id: self.rules.stage_id,
            group_id: self.rules.group_id,
            level_id: self.rules.level_id,
            avatar_ids: self.lineup.avatar_ids.clone(),
            relic_count: self.lineup.relic_count,
            light_cone_instance_ids: self.lineup.cones.clone(),
            relic_instance_ids: self.lineup.relics.clone(),
            selected_buff_id: self.selected_buff_id,
            outcome,
            reason: reason.into(),
            cycles,
            avatar_deaths: deaths.to_vec(),
            targets,
            stars: if extreme { None } else { achieved },
            hard_target: if extreme {
                achieved.map(|n| n == 1)
            } else {
                None
            },
            // TextMapCHS 7795447035405450900: direct hard clear credits 3 stars per knight, not combat history.
            credited_knight_stars: (extreme && won)
                .then_some(3 * self.rules.knight_ids.len() as u32),
        })
    }

    /// Caller supplies the simultaneously active knight records, never an amalgam of best attempts.
    fn active_knight_stars(&self, active: &[PeakScore]) -> Result<Option<u32>, String> {
        let mut remaining = self.rules.knight_ids.clone();
        let mut stars = Some(0);
        for score in active {
            let Some(index) = remaining.iter().position(|&id| id == score.level_id) else {
                return Err(format!(
                    "unexpected or duplicate active knight {}",
                    score.level_id
                ));
            };
            let turns = score
                .targets
                .iter()
                .zip(&self.rules.knight_targets)
                .find(|(_, target)| target.condition == ChallengeCondition::TurnsAtMost)
                .and_then(|(entry, _)| entry.actual);
            if score.group_id != self.rules.group_id
                || score.outcome != NativeOutcome::Win
                || turns.map_or(score.cycles == 0, |n| n != score.cycles)
                || score.selected_buff_id.is_some()
                || score.hard_target.is_some()
                || score.credited_knight_stars.is_some()
                || score.cycles >= self.rules.knight_cycle_limit
                || !matches!(
                    score.reason.as_str(),
                    "Stage_WriteLocalWin"
                        | "WaitInfiniteWaveRefresh/WaitForTurnEnd/OnListenCharacterDie"
                )
                || !deaths_match(&score.avatar_ids, &score.avatar_deaths)
                || self
                    .rules
                    .knight_ids
                    .iter()
                    .position(|&id| id == score.level_id)
                    .and_then(|i| self.rules.knight_stages.get(i))
                    != Some(&score.stage_id)
                || score.targets.len() != self.rules.knight_targets.len()
                || !score
                    .targets
                    .iter()
                    .zip(&self.rules.knight_targets)
                    .all(|(entry, target)| {
                        let actual = if target.condition == ChallengeCondition::DeathsAtMost {
                            Some(score.avatar_deaths.len() as u32)
                        } else {
                            turns
                        };
                        entry.id == target.id
                            && entry.threshold == target.threshold
                            && entry.actual == actual
                            && entry.met
                                == actual
                                    .zip(target.threshold)
                                    .map(|(value, limit)| value <= limit)
                    })
                || score.stars
                    != score
                        .targets
                        .iter()
                        .try_fold(0, |sum, t| Some(sum + u32::from(t.met?)))
            {
                return Err(format!("invalid active knight {}", score.level_id));
            }
            remaining.swap_remove(index);
            stars = if score.avatar_ids.is_empty() {
                None
            } else {
                stars.zip(score.stars).map(|(sum, n)| sum + n)
            };
        }
        Ok(if remaining.is_empty() { stars } else { None })
    }
}

#[derive(Clone, Debug)]
pub enum ModeJudge {
    Peak(PeakJudge),
    Challenge(ChallengeJudge),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ModeScore {
    Peak(PeakScore),
    Challenge(ChallengeScore),
}

/// Live counters only. A score or a verdict requires a settled native boundary.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub enum ModeProgress {
    Peak {
        rounds_left: u32,
        target_turns: Option<u32>,
        avatar_deaths: Vec<String>,
    },
    MemoryOfChaos {
        rounds_left: u32,
        wave_turns: Vec<u32>,
        avatar_deaths: Vec<String>,
    },
    ApocalypticShadow {
        global_action_delay: f64,
        remaining_raw: f64,
        remaining: u32,
        /// 90005 before the OnLeaveBattle loss override.
        delay_points: u32,
        /// 90004 expression at this boundary, not a confirmed write or rounded score.
        hp_raw_if_ended: Option<f64>,
    },
}

impl ModeJudge {
    pub fn progress(&self, sim: &TurnSimulator) -> Result<ModeProgress, String> {
        let world = &sim.world;
        let judge = match self {
            Self::Peak(peak) => {
                return Ok(ModeProgress::Peak {
                    rounds_left: peak.rounds_left(sim)?,
                    target_turns: peak.target_turns(sim)?,
                    avatar_deaths: world.challenge_avatar_deaths.clone(),
                })
            }
            Self::Challenge(judge) => judge,
        };
        let remaining = judge.remaining(sim)?;
        if let Some(scoring) = judge.rules.scoring.as_ref() {
            Ok(ModeProgress::ApocalypticShadow {
                global_action_delay: world.global_action_delay,
                remaining_raw: shadow_remaining_raw(scoring, world.global_action_delay),
                remaining,
                delay_points: shadow_delay_points(scoring, remaining)?,
                hp_raw_if_ended: shadow_boss_hp(sim, &judge.rules, scoring),
            })
        } else {
            Ok(ModeProgress::MemoryOfChaos {
                rounds_left: remaining,
                wave_turns: judge.wave_turns(sim)?,
                avatar_deaths: world.challenge_avatar_deaths.clone(),
            })
        }
    }

    pub fn countdown_actor(&self) -> Option<&str> {
        match self {
            Self::Peak(judge) => Some(judge.countdown_actor()),
            Self::Challenge(judge) => judge.countdown_actor(),
        }
    }

    pub fn check(
        &self,
        sim: &TurnSimulator,
        countdown_ticks: u64,
        side_ended: bool,
    ) -> Result<Option<ModeScore>, String> {
        Ok(match self {
            Self::Peak(judge) => judge
                .check(sim, countdown_ticks, side_ended)?
                .map(ModeScore::Peak),
            Self::Challenge(judge) => judge
                .check(sim, countdown_ticks, side_ended)?
                .map(ModeScore::Challenge),
        })
    }
}

impl ModeScore {
    pub fn outcome(&self) -> NativeOutcome {
        match self {
            Self::Peak(score) => score.outcome,
            Self::Challenge(score) => score.node.outcome,
        }
    }
    pub fn reason(&self) -> &str {
        match self {
            Self::Peak(score) => &score.reason,
            Self::Challenge(score) => &score.node.reason,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeScore {
    pub group_id: i64,
    pub maze_id: i64,
    pub stage_id: i64,
    pub tierce: bool,
    pub node: usize,
    #[serde(default)]
    pub avatar_ids: Vec<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relic_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub light_cone_instance_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relic_instance_ids: Vec<String>,
    pub selected_buff_id: Option<i64>,
    pub outcome: NativeOutcome,
    pub reason: String,
    pub progress: NodeProgress,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum NodeProgress {
    MemoryOfChaos {
        /// Count completed LevelChallengeTurnAcc tasks per wave, not partial AV intervals.
        wave_turns: Vec<u32>,
        avatar_deaths: Vec<String>,
        incapacitated: Vec<String>,
    },
    ApocalypticShadow(ShadowPoints),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShadowPoints {
    pub remaining: u32,
    pub delay_points: u32,
    /// Value written by the HP expression before any engine-side integer conversion.
    pub hp_raw: Option<f64>,
    pub hp_points: Option<u32>,
    pub total: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChallengeScore {
    pub node: NodeScore,
    pub floor: Option<FloorScore>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FloorScore {
    pub outcome: NativeOutcome,
    pub rounds_left: Option<u32>,
    pub total_points: Option<u32>,
    pub targets: Vec<TargetResult>,
    pub stars: Option<u32>,
    pub tierce_target: Option<TargetResult>,
}

#[derive(Clone, Debug)]
pub struct ChallengeJudge {
    rules: ChallengeRules,
    history: Vec<NodeScore>,
    selected_buff_id: Option<i64>,
    countdown_actor: Option<String>,
    lineup: Lineup,
}

impl ChallengeJudge {
    pub fn load(
        loader: &mut GameDataLoader,
        stage_id: i64,
        group_id: i64,
        tierce: bool,
        selected_buff_id: Option<i64>,
        history: &[NodeScore],
    ) -> Result<Self, String> {
        let stage = load_challenge_stage(loader, stage_id)?;
        let rules = load_challenge_rules(&mut loader.tables, &stage, group_id, tierce)
            .map_err(|e| e.to_string())?;
        Self::new(rules, selected_buff_id, history)
    }

    pub fn new(
        rules: ChallengeRules,
        selected_buff_id: Option<i64>,
        history: &[NodeScore],
    ) -> Result<Self, String> {
        rules.validate_selection(selected_buff_id)?;
        let mut seen = vec![false; rules.stage_ids.len()];
        for prior in history {
            let index = prior
                .node
                .checked_sub(1)
                .ok_or("challenge history node starts at 1")?;
            if prior.group_id != rules.group_id
                || prior.maze_id != rules.maze_id
                || prior.tierce != rules.tierce_target.is_some()
                || prior.node == rules.node
                || rules.stage_ids.get(index) != Some(&prior.stage_id)
                || seen[index]
                || prior.reason.is_empty()
            {
                return Err(format!(
                    "stage {}: foreign, duplicate or incomplete challenge history node {}",
                    rules.stage_id, prior.node
                ));
            }
            seen[index] = true;
            match (&prior.progress, rules.mode) {
                (
                    NodeProgress::MemoryOfChaos {
                        wave_turns,
                        avatar_deaths,
                        incapacitated,
                    },
                    ChallengeMode::MemoryOfChaos,
                ) => {
                    if prior.node >= rules.node
                        || prior.outcome != NativeOutcome::Win
                        || !matches!(
                            prior.reason.as_str(),
                            "Stage_WriteLocalWin"
                                | "DarkTeamDestroyCheck/WaitForTurnEnd/OnListenCharacterDie"
                        )
                        || !deaths_match(&prior.avatar_ids, avatar_deaths)
                        || incapacitated.iter().enumerate().any(|(i, name)| {
                            !avatar_deaths.contains(name) || incapacitated[..i].contains(name)
                        })
                        || (!prior.avatar_ids.is_empty()
                            && incapacitated.len() >= prior.avatar_ids.len())
                        || prior.selected_buff_id.is_some()
                        || rules.node_wave_counts.get(index) != Some(&wave_turns.len())
                    {
                        return Err(format!("invalid MoC history node {}", prior.node));
                    }
                }
                (NodeProgress::ApocalypticShadow(points), ChallengeMode::ApocalypticShadow) => {
                    let scoring = rules
                        .scoring
                        .as_ref()
                        .ok_or("missing Shadow scoring config")?;
                    let valid_result = match prior.outcome {
                        NativeOutcome::Win => matches!(
                            prior.reason.as_str(),
                            "Level_SpecialWin"
                                | "Stage_WriteLocalWin"
                                | "DarkTeamDestroyCheck/WaitForTurnEnd/OnListenCharacterDie"
                        ),
                        NativeOutcome::Loss if points.remaining == 0 => {
                            prior.reason == "StrongChallenge_Scoring_Ability_0002/TimeLimit"
                        }
                        NativeOutcome::Loss => matches!(
                            prior.reason.as_str(),
                            "Stage_WriteLocalLose"
                                | "Level_SpecialLose"
                                | "ByLevelLoseCheck/TeamLight.OnListenCharacterDie"
                        ),
                    };
                    if !valid_result
                        || !prior
                            .selected_buff_id
                            .is_some_and(|id| rules.node_buffs[index].contains(&id))
                        || points.remaining > scoring.max_delay_slice
                        || (prior.outcome == NativeOutcome::Win && points.remaining == 0)
                        || *points
                            != shadow_points(
                                scoring,
                                prior.outcome,
                                points.remaining,
                                points.hp_raw,
                            )?
                    {
                        return Err(format!("invalid Shadow history node {}", prior.node));
                    }
                }
                _ => return Err("challenge history mode mismatch".into()),
            }
        }
        let judge = Self {
            countdown_actor: rules.battle_event_id.map(|id| format!("BattleEvent_{id}")),
            lineup: Lineup::default(),
            rules,
            selected_buff_id,
            history: history.to_vec(),
        };
        judge.remaining_turn_limit()?;
        Ok(judge)
    }

    pub fn countdown_actor(&self) -> Option<&str> {
        self.countdown_actor.as_deref()
    }

    pub fn remaining_turn_limit(&self) -> Result<Option<u32>, String> {
        let Some(mut left) = self.rules.cycle_limit else {
            return Ok(None);
        };
        if self.history.len() + 1 != self.rules.node {
            return Err(format!(
                "stage {}: missing MoC history for shared ChallengeCountDown",
                self.rules.stage_id
            ));
        }
        for prior in &self.history {
            let NodeProgress::MemoryOfChaos { wave_turns, .. } = &prior.progress else {
                return Err("expected MoC history".into());
            };
            for &used in wave_turns {
                left = left
                    .checked_sub(used)
                    .filter(|n| *n > 0)
                    .ok_or("MoC history exhausts ChallengeCountDown")?;
            }
        }
        Ok(Some(left))
    }

    fn remaining(&self, sim: &TurnSimulator) -> Result<u32, String> {
        let world = &sim.world;
        let rules = &self.rules;
        if !world.native_challenge
            || i64::from(world.stage_id) != rules.stage_id
            || world.challenge_turn_limit != self.remaining_turn_limit()?
        {
            return Err(format!(
                "stage {}: inconsistent native challenge clock",
                rules.stage_id
            ));
        }
        if let Some(scoring) = &rules.scoring {
            if world.challenge_turns_elapsed != 0
                || !world.global_action_delay.is_finite()
                || world.global_action_delay < 0.0
            {
                return Err(
                    "invalid StrongChallenge_Scoring_Ability_0002 GlobalActionDelay".into(),
                );
            }
            // StrongChallenge_Scoring_Ability.json:1010–1101 floors the remainder, not elapsed AV.
            Ok(shadow_remaining_raw(scoring, world.global_action_delay)
                .floor()
                .max(0.0) as u32)
        } else {
            let limit = world
                .challenge_turn_limit
                .ok_or("missing MoC ChallengeCountDown")?;
            let actor = self.countdown_actor().ok_or("missing MoC event ID")?;
            if world.challenge_turns_elapsed > limit
                || (world.challenge_turns_elapsed < limit
                    && !world.get_entity(actor).is_some_and(|e| {
                        e.is_countdown && Some(i64::from(e.avatar_id)) == rules.battle_event_id
                    }))
            {
                return Err(format!(
                    "stage {}: invalid MoC event {actor}",
                    rules.stage_id
                ));
            }
            Ok(limit - world.challenge_turns_elapsed)
        }
    }

    fn wave_turns(&self, sim: &TurnSimulator) -> Result<Vec<u32>, String> {
        let world = &sim.world;
        if world.challenge_turn_waves.len() != world.challenge_turns_elapsed as usize {
            return Err("missing LevelChallengeTurnAcc wave history".into());
        }
        let mut wave_turns = vec![0; self.rules.wave_count];
        for &wave in &world.challenge_turn_waves {
            let slot = wave
                .checked_sub(1)
                .and_then(|i| wave_turns.get_mut(i as usize))
                .ok_or("invalid MoC countdown wave")?;
            *slot += 1;
        }
        Ok(wave_turns)
    }

    pub fn check(
        &self,
        sim: &TurnSimulator,
        countdown_ticks: u64,
        side_ended: bool,
    ) -> Result<Option<ChallengeScore>, String> {
        let world = &sim.world;
        let rules = &self.rules;
        if countdown_ticks != u64::from(world.challenge_turns_elapsed) {
            return Err(format!(
                "stage {}: actor ticks {countdown_ticks} != LevelChallengeTurnAcc {}",
                rules.stage_id, world.challenge_turns_elapsed
            ));
        }
        let remaining = self.remaining(sim)?;
        let Some((outcome, reason)) = native_result(
            sim,
            side_ended,
            remaining == 0,
            Some(rules.mode),
            rules.wave_count,
            &rules.final_wave,
        )?
        else {
            return Ok(None);
        };
        let progress = if let Some(scoring) = &rules.scoring {
            let raw = if outcome == NativeOutcome::Loss {
                shadow_boss_hp(sim, rules, scoring)
            } else {
                None
            };
            NodeProgress::ApocalypticShadow(shadow_points(scoring, outcome, remaining, raw)?)
        } else {
            let wave_turns = self.wave_turns(sim)?;
            let incapacitated = world
                .entities
                .iter()
                .filter(|e| is_challenge_avatar(e) && confirmed_dead(e))
                .map(|e| e.name.clone())
                .collect();
            NodeProgress::MemoryOfChaos {
                wave_turns,
                avatar_deaths: world.challenge_avatar_deaths.clone(),
                incapacitated,
            }
        };
        let node = NodeScore {
            group_id: rules.group_id,
            maze_id: rules.maze_id,
            stage_id: rules.stage_id,
            tierce: rules.tierce_target.is_some(),
            node: rules.node,
            avatar_ids: self.lineup.avatar_ids.clone(),
            relic_count: self.lineup.relic_count,
            light_cone_instance_ids: self.lineup.cones.clone(),
            relic_instance_ids: self.lineup.relics.clone(),
            selected_buff_id: self.selected_buff_id,
            outcome,
            reason: reason.into(),
            progress,
        };
        let floor = if self.history.len() + 1 == rules.stage_ids.len()
            && !node.avatar_ids.is_empty()
            && self.history.iter().all(|n| !n.avatar_ids.is_empty())
        {
            Some(self.settle_floor(&node, remaining))
        } else {
            None
        };
        Ok(Some(ChallengeScore { node, floor }))
    }

    fn settle_floor(&self, node: &NodeScore, remaining: u32) -> FloorScore {
        let nodes = self.history.iter().chain(std::iter::once(node));
        let won = nodes.clone().all(|n| n.outcome == NativeOutcome::Win);
        let rounds_left = self.rules.cycle_limit.map(|_| remaining);
        let total_points = nodes.clone().try_fold(0u32, |sum, n| match &n.progress {
            NodeProgress::ApocalypticShadow(score) => sum.checked_add(score.total?),
            _ => None,
        });
        // A revive may separate the final downed count from the number of death events.
        let death_bounds =
            nodes
                .clone()
                .try_fold((0u32, 0u32), |(low, high), n| match &n.progress {
                    NodeProgress::MemoryOfChaos {
                        avatar_deaths,
                        incapacitated,
                        ..
                    } if incapacitated
                        .iter()
                        .all(|name| avatar_deaths.contains(name)) =>
                    {
                        Some((
                            low.checked_add(incapacitated.len() as u32)?,
                            high.checked_add(avatar_deaths.len() as u32)?,
                        ))
                    }
                    _ => None,
                });
        let evaluate = |target: &ChallengeTarget| {
            let actual = match target.condition {
                ChallengeCondition::RoundsLeftAtLeast => rounds_left,
                ChallengeCondition::DeathsAtMost => {
                    death_bounds.and_then(|(low, high)| (low == high).then_some(low))
                }
                ChallengeCondition::TotalScoreAtLeast => total_points,
                _ => None,
            };
            let met = if !won && self.rules.mode == ChallengeMode::MemoryOfChaos {
                Some(false)
            } else if target.condition == ChallengeCondition::DeathsAtMost {
                // TextMapCHS 15997122175768211822: at most N downed characters. N is nonnegative.
                match (death_bounds, target.threshold) {
                    (Some((0, 0)), _) => Some(true),
                    (Some((_, high)), Some(limit)) if high <= limit => Some(true),
                    (Some((low, _)), Some(limit)) if low > limit => Some(false),
                    _ => None,
                }
            } else {
                actual
                    .zip(target.threshold)
                    .map(|(value, limit)| value >= limit)
            };
            TargetResult {
                id: target.id,
                threshold: target.threshold,
                actual,
                met,
            }
        };
        let targets = self.rules.targets.iter().map(evaluate).collect::<Vec<_>>();
        let stars = targets
            .iter()
            .try_fold(0, |sum, t| Some(sum + u32::from(t.met?)));
        let tierce_target = self.rules.tierce_target.as_ref().map(|t| {
            let mut target = evaluate(t);
            // TextMapCHS 9326850012892598439 (MoC) and 7039255158974959772 (Shadow).
            if !won {
                target.met = Some(false);
            } else if self.rules.mode == ChallengeMode::MemoryOfChaos && target.met != Some(false) {
                target.met = if targets.iter().any(|t| t.met == Some(false)) {
                    Some(false)
                } else {
                    stars.zip(target.met).map(|(stars, met)| stars == 3 && met)
                };
            }
            target
        });
        FloorScore {
            outcome: if won {
                NativeOutcome::Win
            } else {
                NativeOutcome::Loss
            },
            rounds_left,
            total_points,
            targets,
            stars,
            tierce_target,
        }
    }
}

fn shadow_remaining_raw(scoring: &ShadowScoring, global_action_delay: f64) -> f64 {
    f64::from(scoring.max_delay_slice) - global_action_delay * 10.0
}

fn shadow_delay_points(scoring: &ShadowScoring, remaining: u32) -> Result<u32, String> {
    let product = u64::from(remaining) * u64::from(scoring.delay_cap);
    let range = u64::from(scoring.max_delay_slice);
    if range == 0 || product % range != 0 {
        return Err("unknown 90005 integer conversion".into());
    }
    Ok((product / range) as u32)
}

// 90004 has no final integer conversion in the public graph. Do not silently truncate fractional values.
fn shadow_points(
    scoring: &ShadowScoring,
    outcome: NativeOutcome,
    remaining: u32,
    raw: Option<f64>,
) -> Result<ShadowPoints, String> {
    let (delay_points, hp_raw) = match outcome {
        NativeOutcome::Win => (
            shadow_delay_points(scoring, remaining)?,
            Some(f64::from(scoring.hp_cap)),
        ),
        NativeOutcome::Loss => (0, raw),
    };
    if hp_raw.is_some_and(|v| !v.is_finite() || !(0.0..=f64::from(scoring.hp_cap)).contains(&v)) {
        return Err("invalid 90004 HP points".into());
    }
    // 90004 omits ModifyFunction. Even an integral intermediate write need not be the final score.
    let hp_points = (outcome == NativeOutcome::Win).then_some(scoring.hp_cap);
    Ok(ShadowPoints {
        remaining,
        delay_points,
        hp_raw,
        hp_points,
        total: hp_points.and_then(|hp| hp.checked_add(delay_points)),
    })
}

// Without a complete OnDestroy ledger, only a single supported, ordinary boss is identifiable.
fn shadow_boss_hp(
    sim: &TurnSimulator,
    rules: &ChallengeRules,
    scoring: &ShadowScoring,
) -> Option<f64> {
    let world = &sim.world;
    let [(monster, phases)] = rules.final_wave.as_slice() else {
        return None;
    };
    if rules.wave_count != 1
        || !world.pending_dying_entities.is_empty()
        || world.attack_scope_depth != 0
        || world.pending_after_attack.is_some()
    {
        return None;
    }
    let mut bosses = world
        .entities
        .iter()
        .filter(|e| e.is_enemy && e.is_boss && !e.is_battle_event && !e.is_stage_controller);
    let boss = bosses.next()?;
    if bosses.next().is_some()
        || i64::from(boss.monster_id) != *monster
        || boss.phase_max_hps.len() != *phases
        || !matches!(boss.death_state(), DeathState::Alive | DeathState::Dead)
        || boss.is_departed
        || ["IF_W1_CocoliaP1", "IF_W1_CocoliaP2"]
            .map(crate::expr::dotnet_hash)
            .into_iter()
            .any(|key| {
                boss.custom_value_tag_hashes.contains(&key)
                    || world
                        .entity_dynamics
                        .get_str(&boss.name, key)
                        .is_some_and(|v| v != 0.0)
            })
        || (4200510..=4200519).contains(&rules.stage_id)
        || rules.stage_id == 420052
        || matches!(
            boss.monster_id,
            100501400 | 100401400 | 100402600 | 100501410 | 100401410 | 100402610 | 401402100
        )
        || world
            .modifier_engine
            .has_modifier(&boss.name, "MCommon_Servant", None)
    {
        return None;
    }
    let phase = usize::try_from(boss.monster_phase).ok()?;
    let max = boss.phase_max_hps.iter().sum::<f64>();
    if phase == 0
        || phase > *phases
        || max <= 0.0
        || !max.is_finite()
        || !boss.current_hp.is_finite()
        || boss.current_hp < 0.0
    {
        return None;
    }
    let left =
        if world
            .modifier_engine
            .has_modifier("__LEVEL__", "MCommon_GluttonyTrigger_Mark", None)
        {
            0.0
        } else {
            boss.current_hp + boss.phase_max_hps[phase..].iter().sum::<f64>()
        };
    (left <= max).then(|| (max - left) / max * f64::from(scoring.hp_cap))
}

#[cfg(test)]
mod tests {
    mod history;

    use super::*;
    use crate::entity::EntityId;
    use crate::vm::target_alias::ExecutionContext;
    use serde_json::json;

    fn fixture() -> (PeakJudge, TurnSimulator) {
        let rules = PeakRules {
            stage_id: 30512022,
            group_id: 12,
            level_id: 1204,
            knight_ids: vec![1201, 1202, 1203],
            knight_stages: vec![30512011, 30512012, 30512013],
            knight_cycle_limit: 7,
            knight_targets: Vec::new(),
            tier: PeakTier::Extreme,
            battle_event_id: 30504,
            cycle_limit: 3,
            rage_window_cycles: 0,
            reset_cycle_gauge_on_wave_switch: false,
            tag_buff_ids: vec![3033094, 3033052, 3033072],
            selectable_buff_ids: vec![3033096, 3033060, 3033066],
            targets: vec![ChallengeTarget {
                id: 3007,
                condition: ChallengeCondition::TurnsAtMost,
                threshold: Some(2),
            }],
            wave_count: 1,
            final_wave: vec![(503501202, 3)],
        };
        let judge = PeakJudge::new(rules, Some(3033096)).unwrap();
        let mut sim = TurnSimulator::new();
        sim.world.native_challenge = true;
        sim.world.stage_id = 30512022;
        sim.world.is_infinite_wave = true;
        sim.world.challenge_turn_limit = Some(3);
        let mut avatar = Entity::new(EntityId(1), "avatar", 120.0, 100.0, false);
        avatar.avatar_id = 1506;
        sim.world.add_entity(avatar);
        let mut enemy = Entity::new(EntityId(2), "king", 120.0, 300.0, true);
        enemy.monster_id = 503501202;
        enemy.max_phase = 3;
        sim.world.add_entity(enemy);
        let mut clock = Entity::new(EntityId(3), judge.countdown_actor(), 100.0, 1000.0, false);
        clock.avatar_id = 30504;
        clock.is_countdown = true;
        clock.is_battle_event = true;
        clock.battle_event_sub_type = "BattleVersusBarWarningEvent".into();
        sim.world.add_entity(clock);
        (judge, sim)
    }

    #[test]
    fn peak_countdown_not_av_and_phase_limbo_not_victory() {
        let (judge, mut sim) = fixture();
        sim.world.current_av = 500.0;
        let actor = judge.countdown_actor();
        let mut ctx = ExecutionContext::new(actor, "CountDown");
        let mut opening = sim.clone();
        opening
            .world
            .execute_task(
                &json!({"$type":"RPG.GameCore.LevelChallengeTurnAcc"}),
                &mut ctx,
            )
            .unwrap();
        opening
            .world
            .dispatch_event("OnListenTurnEnd", None, &mut ctx)
            .unwrap();
        assert_eq!(judge.target_turns(&opening), Ok(None));
        opening.world.current_turn_id = 1;
        opening.world.current_turn_entity = Some("avatar".into());
        opening
            .world
            .dispatch_event("OnListenTurnEnd", None, &mut ctx)
            .unwrap();
        assert_eq!(judge.target_turns(&opening), Ok(None));
        assert!(opening.world.peak_turn_ends.is_empty());
        for turn_id in [1, 2] {
            sim.world.current_turn_id = turn_id;
            sim.world.current_turn_entity = Some(actor.into());
            sim.world
                .execute_task(
                    &json!({"$type":"RPG.GameCore.LevelChallengeTurnAcc"}),
                    &mut ctx,
                )
                .unwrap();
            assert_eq!(judge.target_turns(&sim), Ok(None));
            sim.world
                .dispatch_event("OnListenTurnEnd", None, &mut ctx)
                .unwrap();
            sim.world
                .dispatch_event("OnListenTurnEnd", None, &mut ctx)
                .unwrap();
            assert_eq!(judge.target_turns(&sim), Ok(Some(turn_id as u32)));
        }
        sim.world.current_turn_entity = None;
        assert_eq!(
            ModeJudge::Peak(judge.clone()).progress(&sim),
            Ok(ModeProgress::Peak {
                rounds_left: 1,
                target_turns: Some(2),
                avatar_deaths: vec![],
            })
        );
        assert_eq!(judge.check(&sim, 2, false), Ok(None));
        assert!(judge.check(&sim, 1, false).is_err());
        let mut timed = sim.clone();
        timed
            .world
            .execute_task(
                &json!({"$type":"RPG.GameCore.LevelChallengeTurnAcc"}),
                &mut ExecutionContext::new(judge.countdown_actor(), "CountDown"),
            )
            .unwrap();
        let loss = judge.check(&timed, 3, false).unwrap().unwrap();
        assert_eq!(loss.targets[0].actual, None);
        assert_eq!(
            (loss.outcome, loss.hard_target, loss.credited_knight_stars),
            (NativeOutcome::Loss, Some(false), None)
        );
        sim.world.get_entity_mut("king").unwrap().current_hp = 0.0;
        assert!(judge.check(&sim, 2, true).is_err());
        sim.world
            .dispatch_listen_die_once("king", "avatar")
            .unwrap();
        assert!(judge.check(&sim, 2, true).is_err());
        let king = sim.world.get_entity_mut("king").unwrap();
        king.monster_phase = 3;
        king.vm_phase_change_pending = true;
        assert!(judge.check(&sim, 2, true).is_err());
        sim.world
            .get_entity_mut("king")
            .unwrap()
            .vm_phase_change_pending = false;
        let mut no_turn_end = sim.clone();
        no_turn_end.world.peak_turn_ends.pop();
        let unknown = judge.check(&no_turn_end, 2, true).unwrap().unwrap();
        assert_eq!(
            (
                unknown.outcome,
                unknown.targets[0].actual,
                unknown.hard_target
            ),
            (NativeOutcome::Win, None, None)
        );
        let win = judge.check(&sim, 2, true).unwrap().unwrap();
        assert_eq!(
            (
                win.outcome,
                win.stars,
                win.hard_target,
                win.credited_knight_stars
            ),
            (NativeOutcome::Win, None, Some(true), Some(9))
        );
        assert_eq!(judge.active_knight_stars(&[]), Ok(None));
        assert!(judge.active_knight_stars(&[win]).is_err());
    }

    #[test]
    fn peak_death_event_not_temporary_absence_and_no_duplicate_after_force_kill() {
        let (judge, mut sim) = fixture();
        let avatar = sim.world.get_entity_mut("avatar").unwrap();
        avatar.is_departed = true;
        assert!(judge.check(&sim, 0, true).is_err());
        sim.world.get_entity_mut("avatar").unwrap().is_departed = false;
        sim.world
            .execute_task(
                &json!({"$type":"RPG.GameCore.ForceKill","TargetType":{"Alias":"Caster"}}),
                &mut ExecutionContext::new("avatar", "test"),
            )
            .unwrap();
        sim.world
            .pending_dying_entities
            .push(("avatar".into(), "king".into()));
        sim.world.settle_attack_boundary().unwrap();
        assert_eq!(sim.world.challenge_avatar_deaths, ["avatar"]);
        assert_eq!(
            judge.check(&sim, 0, true).unwrap().unwrap().outcome,
            NativeOutcome::Loss
        );
        sim.world.get_entity_mut("avatar").unwrap().current_hp = 10.0;
        sim.world
            .emit_hp_change("avatar", 10.0, None, "", false)
            .unwrap();
        assert_eq!(sim.world.challenge_avatar_deaths.len(), 1);
        assert!(judge.check(&sim, 0, true).is_err());
        sim.world.get_entity_mut("avatar").unwrap().current_hp = 0.0;
        sim.world
            .pending_dying_entities
            .push(("avatar".into(), "king".into()));
        sim.world.settle_attack_boundary().unwrap();
        assert_eq!(sim.world.challenge_avatar_deaths, ["avatar", "avatar"]);
    }

    #[test]
    fn peak_history_keeps_only_simultaneous_knight_results() {
        let (mut judge, _) = fixture();
        judge.rules.tier = PeakTier::Knight;
        judge.selected_buff_id = None;
        judge.rules.targets = vec![
            ChallengeTarget {
                id: 3001,
                condition: ChallengeCondition::TurnsAtMost,
                threshold: Some(4),
            },
            ChallengeTarget {
                id: 3002,
                condition: ChallengeCondition::TurnsAtMost,
                threshold: Some(2),
            },
            ChallengeTarget {
                id: 3000,
                condition: ChallengeCondition::DeathsAtMost,
                threshold: Some(0),
            },
        ];
        judge.rules.knight_targets = judge.rules.targets.clone();
        let mut active = Vec::new();
        for id in [1201, 1202, 1203] {
            judge.rules.level_id = id;
            judge.rules.stage_id = 30512011 + id - 1201;
            judge.lineup.avatar_ids = vec![id];
            let score = judge
                .score(
                    NativeOutcome::Win,
                    "Stage_WriteLocalWin",
                    2,
                    Some(2),
                    &[format!("UID_{id}")],
                )
                .unwrap();
            assert_eq!(score.stars, Some(2));
            active.push(score);
        }
        assert_eq!(judge.active_knight_stars(&active[..2]), Ok(None));
        assert_eq!(judge.active_knight_stars(&active), Ok(Some(6)));
        let mut incomplete = active.clone();
        incomplete[2] = judge
            .score(
                NativeOutcome::Win,
                "Stage_WriteLocalWin",
                2,
                None,
                &["UID_1203".into()],
            )
            .unwrap();
        assert_eq!(incomplete[2].stars, None);
        assert_eq!(judge.active_knight_stars(&incomplete), Ok(None));
        let mut wrong_stage = active.clone();
        wrong_stage[0].stage_id = 30512022;
        assert!(judge.active_knight_stars(&wrong_stage).is_err());
        let mut wrong_stars = active.clone();
        wrong_stars[2].stars = Some(3);
        assert!(judge.active_knight_stars(&wrong_stars).is_err());
        active.push(active[0].clone());
        assert!(judge.active_knight_stars(&active).is_err());
    }

    fn loader_480() -> GameDataLoader {
        let root = std::env::var_os("HSR_AXIS_DATA")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480")
            });
        GameDataLoader::with_ability_index(root, Default::default())
    }

    #[test]
    #[ignore = "requires fixed 4.8.0 tables from prepare-axis480.sh"]
    fn moc_shared_clock_real_ticks_and_missing_target_survive_node_handoff() {
        let mut loader = loader_480();
        let mut first =
            ChallengeJudge::load(&mut loader, 30128121, 1038, false, None, &[]).unwrap();
        first.lineup.avatar_ids = vec![1511, 1503];
        assert_eq!(first.remaining_turn_limit().unwrap(), Some(30));
        assert!(
            ChallengeJudge::load(&mut loader, 30128122, 1038, false, None, &[])
                .unwrap_err()
                .contains("history")
        );
        let mut sim = TurnSimulator::new();
        sim.world.native_challenge = true;
        sim.world.stage_id = 30128121;
        sim.world.challenge_turn_limit = first.remaining_turn_limit().unwrap();
        let name = first.countdown_actor().unwrap();
        let mut clock = Entity::new(EntityId(1), name, 100.0, 1000.0, false);
        clock.avatar_id = 30151;
        clock.is_countdown = true;
        clock.is_battle_event = true;
        sim.world.add_entity(clock);
        let mut ctx = ExecutionContext::new(name, "BattleEventAbility_ChallengeTurnLimit");
        let tick = json!({"$type":"RPG.GameCore.LevelChallengeTurnAcc"});
        for wave in [1, 1, 2] {
            sim.world.current_wave = wave;
            sim.world.execute_task(&tick, &mut ctx).unwrap();
        }
        assert_eq!(first.check(&sim, 3, false), Ok(None));
        sim.world
            .triggered_custom_strings
            .push("Stage_WriteLocalWin".into());
        let first = first.check(&sim, 3, false).unwrap().unwrap();
        assert_eq!(first.floor, None);
        assert!(
            matches!(&first.node.progress,NodeProgress::MemoryOfChaos{wave_turns,..} if wave_turns==&[2,1])
        );
        let history = [first.node];
        assert!(ChallengeJudge::load(&mut loader, 30128122, 1038, true, None, &history).is_err());
        let mut second =
            ChallengeJudge::load(&mut loader, 30128122, 1038, false, None, &history).unwrap();
        second.lineup.avatar_ids = vec![1506, 1501];
        assert_eq!(second.remaining_turn_limit().unwrap(), Some(27));
        sim.world.stage_id = 30128122;
        sim.world.challenge_turn_limit = second.remaining_turn_limit().unwrap();
        let judge = ModeJudge::Challenge(second);
        assert_eq!(
            judge.progress(&sim),
            Ok(ModeProgress::MemoryOfChaos {
                rounds_left: 24,
                wave_turns: vec![2, 1],
                avatar_deaths: vec![],
            })
        );
        let score = judge.check(&sim, 3, false).unwrap().unwrap();
        assert_eq!(score.outcome(), NativeOutcome::Win);
        let ModeScore::Challenge(score) = score else {
            panic!("expected MoC")
        };
        let floor = score.floor.unwrap();
        assert_eq!(floor.rounds_left, Some(24));
        assert_eq!(
            floor.targets.iter().map(|t| t.met).collect::<Vec<_>>(),
            [Some(true), Some(true), Some(true)]
        );
        assert_eq!(floor.targets[2].threshold, None);
        assert_eq!(floor.stars, Some(3));
        let ModeJudge::Challenge(mut judge) = judge else {
            unreachable!()
        };
        let mut node = score.node;
        let NodeProgress::MemoryOfChaos {
            avatar_deaths,
            incapacitated,
            ..
        } = &mut node.progress
        else {
            unreachable!()
        };
        avatar_deaths.push("UID_1506".into());
        incapacitated.push("UID_1506".into());
        let one = judge.settle_floor(&node, 24);
        assert_eq!(
            (one.targets[2].actual, one.targets[2].met, one.stars),
            (Some(1), None, None)
        );
        let NodeProgress::MemoryOfChaos { incapacitated, .. } = &mut node.progress else {
            unreachable!()
        };
        incapacitated.clear();
        let revived = judge.settle_floor(&node, 24);
        assert_eq!(
            (revived.targets[2].actual, revived.targets[2].met),
            (None, None)
        );
        judge.rules.targets[2].threshold = Some(1);
        let bounded = judge.settle_floor(&node, 24);
        assert_eq!(
            (
                bounded.targets[2].actual,
                bounded.targets[2].met,
                bounded.stars
            ),
            (None, Some(true), Some(3))
        );
    }

    #[test]
    #[ignore = "requires fixed 4.8.0 tables from prepare-axis480.sh"]
    fn shadow_native_floor_rounding_loss_and_reused_stage_history() {
        let mut loader = loader_480();
        let mut first =
            ChallengeJudge::load(&mut loader, 420594, 3024, false, Some(3111083), &[]).unwrap();
        first.lineup.avatar_ids = vec![1511];
        let mut sim = TurnSimulator::new();
        sim.world.native_challenge = true;
        sim.world.stage_id = 420594;
        assert_eq!(first.countdown_actor(), None);
        sim.advance_clock(700.25);
        let judge = ModeJudge::Challenge(first.clone());
        assert_eq!(
            judge.progress(&sim),
            Ok(ModeProgress::ApocalypticShadow {
                global_action_delay: 70.025,
                remaining_raw: 1299.75,
                remaining: 1299,
                delay_points: 1299,
                hp_raw_if_ended: None,
            })
        );
        assert_eq!(first.check(&sim, 0, false).unwrap(), None);
        sim.world
            .triggered_custom_strings
            .push("Level_SpecialWin".into());
        let score = first.check(&sim, 0, false).unwrap().unwrap();
        let NodeProgress::ApocalypticShadow(points) = &score.node.progress else {
            panic!("expected Shadow")
        };
        assert_eq!(
            (
                points.remaining,
                points.delay_points,
                points.hp_points,
                points.total
            ),
            (1299, 1299, Some(2000), Some(3299))
        );
        assert_eq!(score.floor, None);
        let history = [score.node];
        assert!(
            ChallengeJudge::load(&mut loader, 420604, 3023, false, Some(3111092), &history)
                .is_err()
        );
        let mut second =
            ChallengeJudge::load(&mut loader, 420604, 3024, false, Some(3111092), &history)
                .unwrap();
        second.lineup.avatar_ids = vec![1506];
        sim.world.stage_id = 420604;
        sim.world.global_action_delay = 69.9;
        let floor = second
            .check(&sim, 0, false)
            .unwrap()
            .unwrap()
            .floor
            .unwrap();
        assert_eq!((floor.total_points, floor.stars), (Some(6600), Some(3)));
        sim.world.triggered_custom_strings.clear();
        let mut boss = Entity::new(EntityId(2), "boss", 100.0, 100.0, true);
        boss.monster_id = 202401604;
        boss.is_boss = true;
        boss.max_phase = 2;
        boss.phase_max_hps = vec![100.0, 100.0];
        boss.current_hp = 88.875;
        sim.world.add_entity(boss);
        sim.world.global_action_delay = 199.9;
        assert!(second.check(&sim, 0, false).unwrap().is_none());
        sim.world.global_action_delay = 199.925;
        let lost = second.check(&sim, 0, false).unwrap().unwrap();
        assert_eq!(lost.node.outcome, NativeOutcome::Loss);
        let NodeProgress::ApocalypticShadow(points) = lost.node.progress else {
            panic!("expected Shadow")
        };
        assert_eq!(
            (
                points.remaining,
                points.delay_points,
                points.hp_raw,
                points.hp_points,
                points.total
            ),
            (0, 0, Some(111.25), None, None)
        );
        let floor = lost.floor.unwrap();
        assert_eq!((floor.total_points, floor.stars), (None, None));
        let judge = ModeJudge::Challenge(second.clone());
        assert!(matches!(
            judge.progress(&sim),
            Ok(ModeProgress::ApocalypticShadow {
                hp_raw_if_ended: Some(111.25),
                ..
            })
        ));
        sim.world.entity_dynamics.insert(
            (
                "boss".to_owned(),
                crate::expr::dotnet_hash("IF_W1_CocoliaP1"),
            ),
            1.0,
        );
        assert!(matches!(
            judge.progress(&sim),
            Ok(ModeProgress::ApocalypticShadow {
                hp_raw_if_ended: None,
                ..
            })
        ));
        sim.world.global_action_delay = f64::NAN;
        assert!(judge.progress(&sim).is_err());
        sim.world.global_action_delay = 199.925;
        sim.world
            .triggered_custom_strings
            .push("Level_SpecialWin".into());
        assert!(second.check(&sim, 0, false).is_err());
    }

    #[test]
    fn settled_side_accepts_owner_torn_down_and_phase_tagged_single_phase_parts_and_keeps_invariants(
    ) {
        let mut sim = TurnSimulator::new();
        sim.world.stage_id = 990001;
        sim.world.current_wave = 1;

        let mut ally = Entity::new(EntityId(1), "ally", 100.0, 1000.0, false);
        ally.avatar_id = 1001;
        sim.world.add_entity(ally);

        let mut boss = Entity::new(EntityId(10), "boss", 100.0, 1000.0, true);
        boss.monster_id = 9001;
        boss.max_phase = 2;
        boss.monster_phase = 2;
        boss.phase_max_hps = vec![1000.0, 1000.0];
        boss.current_hp = 0.0;
        sim.world.add_entity(boss);

        // Alive single-phase owned body part (torn down on boss death).
        let mut part1 = Entity::new(EntityId(11), "part1", 100.0, 500.0, true);
        part1.monster_id = 9101;
        part1.is_body_part = true;
        part1.body_part_owner = Some("boss".into());
        part1.max_phase = 1;
        part1.monster_phase = 1;
        sim.world.add_entity(part1);

        // Single-phase owned body part tagged with SetMonsterPhase(2) (e.g. AML_Boss_00_Part_IF)
        // and parked in unselectable DeathrattleLimbo with deferred_listen_die.
        let mut part2 = Entity::new(EntityId(12), "part2", 100.0, 500.0, true);
        part2.monster_id = 9102;
        part2.is_body_part = true;
        part2.body_part_owner = Some("boss".into());
        part2.max_phase = 1;
        part2.monster_phase = 2;
        part2.current_hp = 0.0;
        part2.is_unselectable = true;
        part2.in_deathrattle_limbo = true;
        part2.deferred_listen_die = true;
        sim.world.add_entity(part2);

        // Single-phase summoned add tagged with SetMonsterPhase(2) (e.g. DawnsEyePart_03/04),
        // already confirmed dead via OnListenCharacterDie.
        let mut summon = Entity::new(EntityId(13), "summon", 100.0, 500.0, true);
        summon.monster_id = 9103;
        summon.max_phase = 1;
        summon.monster_phase = 2;
        summon.current_hp = 0.0;
        summon.listen_die_dispatched = true;
        sim.world.add_entity(summon);

        let final_wave = [(9001, 2)];

        // Before boss OnListenCharacterDie, boss and parts are not confirmed dead -> must fail.
        let err = settled_side(&sim, false, 1, &final_wave).unwrap_err();
        assert!(err.contains("missing final-phase OnListenCharacterDie for enemy or part"));

        // Boss death tears down part1 & part2, dispatching their OnListenCharacterDie.
        sim.world.dispatch_listen_die_once("boss", "ally").unwrap();
        assert_eq!(
            settled_side(&sim, false, 1, &final_wave),
            Ok((
                NativeOutcome::Win,
                "DarkTeamDestroyCheck/WaitForTurnEnd/OnListenCharacterDie",
            ))
        );

        // Anti-masking 1: dead part missing OnListenCharacterDie still fails closed.
        let mut missing_die = sim.clone();
        missing_die
            .world
            .get_entity_mut("part1")
            .unwrap()
            .listen_die_dispatched = false;
        assert!(settled_side(&missing_die, false, 1, &final_wave)
            .unwrap_err()
            .contains("missing final-phase OnListenCharacterDie for enemy or part"));

        // Anti-masking 2: dead part still flagged deferred_listen_die or in limbo still fails.
        let mut deferred = sim.clone();
        deferred
            .world
            .get_entity_mut("part1")
            .unwrap()
            .deferred_listen_die = true;
        assert!(settled_side(&deferred, false, 1, &final_wave)
            .unwrap_err()
            .contains("missing final-phase OnListenCharacterDie for enemy or part"));

        let mut limbo = sim.clone();
        limbo
            .world
            .get_entity_mut("part2")
            .unwrap()
            .in_deathrattle_limbo = true;
        assert!(settled_side(&limbo, false, 1, &final_wave)
            .unwrap_err()
            .contains("missing final-phase OnListenCharacterDie for enemy or part"));

        // Anti-masking 3: multi-phase boss under-phase (1 < 2) or over-phase (3 != 2) still fails.
        let mut under_phase = sim.clone();
        under_phase
            .world
            .get_entity_mut("boss")
            .unwrap()
            .monster_phase = 1;
        assert!(settled_side(&under_phase, false, 1, &final_wave)
            .unwrap_err()
            .contains("missing final-phase OnListenCharacterDie for enemy or part"));

        let mut over_phase = sim.clone();
        over_phase
            .world
            .get_entity_mut("boss")
            .unwrap()
            .monster_phase = 3;
        assert!(settled_side(&over_phase, false, 1, &final_wave)
            .unwrap_err()
            .contains("missing final-phase OnListenCharacterDie for enemy or part"));

        // Anti-masking 4: multi-phase body part torn down before its final phase still fails
        // (teardown must never forge monster_phase).
        let mut mp_part = sim.clone();
        let p = mp_part.world.get_entity_mut("part1").unwrap();
        p.max_phase = 2;
        p.phase_max_hps = vec![500.0, 500.0];
        p.monster_phase = 1;
        assert!(settled_side(&mp_part, false, 1, &final_wave)
            .unwrap_err()
            .contains("missing final-phase OnListenCharacterDie for enemy or part"));

        // Anti-masking 5: single-phase entity with invalid monster_phase == 0 fails closed.
        let mut zero_phase = sim.clone();
        zero_phase
            .world
            .get_entity_mut("part1")
            .unwrap()
            .monster_phase = 0;
        assert!(settled_side(&zero_phase, false, 1, &final_wave)
            .unwrap_err()
            .contains("missing final-phase OnListenCharacterDie for enemy or part"));

        // Anti-masking 6: required single-phase final_wave monster with bogus monster_phase == 2
        // still fails the exact final-wave phase requirement.
        let mut wave_add = sim.clone();
        let mut add = Entity::new(EntityId(14), "wave_add", 100.0, 500.0, true);
        add.monster_id = 9002;
        add.max_phase = 1;
        add.monster_phase = 2;
        add.current_hp = 0.0;
        add.listen_die_dispatched = true;
        wave_add.world.add_entity(add);
        assert!(settled_side(&wave_add, false, 1, &[(9001, 2), (9002, 1)])
            .unwrap_err()
            .contains("missing required final wave monster or phase"));
    }
}
