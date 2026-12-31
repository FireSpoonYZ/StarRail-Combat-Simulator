use super::loadout::{require_ability, Avatar, Loadout, Relic};
use super::session::EntryControls;
use crate::builder::{
    enter_battle, prepare_battle, run_entry, BattleEntry, BattleOpening, BattleSetupSpec,
    EntryContinuation,
};
use crate::damage::CritMode;
use crate::simulator::TurnSimulator;
use crate::stage::modes::{
    load_challenge_stage, ChallengeJudge, ModeJudge, NodeScore, PeakJudge, PeakScore,
};
use crate::status::StatType;
use hsr_data::stage::{load_challenge_rules, load_peak_rules, ChallengeMode, PeakTier};
use hsr_data::{resolve_maze_buff_abilities, AbilityIndex, CompiledStageSpec, GameDataLoader};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BattleInput {
    pub avatars: Vec<Avatar>,
    pub stage_id: i64,
    pub endgame: Endgame,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_knights: Vec<PeakScore>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub challenge_history: Vec<NodeScore>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub training: Option<Training>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pre_battle: Option<PreBattle>,
    #[serde(rename = "initialBP")]
    pub initial_bp: i32,
    pub max_turns: usize,
    pub elation_damage: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub manual_assist_ultra: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(tag = "mode", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Endgame {
    AnomalyArbitration(PeakOptions),
    MemoryOfChaos(ChallengeOptions),
    ApocalypticShadow(ChallengeOptions),
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChallengeOptions {
    pub group_id: i64,
    pub tierce: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_buff_id: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Tier {
    Knight,
    King,
    Extreme,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PeakOptions {
    pub tier: Tier,
    pub cycle_limit: u32,
    pub rage_window_cycles: u32,
    pub reset_cycle_gauge_on_wave_switch: bool,
    pub tag_buff_ids: Vec<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_buff_id: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Training {
    MaxAvailable,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreBattle {
    pub technique_order: Vec<usize>,
    pub attacker_slot: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemberSummary {
    pub id: i64,
    pub level: i64,
    pub promotion: i64,
    pub rank: i64,
    pub light_cone_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub light_cone_instance_id: Option<String>,
    pub light_cone_level: i64,
    pub light_cone_promotion: i64,
    pub light_cone_rank: i64,
    pub light_cone_skill_active: bool,
    pub apply_trace_stat_bonuses: bool,
    pub relic_items: Vec<Relic>,
    pub relics: usize,
    pub sub_affixes: usize,
    pub relic_sets: Vec<(i64, i64)>,
    pub skill_tree: BTreeMap<i64, i64>,
    pub skill_levels: BTreeMap<i64, i64>,
    pub special_pool: bool,
    pub hp: f64,
    pub max_hp: f64,
    pub initial_energy: f64,
    pub energy: f64,
    pub max_energy: f64,
    pub extra_special_sp: f64,
    pub base_speed: f64,
    pub speed: f64,
    pub crit_rate: f64,
    pub elation: f64,
}

/// The settled bootstrap through OnEnterBattle. Queued actions still belong to the simulator.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildSummary {
    pub stage_id: i64,
    pub level: i64,
    pub monster_ids: Vec<i64>,
    pub elite_group: i64,
    pub battle_event_ids: Vec<i64>,
    pub environment_buff_id: Option<i64>,
    pub challenge_turn_limit: Option<u32>,
    pub active_knight_stars: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history_gap: Option<String>,
    pub endgame: Endgame,
    pub training: Option<Training>,
    pub technique_ids: Vec<i64>,
    pub attack_id: Option<i64>,
    #[serde(rename = "initialBP")]
    pub initial_bp: i32,
    pub bp: i32,
    pub max_bp: i32,
    pub max_turns: usize,
    pub elation_damage: bool,
    pub elation_points: f64,
    pub members: Vec<MemberSummary>,
}

pub(crate) struct AxisSetup<'a> {
    pub stage: CompiledStageSpec,
    pub moc_countdown: Option<(i64, u32)>,
    pub loadouts: &'a [Loadout],
    pub avatars: &'a [Avatar],
    pub setup_only: Option<&'a mut AbilityIndex>,
}

struct ResolvedSetup {
    opening: BattleOpening,
    spec: BattleSetupSpec,
    judge: ModeJudge,
    expected_limit: Option<u32>,
    environment_buff_id: Option<i64>,
    light_cone_skill_active: Vec<bool>,
    trained: Vec<FxHashMap<i64, i64>>,
    technique_ids: Vec<i64>,
    attack_id: Option<i64>,
}

/// Validated input and data snapshot before any battle ability or RNG draw.
/// Clone once per worker; immutable tables and compiled abilities remain shared.
#[derive(Clone)]
pub struct PreparedBattle<'cfg> {
    pub(super) config: &'cfg BattleInput,
    pub(super) index: Arc<AbilityIndex>,
    sim: Box<TurnSimulator>,
    setup: Arc<ResolvedSetup>,
}

impl BattleInput {
    pub fn build(&self, loader: &mut GameDataLoader, seed: u64) -> Result<TurnSimulator, String> {
        self.build_with_judge(loader, seed).map(|(sim, _)| sim)
    }

    pub fn build_with_judge(
        &self,
        loader: &mut GameDataLoader,
        seed: u64,
    ) -> Result<(TurnSimulator, ModeJudge), String> {
        self.prepare(loader)?
            .start(seed)
            .map(|(sim, judge, _)| (sim, judge))
    }

    pub fn build_with_summary(
        &self,
        loader: &mut GameDataLoader,
        seed: u64,
    ) -> Result<(TurnSimulator, BuildSummary), String> {
        self.prepare(loader)?
            .start(seed)
            .map(|(sim, _, summary)| (sim, summary))
    }

    /// Compile once for independent runs. Prepare again after changing the input or loader.
    pub fn prepare(&self, loader: &mut GameDataLoader) -> Result<PreparedBattle<'_>, String> {
        self.prepare_inner(loader, None)
    }

    pub(super) fn build_compact_with_judge(
        &self,
        loader: &mut GameDataLoader,
        seed: u64,
        setup_only: &mut AbilityIndex,
    ) -> Result<(TurnSimulator, ModeJudge), String> {
        self.prepare_inner(loader, Some(setup_only))?
            .start_with_sources(seed, Some(setup_only), EntryControls::default())
            .map(|(sim, judge, _)| (sim, judge))
    }

    fn prepare_inner(
        &self,
        loader: &mut GameDataLoader,
        setup_only: Option<&mut AbilityIndex>,
    ) -> Result<PreparedBattle<'_>, String> {
        if !(1..=4).contains(&self.avatars.len())
            || !(0..=5).contains(&self.initial_bp)
            || self.max_turns == 0
        {
            return Err("invalid team size, initialBP or maxTurns".into());
        }
        if !self.elation_damage {
            return Err("disabling elationDamage is not supported".into());
        }
        let mut stage = load_challenge_stage(loader, self.stage_id)?;
        let mut moc_countdown = None;
        let (mut judge, plugin, expected_limit, environment_buff_id) = match &self.endgame {
            Endgame::AnomalyArbitration(options) => {
                if !self.challenge_history.is_empty() {
                    return Err("challengeHistory is not an arbitration record".into());
                }
                let rules =
                    load_peak_rules(&mut loader.tables, &stage).map_err(|e| e.to_string())?;
                let tier = match rules.tier {
                    PeakTier::Knight => Tier::Knight,
                    PeakTier::King => Tier::King,
                    PeakTier::Extreme => Tier::Extreme,
                };
                if tier != options.tier
                    || rules.cycle_limit != options.cycle_limit
                    || rules.rage_window_cycles != options.rage_window_cycles
                    || rules.reset_cycle_gauge_on_wave_switch
                        != options.reset_cycle_gauge_on_wave_switch
                    || rules.tag_buff_ids != options.tag_buff_ids
                {
                    return Err(format!(
                        "stage {}: endgame disagrees with Peak rules {rules:?}",
                        self.stage_id
                    ));
                }
                let judge = PeakJudge::new(rules, options.selected_buff_id)?;
                (
                    ModeJudge::Peak(judge),
                    options.selected_buff_id,
                    Some(options.cycle_limit),
                    None,
                )
            }
            Endgame::MemoryOfChaos(options) | Endgame::ApocalypticShadow(options) => {
                if !self.active_knights.is_empty() {
                    return Err("activeKnights is only valid for arbitration".into());
                }
                let rules = load_challenge_rules(
                    &mut loader.tables,
                    &stage,
                    options.group_id,
                    options.tierce,
                )
                .map_err(|e| e.to_string())?;
                if !matches!(
                    (&self.endgame, rules.mode),
                    (Endgame::MemoryOfChaos(_), ChallengeMode::MemoryOfChaos)
                        | (
                            Endgame::ApocalypticShadow(_),
                            ChallengeMode::ApocalypticShadow
                        )
                ) {
                    return Err(format!("stage {}: endgame mode mismatch", self.stage_id));
                }
                rules.decorate_stage(&mut stage)?;
                let event = rules.battle_event_id;
                let environment = rules.environment_buff_id;
                let judge =
                    ChallengeJudge::new(rules, options.selected_buff_id, &self.challenge_history)?;
                let limit = judge.remaining_turn_limit()?;
                moc_countdown = event.zip(limit);
                (
                    ModeJudge::Challenge(judge),
                    options.selected_buff_id,
                    limit,
                    Some(environment),
                )
            }
        };
        judge.validate_lineup(loader, &self.avatars, &self.active_knights)?;
        stage
            .waves
            .first()
            .ok_or_else(|| format!("stage {}: missing first wave", self.stage_id))?;
        let buffs = resolve_maze_buff_abilities(&mut loader.tables, plugin.as_slice())
            .map_err(|e| e.to_string())?;
        let idx = loader
            .ability_index
            .as_deref()
            .ok_or("missing ability index")?;
        for (ability, _) in stage.stage_affix_abilities.iter().chain(&buffs) {
            require_ability(idx, ability)?;
        }
        for wave in &stage.waves {
            if let Some(ability) = &wave.wave_ability {
                require_ability(idx, ability).map_err(|e| {
                    format!("stage {} wave {}: {e}", self.stage_id, wave.wave_index + 1)
                })?;
            }
        }
        for name in ["StageAbility_BattleCommonRule", "StageAbility_Elation"] {
            require_ability(idx, name)?;
        }
        let mut spec = BattleSetupSpec {
            stage_id: self.stage_id,
            initial_sp: self.initial_bp,
            extra_maze_buff_ids: plugin.into_iter().collect(),
            crit_mode: Some(CritMode::Sample),
            defer_opening_drain: true,
            ..Default::default()
        };
        let mut loadouts = Vec::new();
        let mut trained = Vec::new();
        let mut maze_skills = Vec::new();
        for avatar in &self.avatars {
            let (member, loadout) =
                avatar.compile(&mut loader.tables, idx, self.training.is_some())?;
            let levels = hsr_data::compute_effective_skill_levels(
                &mut loader.tables,
                avatar.id,
                avatar.rank,
                Some(&member.skill_levels),
                false,
            )
            .map_err(|e| e.to_string())?;
            let skills = loader
                .tables
                .skill_rows(false)
                .ok_or("missing AvatarSkillConfig")?;
            let mut maze = BTreeMap::new();
            for (&id, &level) in &levels {
                let skill = skills
                    .get(&(id, level))
                    .ok_or_else(|| format!("AvatarSkillConfig: {id} level {level}"))?;
                if let Some(kind @ ("Maze" | "MazeNormal")) = skill["AttackType"].as_str() {
                    if maze.insert(kind.to_owned(), id).is_some() {
                        return Err(format!("ambiguous {kind} for {}", avatar.id));
                    }
                }
            }
            maze_skills.push(maze);
            trained.push(levels);
            spec.team.push(member);
            loadouts.push(loadout);
        }
        let mut technique_ids = Vec::new();
        let mut attack_id = None;
        if let Some(pre) = &self.pre_battle {
            let marker = "StageAbility_MazeCommon_EnterBattle_MarkTeamLeader";
            idx.get_global_modifier(marker)
                .ok_or_else(|| format!("missing team leader modifier {marker}"))?;
            let mut used = BTreeSet::new();
            for &slot in &pre.technique_order {
                let user = spec
                    .team
                    .get(slot)
                    .ok_or_else(|| format!("invalid technique slot {slot}"))?;
                if !used.insert(slot) {
                    return Err(format!("duplicate technique slot {slot}"));
                }
                technique_ids.push(
                    *maze_skills[slot]
                        .get("Maze")
                        .ok_or_else(|| format!("slot {slot}: missing Maze"))?,
                );
                spec.technique_users.push(user.name.clone());
            }
            let slot = pre.attacker_slot;
            let attacker = spec
                .team
                .get(slot)
                .ok_or_else(|| format!("invalid attacker slot {slot}"))?;
            let id = *maze_skills[slot]
                .get("MazeNormal")
                .ok_or_else(|| format!("slot {slot}: missing MazeNormal"))?;
            let level = trained[slot][&id];
            let skill = loader
                .tables
                .skill_rows(false)
                .and_then(|skills| skills.get(&(id, level)))
                .ok_or_else(|| format!("MazeNormal: missing {id} level {level}"))?;
            let element = skill["StanceDamageType"]
                .as_str()
                .ok_or("MazeNormal: missing StanceDamageType")?;
            let stance = skill["ShowStanceList"][0]["Value"]
                .as_f64()
                .ok_or("MazeNormal: missing ShowStanceList")?;
            require_ability(
                idx,
                &format!("StageAbility_MazeCommon_EnterBattle_{element}"),
            )?;
            spec.team_leader = Some(attacker.name.clone());
            spec.entry_element = Some(hsr_data::normalize_element(element).to_owned());
            spec.entry_toughness = Some(stance);
            attack_id = Some(id);
        }
        let (mut sim, opening) = prepare_battle(
            loader,
            &spec,
            Some(AxisSetup {
                stage,
                moc_countdown,
                loadouts: &loadouts,
                avatars: &self.avatars,
                setup_only,
            }),
        )?;
        sim.set_manual_assist_ultra(self.manual_assist_ultra)?;
        Ok(PreparedBattle {
            config: self,
            index: loader
                .ability_index
                .clone()
                .ok_or("missing ability index")?,
            sim: Box::new(sim),
            setup: Arc::new(ResolvedSetup {
                opening,
                spec,
                judge,
                expected_limit,
                environment_buff_id,
                light_cone_skill_active: loadouts
                    .iter()
                    .map(|l| l.light_cone_skill_active)
                    .collect(),
                trained,
                technique_ids,
                attack_id,
            }),
        })
    }
}

#[derive(Clone)]
pub(super) struct PendingEntry {
    setup: Arc<ResolvedSetup>,
    pub tail: EntryContinuation,
}

impl PendingEntry {
    pub fn advance(&mut self, sim: &mut TurnSimulator, index: &AbilityIndex) -> Result<(), String> {
        let entry = BattleEntry {
            opening: &self.setup.opening,
            spec: &self.setup.spec,
            index,
            setup_only: None,
        };
        run_entry(&entry, sim, &mut self.tail)?;
        if self.tail.ability.is_none() {
            self.setup.validate_entry(sim)?;
        }
        Ok(())
    }
}

impl ResolvedSetup {
    fn validate_entry(&self, sim: &TurnSimulator) -> Result<(), String> {
        let (judge, expected_limit) = (&self.judge, self.expected_limit);
        if let Some(gap) = sim.world.first_task_error() {
            return Err(gap.to_owned());
        }
        if let Some(gap) = sim.world.random_error() {
            return Err(gap);
        }
        if sim.world.challenge_turn_limit != expected_limit
            || judge
                .countdown_actor()
                .is_some_and(|actor| !sim.world.get_entity(actor).is_some_and(|e| e.is_countdown))
        {
            return Err(format!(
                "stage {}: expected countdown {:?}, limit {:?}, got {:?}",
                self.opening.stage.stage_id,
                judge.countdown_actor(),
                expected_limit,
                sim.world.challenge_turn_limit
            ));
        }
        Ok(())
    }
}

impl PreparedBattle<'_> {
    /// Static wave and environment descriptions, before any entry RNG.
    pub fn stage(&self) -> &CompiledStageSpec {
        &self.setup.opening.stage
    }

    pub fn environment_buff_id(&self) -> Option<i64> {
        self.setup.environment_buff_id
    }

    pub(super) fn checkpoint_bundle(&self) -> &Arc<crate::vm::ir::CompiledAbilityBundle> {
        &self.sim.world.bundle
    }

    pub(super) fn checkpoint_judge(&self) -> Arc<ModeJudge> {
        Arc::new(self.setup.judge.clone())
    }

    pub(super) fn checkpoint_entry(&self, tail: EntryContinuation) -> Box<PendingEntry> {
        Box::new(PendingEntry { setup: self.setup.clone(), tail })
    }

    /// Enter battle from an untouched world, using this run's seed from the first callback.
    pub fn build_with_judge(&self, seed: u64) -> Result<(TurnSimulator, ModeJudge), String> {
        self.clone().start(seed).map(|(sim, judge, _)| (sim, judge))
    }

    fn start(self, seed: u64) -> Result<(TurnSimulator, ModeJudge, BuildSummary), String> {
        self.start_with_sources(seed, None, EntryControls::default())
    }

    pub(super) fn build_controlled(
        self,
        seed: u64,
        controls: EntryControls,
    ) -> Result<(TurnSimulator, ModeJudge), String> {
        self.start_with_sources(seed, None, controls)
            .map(|(sim, judge, _)| (sim, judge))
    }

    fn seed_entry(&mut self, seed: u64, controls: EntryControls) -> Result<(), String> {
        debug_assert_eq!(self.sim.world.random_cursor(), 0);
        self.sim.world.set_free_run_rng_seed(Some(seed));
        if controls.expected_crit {
            self.sim.world.expect_ordinary_crits()?;
        }
        if controls.round_robin_all {
            self.sim.world.round_robin_all_bounces(true)?;
        }
        Ok(())
    }

    pub(super) fn before_entry(
        mut self,
        seed: u64,
        controls: EntryControls,
    ) -> Result<(TurnSimulator, ModeJudge, Box<PendingEntry>), String> {
        self.seed_entry(seed, controls)?;
        let pending = PendingEntry { setup: self.setup, tail: EntryContinuation::default() };
        Ok((*self.sim, pending.setup.judge.clone(), Box::new(pending)))
    }

    fn start_with_sources(
        mut self,
        seed: u64,
        setup_only: Option<&AbilityIndex>,
        controls: EntryControls,
    ) -> Result<(TurnSimulator, ModeJudge, BuildSummary), String> {
        self.seed_entry(seed, controls)?;
        let config = self.config;
        let setup = &self.setup;
        let judge = &setup.judge;
        let stage = &setup.opening.stage;
        let first = &stage.waves[0];
        let sim = enter_battle(
            *self.sim,
            &setup.opening,
            &setup.spec,
            &self.index,
            setup_only,
            None::<fn(&mut TurnSimulator)>,
        )?;
        setup.validate_entry(&sim)?;
        let mut members = Vec::new();
        for (slot, ((mut levels, avatar), member)) in setup
            .trained
            .iter()
            .cloned()
            .zip(&config.avatars)
            .zip(&setup.spec.team)
            .enumerate()
        {
            let name = &member.name;
            let e = sim
                .world
                .get_entity(name)
                .ok_or_else(|| format!("missing avatar {name}"))?;
            let skills = sim
                .skill_sets
                .get(name)
                .ok_or_else(|| format!("missing skills for {name}"))?;
            for ((owner, key), (level, _)) in sim.world.avatar_skill_level_dynamics.iter() {
                if owner == name {
                    if let Some(&id) = skills.skill_ids_by_key.get(key) {
                        levels.insert(i64::from(id), *level);
                    }
                }
            }
            let stat = |ty| sim.world.calculate_entity_stat_ref(name, ty, false, None);
            members.push(MemberSummary {
                id: avatar.id,
                level: avatar.level,
                rank: avatar.rank,
                promotion: member.promotion.ok_or("unresolved avatar promotion")?,
                light_cone_promotion: member
                    .light_cone_promotion
                    .ok_or("unresolved light cone promotion")?,
                apply_trace_stat_bonuses: avatar.apply_trace_stat_bonuses,
                relic_items: avatar.relics.clone(),
                light_cone_id: avatar.light_cone_id,
                light_cone_instance_id: avatar.light_cone_instance_id.clone(),
                light_cone_level: avatar.light_cone_level,
                light_cone_rank: avatar.light_cone_rank,
                light_cone_skill_active: setup.light_cone_skill_active[slot],
                relics: avatar.relics.len(),
                sub_affixes: avatar.relics.iter().map(|r| r.subs.len()).sum(),
                relic_sets: member.relic_sets.clone(),
                skill_tree: member
                    .skill_tree
                    .iter()
                    .map(|(&id, &level)| (id, level))
                    .collect(),
                skill_levels: levels.into_iter().collect(),
                special_pool: e.uses_special_sp,
                hp: e.current_hp,
                max_hp: stat(StatType::MaxHpPercent),
                initial_energy: if e.uses_special_sp {
                    0.0
                } else {
                    e.max_energy * avatar.initial_energy_ratio
                },
                energy: e.energy,
                max_energy: e.max_energy,
                extra_special_sp: e.extra_special_sp,
                base_speed: e.base_white_speed,
                speed: stat(StatType::Speed),
                crit_rate: stat(StatType::CritRate),
                elation: stat(StatType::Elation),
            });
        }
        let summary = BuildSummary {
            stage_id: stage.stage_id,
            level: stage.level,
            monster_ids: first.monster_ids.clone(),
            elite_group: first.elite_group,
            battle_event_ids: sim
                .world
                .entities
                .iter()
                .filter(|e| e.is_battle_event)
                .map(|e| i64::from(e.avatar_id))
                .collect(),
            environment_buff_id: setup.environment_buff_id,
            challenge_turn_limit: sim.world.challenge_turn_limit,
            active_knight_stars: judge.active_knight_stars(),
            history_gap: judge.history_gap().map(str::to_owned),
            endgame: config.endgame.clone(),
            training: config.training,
            technique_ids: setup.technique_ids.clone(),
            attack_id: setup.attack_id,
            initial_bp: config.initial_bp,
            bp: sim.world.sp.current_sp,
            max_bp: sim.world.sp.max_sp,
            max_turns: config.max_turns,
            elation_damage: config.elation_damage,
            elation_points: sim.world.elation_points,
            members,
        };
        Ok((sim, judge.clone(), summary))
    }
}

#[cfg(test)]
mod checkpoint_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::simulator::strict::{Advance, Window};
    use crate::vm::random::{RandomKind, RandomSource};
    use serde_json::json;
    use std::path::PathBuf;

    const ORIGINAL: &str = include_str!("../../examples/axis480-peak-12-extreme.json");
    const TRAINED: &str = include_str!("../../examples/axis480-peak-12-extreme-max.json");

    fn input(text: &str) -> BattleInput {
        serde_json::from_str(text).unwrap()
    }

    fn loader() -> GameDataLoader {
        let root = std::env::var_os("HSR_AXIS_DATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480")
            });
        GameDataLoader::new(root)
    }

    #[test]
    fn battle_input_preserves_original_and_rejects_unknown_fields() {
        for text in [ORIGINAL, TRAINED] {
            let mut raw = json!(input(text));
            assert_eq!(
                raw,
                serde_json::from_str::<serde_json::Value>(text).unwrap()
            );
            raw["avatars"][0]["relics"][0]["subs"][0]["rate"] = json!(1);
            assert!(serde_json::from_value::<BattleInput>(raw).is_err());
        }
        assert_eq!(input(ORIGINAL).training, None);
        assert_eq!(input(ORIGINAL).pre_battle, None);
        assert_eq!(input(TRAINED).training, Some(Training::MaxAvailable));
        assert!(!input(TRAINED).manual_assist_ultra);
        let mut manual = input(TRAINED);
        manual.manual_assist_ultra = true;
        let encoded = json!(manual);
        assert_eq!(encoded["manualAssistUltra"], json!(true));
        assert_eq!(serde_json::from_value::<BattleInput>(encoded).unwrap(), manual);
        for invalid in [
            json!({"mode":"MEMORY_OF_CHAOS", "tierce":false}),
            json!({"mode":"APOCALYPTIC_SHADOW", "groupId":3024}),
            json!({"mode":"MEMORY_OF_CHAOS", "groupId":1038, "tierce":false, "tier":"king"}),
        ] {
            assert!(serde_json::from_value::<Endgame>(invalid).is_err());
        }
    }

    #[test]
    #[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
    fn battle_input_binds_knight_and_king_clocks_and_rejects_mismatches() {
        let mut loader = loader();
        let mut config = input(TRAINED);
        for (stage_id, tier, tags, plugin, actor) in [
            (
                30512011,
                Tier::Knight,
                vec![3033058],
                None,
                "BattleEvent_30502",
            ),
            (
                30512021,
                Tier::King,
                vec![3033093, 3033051],
                Some(3033096),
                "BattleEvent_30503",
            ),
        ] {
            config.stage_id = stage_id;
            config.endgame = Endgame::AnomalyArbitration(PeakOptions {
                tier,
                cycle_limit: 7,
                rage_window_cycles: 4,
                reset_cycle_gauge_on_wave_switch: false,
                tag_buff_ids: tags,
                selected_buff_id: plugin,
            });
            let (sim, judge) = config.build_with_judge(&mut loader, 71).unwrap();
            assert_eq!(judge.countdown_actor(), Some(actor));
            assert_eq!(sim.world.challenge_turn_limit, Some(7));
            assert_eq!(judge.check(&sim, 0, false), Ok(None));
            if tier == Tier::Knight {
                // A missing second-wave ability must fail before accepting the first command.
                loader
                    .tables
                    .infinite_waves
                    .as_mut()
                    .unwrap()
                    .get_mut(&305120112)
                    .unwrap()["Ability"] = json!("missing_wave_2");
                assert!(matches!(config.build(&mut loader, 71), Err(e)
                    if e.contains("30512011 wave 2") && e.contains("missing_wave_2")));
            }
        }
        config.stage_id = 30512022;
        assert!(matches!(config.build(&mut loader,71),Err(e) if e.contains("Peak rules")));
        config.stage_id = 420594;
        config.endgame = Endgame::MemoryOfChaos(ChallengeOptions {
            group_id: 3024,
            tierce: false,
            selected_buff_id: None,
        });
        assert!(matches!(config.build(&mut loader,71),Err(e) if e.contains("mode mismatch")));
        config.endgame = Endgame::ApocalypticShadow(ChallengeOptions {
            group_id: 3024,
            tierce: false,
            selected_buff_id: Some(3111092),
        });
        assert!(matches!(config.build(&mut loader,71),Err(e) if e.contains("selectedBuffId")));

        config.stage_id = 30128121;
        config.endgame = Endgame::MemoryOfChaos(ChallengeOptions {
            group_id: 1038,
            tierce: false,
            selected_buff_id: None,
        });
        let sim = config.build(&mut loader, 71).unwrap();
        let manta = sim
            .world
            .entities
            .iter()
            .find(|e| e.monster_id == 4053010)
            .unwrap();
        // HardLevelGroup[3,95]: EHR .36; resistance .10 plus template .20.
        assert_eq!(
            sim.world
                .calculate_entity_stat_ref(&manta.name, StatType::Ehr, false, None),
            0.36
        );
        assert!((manta.base_effect_res - 0.30).abs() < 1e-8);
    }

    #[test]
    #[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
    fn battle_input_reports_missing_bootstrap_bindings_as_setup_gaps() {
        use crate::axis::session::Session;
        let mut loader = loader();
        let config = input(TRAINED);
        load_challenge_stage(&mut loader, config.stage_id).unwrap();
        assert!(!loader.ability_index.as_ref().unwrap().loaded_from_cache);
        for (symbol, owner) in [
            ("Avatar_Pearl_00_PassiveSkill01", "UID_1503"),
            (
                "BattleEventAbility_ChallengePeakBattle_CountDown",
                "BattleEvent 30504",
            ),
            (
                "StageAbility_MazeCommon_EnterBattle_MarkTeamLeader",
                "team leader",
            ),
        ] {
            let index = std::sync::Arc::get_mut(loader.ability_index.as_mut().unwrap()).unwrap();
            let modifier = index.global_modifiers.contains_key(symbol);
            let removed = if modifier {
                &mut index.global_modifiers
            } else {
                &mut index.abilities
            }
            .remove(symbol)
            .unwrap();
            let gap = Session::new(&config, &mut loader, 71)
                .err()
                .expect("missing binding");
            assert_eq!(gap.source, "BattleInput::build_with_judge");
            assert!(
                gap.prefix.is_empty() && gap.detail.contains(symbol) && gap.detail.contains(owner),
                "{}",
                gap.detail
            );
            assert!(gap.data_sources.contains_key(symbol));
            let index = std::sync::Arc::get_mut(loader.ability_index.as_mut().unwrap()).unwrap();
            if modifier {
                &mut index.global_modifiers
            } else {
                &mut index.abilities
            }
            .insert(symbol.into(), removed);
        }
    }

    #[test]
    #[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
    fn battle_input_applies_native_opening_before_the_first_menu() {
        let mut loader = loader();
        let config = input(TRAINED);
        let (mut sim, setup) = config.build_with_summary(&mut loader, 71).unwrap();
        sim.world.require_natural_rng().unwrap();
        assert_eq!(
            (setup.stage_id, setup.level, setup.elite_group),
            (30512022, 120, 169)
        );
        assert_eq!(setup.monster_ids, [503501202]);
        for (id, effect_res) in [(503501202, 0.5), (503202201, 0.3), (503203201, 0.3)] {
            let enemy = sim
                .world
                .entities
                .iter()
                .find(|e| e.monster_id == id)
                .unwrap();
            // MonsterConfig.DebuffResist is independent of template + level EffectRes.
            assert_eq!(enemy.debuff_resist["STAT_CTRL"], 1.0);
            assert_eq!(enemy.base_effect_hit_rate, 0.5); // HardLevelGroup[3,120].StatusProbability
            assert!((enemy.base_effect_res - effect_res).abs() < 1e-8);
        }
        assert_eq!(setup.battle_event_ids, [11506, 70002, 30504]);
        for id in [20042, 20053] {
            assert!(sim.world.battle_event_blueprints[&id].is_player_controlled);
        }
        assert!(
            !sim.world
                .get_entity("BattleEvent_70002")
                .unwrap()
                .is_player_controlled
        );
        assert_eq!(sim.world.challenge_turn_limit, Some(3));
        assert_eq!(setup.challenge_turn_limit, Some(3));
        assert_eq!(setup.environment_buff_id, None);
        assert_eq!(setup.active_knight_stars, None);
        assert_eq!(
            setup.history_gap.as_deref(),
            Some("missing active knights; equipment occupancy unverified")
        );
        assert_eq!((setup.initial_bp, setup.bp, setup.max_bp), (3, 5, 8));
        assert_eq!(setup.technique_ids, [150107, 151107, 150307, 150607]);
        assert_eq!(setup.attack_id, Some(150606));
        assert_eq!(setup.members[2].base_speed, 106.0);
        assert_eq!(setup.members[2].skill_levels[&151131], 1);
        assert_eq!(
            setup.members.iter().map(|m| m.id).collect::<Vec<_>>(),
            [1506, 1501, 1511, 1503]
        );
        for (member, avatar) in setup.members.iter().zip(&config.avatars) {
            assert_eq!(
                (
                    member.rank,
                    member.light_cone_rank,
                    member.relics,
                    member.sub_affixes
                ),
                (2, 1, 6, 24)
            );
            assert_eq!((member.promotion, member.light_cone_promotion), (6, 6));
            assert!(member.apply_trace_stat_bonuses);
            assert!(member.light_cone_skill_active);
            assert_eq!(member.light_cone_instance_id, None);
            assert_eq!(member.relic_items, avatar.relics);
            assert_eq!(member.skill_levels[&(member.id * 100 + 20)], 10);
            assert_eq!(member.skill_levels[&(member.id * 100 + 29)], 2);
            // MazeBuff 3033094: EnhancedAbility_0030_02 removes 70% of MaxHP on wave 1.
            assert!((member.hp - member.max_hp * 0.3).abs() < 1e-8, "{member:?}");
            assert_eq!(
                sim.world
                    .get_entity(&format!("UID_{}", member.id))
                    .unwrap()
                    .negative_hp,
                0.0
            );
        }
        assert!(sim.world.modifier_engine.has_modifier(
            "UID_1506",
            "MAvatar_Pearl_00_Skill03_Target",
            Some("UID_1503")
        ));
        let gear = sim
            .world
            .modifier_engine
            .by_uid
            .values()
            .find(|m| m.name == "MEquip_23055_Main")
            .unwrap();
        for (hash, value) in [
            (1450356391, 10.0),
            (-147984910, 3.0),
            (-1480010893, 0.22),
            (-1046986217, 0.1),
        ] {
            assert_eq!(gear.dynamic_values[&hash], value);
        }
        let stat = |ty| {
            sim.world
                .calculate_entity_stat_ref("UID_1503", ty, false, None)
        };
        let heal = stat(StatType::Def) * 0.1 * (1.0 + stat(StatType::OutgoingHealing));
        assert!(heal > 0.0);
        let Advance::Decision(d) = sim.advance_strict(config.max_turns).unwrap() else {
            panic!("expected opening menu")
        };
        assert_eq!(
            (
                d.anchor.actor.as_str(),
                d.anchor.window,
                sim.world.current_av
            ),
            ("UID_1501", Window::Insert, 0.0)
        );
        for member in &setup.members {
            let e = sim.world.get_entity(&format!("UID_{}", member.id)).unwrap();
            assert!(
                (e.current_hp - member.hp - heal).abs() < 1e-8,
                "{}: {} => {}, heal {heal}",
                member.id,
                member.hp,
                e.current_hp
            );
            println!(
                "{} hp {}/{} => {}, heal {heal}",
                member.id, member.hp, member.max_hp, e.current_hp
            );
        }
        assert!((sim.world.get_entity("UID_1503").unwrap().energy - 106.221970075).abs() < 1e-8);
        let events = sim.world.random_events();
        assert_eq!(events[0].id.kind, RandomKind::Bounce);
        assert_eq!(events[0].id.actor, "UID_1501");
        assert!(events.iter().all(|e| e.source == RandomSource::Natural));
        assert_eq!(events[0].candidates.len(), 3);
        assert!(events[0]
            .candidates
            .iter()
            .all(|c| c.probability == 1.0 / 3.0));
    }

    #[test]
    #[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
    fn prepared_restarts_use_fresh_rng_and_their_own_table_snapshot() {
        let mut loader = loader();
        let config = input(TRAINED);
        let prepared = config.prepare(&mut loader).unwrap();
        let mut first_draws = Vec::new();
        for seed in [71, 99] {
            let (mut original, summary) = config.build_with_summary(&mut loader, seed).unwrap();
            let (mut run, _, actual) = prepared.clone().start(seed).unwrap();
            assert_eq!(actual, summary);
            assert_eq!(run.world.free_run_rng_seed, Some(seed));
            run.world.require_natural_rng().unwrap();
            original.world.require_natural_rng().unwrap();
            assert_eq!(
                run.advance_strict(config.max_turns),
                original.advance_strict(config.max_turns)
            );
            let draws = run.world.random_events();
            assert!(!draws.is_empty());
            assert_eq!(draws, original.world.random_events());
            first_draws.push(draws);
        }
        assert_ne!(first_draws[0], first_draws[1]);
        loader
            .tables
            .avatar_promotions
            .as_mut()
            .unwrap()
            .remove(&(1506, 6));
        assert!(
            matches!(config.prepare(&mut loader), Err(e) if e.contains("missing 1506 promotion 6"))
        );
        let (mut run, _) = prepared.build_with_judge(71).unwrap();
        run.advance_strict(config.max_turns).unwrap();
        assert_eq!(run.world.random_events(), first_draws[0]);
        assert_eq!(prepared.sim.world.free_run_rng_seed, None);
        assert_eq!(prepared.sim.world.random_cursor(), 0);
        assert_eq!(prepared.sim.world.task_count, 0);
        assert!(!prepared.sim.battle_started);
    }

    #[test]
    #[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
    fn battle_input_batch_rebuilds_do_not_share_gear_or_rejected_rows() {
        let mut loader = loader();
        let original = input(TRAINED);
        let mut swapped = original.clone();
        swapped.avatars[0].light_cone_id = 20000;
        swapped.avatars[0].light_cone_instance_id = Some("inventory/cone-1".into());
        let mut invalid = swapped.clone();
        invalid.avatars[0].relics[0].subs[0].steps = 99;
        let rows = [&original, &swapped, &invalid, &original].map(|config| {
            let (mut sim, setup) = config.build_with_summary(&mut loader, 71)?;
            sim.world.require_natural_rng()?;
            let hp = sim.world.get_entity("UID_1506").unwrap().base_white_hp;
            let has = |name| {
                sim.world
                    .modifier_engine
                    .has_modifier("UID_1506", name, None)
            };
            assert_eq!(
                has("MEquip_23057_Main"),
                setup.members[0].light_cone_skill_active
            );
            assert!(!has("MEquip_20000_Main"));
            let menu = sim.advance_strict(config.max_turns)?;
            Ok::<_, String>((setup, hp, menu, sim.world.random_events()))
        });
        assert_eq!(rows[0], rows[3]);
        assert!(matches!(&rows[2], Err(reason) if reason.contains("affix")));
        let (original, old_hp, menu, _) = rows[0].as_ref().unwrap();
        let (changed, new_hp, next, _) = rows[1].as_ref().unwrap();
        assert!(original.members[0].light_cone_skill_active);
        assert!(!changed.members[0].light_cone_skill_active);
        assert_eq!(
            changed.members[0].light_cone_instance_id.as_deref(),
            Some("inventory/cone-1")
        );
        // EquipmentPromotionConfig, Promotion 6: both base and growth survive the path mismatch.
        let delta = (538.56 - 391.68) + (7.92 - 5.76) * 79.0;
        assert!((old_hp - new_hp - delta).abs() < 1e-8);
        assert_eq!(menu, next);
    }

    #[test]
    #[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
    fn sparxie_480_minor_streak_is_initialized_once_and_guarantee_needs_stock() {
        use crate::priority_table::ActionKind;
        use crate::simulator::strict::Command;
        let mut loader = loader();
        let input = input(TRAINED);
        let mut sim = input.build(&mut loader, 71).unwrap();
        let pool = |s: &TurnSimulator| {
            [1534702343, -361545546, -473346646]
                .map(|key| s.world.entity_dynamics.get_str("UID_1501", key).unwrap())
        };
        let cast = |s: &mut TurnSimulator| {
            let Advance::Decision(d) = s.advance_strict(input.max_turns).unwrap() else {
                panic!("expected skill menu")
            };
            let skill = d.legal.iter().find(|c| matches!(c,Command::Cast { actor,kind: ActionKind::Skill,targets,.. } if actor=="UID_1501" && targets==&["Monster_503501202"])).unwrap_or_else(|| panic!("{d:?}"));
            assert!(s.submit_strict(&d.anchor, skill).unwrap().completed);
            println!(
                "{} {:?} pool/streak {:?} cursor {}",
                d.anchor.action,
                d.anchor.window,
                pool(s),
                s.world.random_cursor()
            );
        };
        assert_eq!(pool(&sim), [3., 25., 4.]);
        assert!(matches!(
            sim.advance_strict(input.max_turns),
            Ok(Advance::Decision(_))
        ));
        let mut empty = sim.clone();
        let cursor = sim.world.random_cursor();
        sim.world.set_random_script(vec![0.99, 0.99]).unwrap();
        for expected in [[3., 24., 5.], [3., 23., 6.], [2., 23., 0.]] {
            cast(&mut sim);
            assert_eq!(pool(&sim), expected);
        }
        assert_eq!(sim.world.random_cursor(), cursor + 2);
        sim.world.finish_random_controls().unwrap();

        empty.world.set_random_script(vec![0.0; 3]).unwrap();
        for _ in 0..3 {
            cast(&mut empty);
        }
        assert_eq!(pool(&empty), [0., 25., 0.]);
        for _ in 0..7 {
            cast(&mut empty);
        }
        assert_eq!(pool(&empty), [0., 18., 7.]);
        assert_eq!(empty.world.random_cursor(), cursor + 3);
        empty.world.finish_random_controls().unwrap();
    }

    #[test]
    #[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
    fn battle_input_no_training_or_technique_synthesis_and_bad_roll_rejected() {
        let mut loader = loader();
        let mut original = input(ORIGINAL);
        let (_, setup) = original.build_with_summary(&mut loader, 99).unwrap();
        assert!(setup.technique_ids.is_empty());
        assert!(setup.attack_id.is_none());
        for member in setup.members {
            assert_eq!(member.skill_levels[&(member.id * 100 + 20)], 1);
        }
        original.avatars[0].relics[0].subs[0].steps = 99;
        assert!(matches!(original.build(&mut loader,99),Err(e) if e.contains("affix")));
    }
}
