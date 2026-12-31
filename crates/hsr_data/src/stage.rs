//! Stage, Wave, Monster, BattleEvent, Invasion, and Enemy AI compilation.

use crate::ability_index::AbilityIndex;
use crate::excel::{
    dotnet_hash, normalize_element, snap_rational_base, unwrap_excel_f64, unwrap_excel_i64,
    ExcelTables,
};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::{json, Map, Value};
use std::collections::VecDeque;
use std::io;
use std::path::Path;

const ALL_DAMAGE_TYPES: &[&str] = &[
    "Physical",
    "Fire",
    "Ice",
    "Lightning",
    "Wind",
    "Quantum",
    "Imaginary",
];

#[derive(Debug, Clone)]
pub struct HardLevelCurveSpec {
    pub hard_level_group: i64,
    pub level: i64,
    pub hp_ratio: f64,
    pub atk_ratio: f64,
    pub def_ratio: f64,
    pub speed_ratio: f64,
    pub stance_ratio: f64,
    pub status_probability: f64,
    pub status_resistance: f64,
}

#[derive(Debug, Clone)]
pub struct EliteGroupSpec {
    pub elite_group: i64,
    pub hp_ratio: f64,
    pub atk_ratio: f64,
    pub def_ratio: f64,
    pub speed_ratio: f64,
    pub stance_ratio: f64,
}

impl Default for EliteGroupSpec {
    fn default() -> Self {
        Self {
            elite_group: 0,
            hp_ratio: 1.0,
            atk_ratio: 1.0,
            def_ratio: 1.0,
            speed_ratio: 1.0,
            stance_ratio: 1.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompiledMonsterSkillSpec {
    pub skill_id: i64,
    pub trigger_key: String,
    pub damage_type: Option<String>,
    pub attack_type: Option<String>,
    pub sp_hit_base: f64,
    pub base_params: Vec<f64>,
    pub effective_params: Vec<f64>,
    pub is_passive: bool,
    pub is_blast: bool,
    pub is_aoe: bool,
    pub hit_count: usize,
    pub delay_ratio: f64,
    pub target_type: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CompiledMonsterPhaseSpec {
    pub phase_num: i64,
    pub max_hp_multiplier: f64,
    pub max_hp: f64,
    pub raw_max_hp: f64,
    pub stance_multiplier: f64,
    pub max_toughness: f64,
}

#[derive(Debug, Clone)]
pub struct CompiledBattleEventSpec {
    pub battle_event_id: i64,
    pub name: String,
    pub team: String,
    pub event_sub_type: String,
    pub ability_list: Vec<String>,
    pub override_properties: FxHashMap<String, f64>,
    pub base_speed: f64,
    pub hard_level_scaling: bool,
    pub effective_speed: f64,
    pub param_list: Vec<f64>,
}

#[derive(Debug, Clone)]
pub struct CompiledMonsterSpec {
    pub monster_id: i64,
    pub monster_template_id: i64,
    pub name: String,
    pub rank: String,
    pub level: i64,
    pub hard_level_group: i64,
    pub elite_group: i64,
    pub initial_delay_ratio: f64,
    pub initial_distance: f64,
    pub stance_count: i64,
    pub hp: f64,
    pub raw_hp: f64,
    pub atk: f64,
    pub def_: f64,
    pub speed: f64,
    pub toughness: f64,
    pub status_probability: f64,
    pub status_resistance: f64,
    pub weaknesses: Vec<String>,
    pub damage_res: FxHashMap<String, f64>,
    pub debuff_resist: FxHashMap<String, f64>,
    pub max_phase: usize,
    pub phases: Vec<CompiledMonsterPhaseSpec>,
    pub skills: FxHashMap<i64, CompiledMonsterSkillSpec>,
    pub skills_by_key: FxHashMap<String, CompiledMonsterSkillSpec>,
    pub summon_ids: Vec<i64>,
    pub custom_values: FxHashMap<String, Value>,
    pub json_config_path: String,
    pub ai_path: String,
    pub ability_list: Vec<String>,
    pub battle_events: Vec<CompiledBattleEventSpec>,
    pub custom_value_tags: Vec<String>,
    pub override_ai_skill_sequence: Vec<i32>,
}

#[derive(Debug, Clone)]
pub struct CompiledWaveSpec {
    pub wave_index: usize,
    pub monster_ids: Vec<i64>,
    pub monsters: Vec<CompiledMonsterSpec>,
    pub elite_group: i64,
    pub infinite_wave_id: Option<i64>,
    pub max_monster_count: Option<i64>,
    pub max_teammate_count: Option<i64>,
    pub wave_ability: Option<String>,
    pub wave_ability_params: Vec<f64>,
    pub clear_previous_ability: bool,
    pub summon_monsters: FxHashMap<i64, CompiledMonsterSpec>,
}

#[derive(Debug, Clone)]
pub struct CompiledStageSpec {
    pub stage_id: i64,
    pub stage_type: String,
    pub level: i64,
    pub hard_level_group: i64,
    pub default_elite_group: i64,
    pub hard_level_curve: HardLevelCurveSpec,
    pub is_elite_battle: bool,
    pub stage_infinite_group_id: Option<i64>,
    pub stage_config_data: FxHashMap<String, String>,
    pub waves: Vec<CompiledWaveSpec>,
    pub battle_events: Vec<CompiledBattleEventSpec>,
    pub summon_monsters: FxHashMap<i64, CompiledMonsterSpec>,
    pub monster_random_pools: std::collections::BTreeMap<i64, Value>,
    pub stage_affix_abilities: Vec<(String, Vec<f64>)>,
    pub challenge_mode: String,
    pub has_cycle_aha_extra_turn: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeakTier {
    Knight,
    King,
    Extreme,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChallengeCondition {
    TurnsAtMost,
    DeathsAtMost,
    RoundsLeftAtLeast,
    TotalScoreAtLeast,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChallengeTarget {
    pub id: i64,
    pub condition: ChallengeCondition,
    pub threshold: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct PeakRules {
    pub stage_id: i64,
    pub group_id: i64,
    pub level_id: i64,
    pub knight_ids: Vec<i64>,
    pub knight_stages: Vec<i64>,
    pub knight_cycle_limit: u32,
    pub knight_targets: Vec<ChallengeTarget>,
    pub tier: PeakTier,
    pub battle_event_id: i64,
    pub cycle_limit: u32,
    pub rage_window_cycles: u32,
    pub reset_cycle_gauge_on_wave_switch: bool,
    pub tag_buff_ids: Vec<i64>,
    pub selectable_buff_ids: Vec<i64>,
    pub targets: Vec<ChallengeTarget>,
    pub wave_count: usize,
    /// (monster ID, phase count) for each required appearance, not its summoned parts.
    pub final_wave: Vec<(i64, usize)>,
}

impl PeakRules {
    pub fn validate_selection(&self, selected: Option<i64>) -> Result<(), String> {
        match (self.tier, selected) {
            (PeakTier::Knight, None) => Ok(()),
            (PeakTier::King | PeakTier::Extreme, Some(id))
                if self.selectable_buff_ids.contains(&id) =>
            {
                Ok(())
            }
            _ => Err(format!(
                "stage {}: invalid selectedBuffId {selected:?}, options {:?}",
                self.stage_id, self.selectable_buff_ids
            )),
        }
    }
}

fn invalid_rule(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn challenge_row<'a>(
    tables: &'a mut ExcelTables,
    file: &str,
    key: &str,
    id: i64,
) -> io::Result<&'a Value> {
    let rows = tables
        .read_excel_rows(file)
        .map_err(|e| invalid_rule(format!("{file}: {e}")))?;
    let mut matched = rows.iter().filter(|row| row[key].as_i64() == Some(id));
    let row = matched
        .next()
        .ok_or_else(|| invalid_rule(format!("{file}: missing {key} {id}")))?;
    if matched.next().is_some() {
        return Err(invalid_rule(format!("{file}: duplicate {key} {id}")));
    }
    Ok(row)
}

fn rule_id(row: &Value, key: &str) -> io::Result<i64> {
    row[key]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| invalid_rule(format!("missing or invalid {key}")))
}

fn rule_ids(row: &Value, key: &str) -> io::Result<Vec<i64>> {
    let Some(list) = row[key].as_array().filter(|list| !list.is_empty()) else {
        return Err(invalid_rule(format!("missing or empty {key}")));
    };
    let mut ids = Vec::with_capacity(list.len());
    for value in list {
        let Some(id) = value.as_i64().filter(|id| *id > 0 && !ids.contains(id)) else {
            return Err(invalid_rule(format!("invalid or duplicate ID in {key}")));
        };
        ids.push(id);
    }
    Ok(ids)
}

fn rule_count(value: &Value, key: &str) -> io::Result<u32> {
    value
        .as_u64()
        .and_then(|n| n.try_into().ok())
        .ok_or_else(|| invalid_rule(format!("missing or invalid {key}")))
}

fn has_event(row: &Value, key: &str, stage_id: i64) -> bool {
    row[key]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|id| id.as_i64() == Some(stage_id)))
}

fn peak_target(tables: &mut ExcelTables, id: i64) -> io::Result<ChallengeTarget> {
    let row = challenge_row(tables, "BattleTargetConfig.json", "ID", id)?;
    if row["Type"] != "ChallengeTarget" || row["ParamType"] != "LessEqual" || row["IconNum"] != 1 {
        return Err(invalid_rule(format!("unsupported BattleTargetConfig {id}")));
    }
    let (condition, threshold) = match row["AbilityName"].as_str() {
        Some(name) if name.starts_with("BattleTarget_TurnLimit_PeakBattle_") => {
            let limit = rule_count(&row["TargetParam"], "TargetParam")?;
            let name = name.to_owned();
            let graph = tables.read_rel_json(
                "Config/ConfigAbility/BattleEventAbility_ChallengePeakBattle.json",
            )?;
            let ability = graph["AbilityList"]
                .as_array()
                .and_then(|list| list.iter().find(|ab| ab["Name"] == name))
                .ok_or_else(|| invalid_rule(format!("missing Peak target ability {name}")))?;
            let callbacks = &ability["Modifiers"][format!("Modifier_{name}")]["_CallbackList"];
            let binding = &callbacks[0]["CallbackConfig"][0];
            let task = &callbacks[1]["CallbackConfig"][0];
            let predicate = &task["Predicate"]["PredicateList"][0];
            let write = &task["SuccessTaskList"][0];
            if callbacks[0]["Event"] != "OnCreate"
                || binding["AbilityName"] != name
                || binding["BattleTargetIDKey"] != "_BattleTargetKey"
                || callbacks[1]["Event"] != "OnListenTurnEnd"
                || predicate["$type"] != "RPG.GameCore.ByIsBattleEventEntity"
                || predicate["TargetType"]["Alias"] != "CurrentTurnOwnerEntity"
                || predicate["ExpectSubType"] != "BattleVersusBarWarningEvent"
                || write["$type"] != "RPG.GameCore.SetBattleTargetProgress"
                || write["BattleTargetID"]["PostfixExpr"]["DynamicHashes"]
                    != json!([dotnet_hash("_BattleTargetKey")])
                || write["ModifyValue"]["FixedValue"]["Value"] != 1
            {
                return Err(invalid_rule(format!("unsupported Peak turn target {id}")));
            }
            (ChallengeCondition::TurnsAtMost, limit)
        }
        // TextMapCHS 2308537234688475763: no character incapacitated (zero is omitted).
        Some("BattleTarget_DeathCount") if row["TargetName"]["Hash"] == 2308537234688475763_u64 => {
            (ChallengeCondition::DeathsAtMost, 0)
        }
        _ => {
            return Err(invalid_rule(format!(
                "unsupported BattleTargetConfig ability {id}"
            )))
        }
    };
    Ok(ChallengeTarget {
        id,
        condition,
        threshold: Some(threshold),
    })
}

/// Resolve the actual stage binding. Normal and extreme kings may use the same monster ID.
pub fn load_peak_rules(
    tables: &mut ExcelTables,
    stage: &CompiledStageSpec,
) -> io::Result<PeakRules> {
    let stage_id = stage.stage_id;
    let err = |key: &str| {
        invalid_rule(format!(
            "Peak stage {stage_id}: missing or inconsistent {key}"
        ))
    };
    let normal = tables
        .read_excel_rows("ChallengePeakConfig.json")?
        .iter()
        .find(|row| has_event(row, "EventIDList", stage_id))
        .cloned();
    let hard = tables
        .read_excel_rows("ChallengePeakBossConfig.json")?
        .iter()
        .find(|row| has_event(row, "HardEventIDList", stage_id))
        .cloned();
    let (level, extreme) = match (normal, hard) {
        (Some(row), None) => (row, false),
        (None, Some(row)) => (row, true),
        _ => {
            return Err(err(
                "ChallengePeakConfig/ChallengePeakBossConfig stage binding",
            ))
        }
    };
    let level_id = rule_id(&level, "ID")?;
    let group = tables
        .read_excel_rows("ChallengePeakGroupConfig.json")?
        .iter()
        .find(|row| row["BossLevelID"] == level_id || has_event(row, "PreLevelIDList", level_id))
        .ok_or_else(|| err("ChallengePeakGroupConfig"))?;
    let group_id = rule_id(group, "ID")?;
    let knight_ids = rule_ids(group, "PreLevelIDList")?;
    let mut knight_stages = Vec::new();
    let mut knight_target_ids = Vec::new();
    for &id in &knight_ids {
        let knight = challenge_row(tables, "ChallengePeakConfig.json", "ID", id)?;
        let stages = rule_ids(knight, "EventIDList")?;
        let targets = rule_ids(knight, "NormalTargetList")?;
        if stages.len() != 1 || (!knight_target_ids.is_empty() && knight_target_ids != targets) {
            return Err(err("knight stages/targets"));
        }
        knight_stages.push(stages[0]);
        knight_target_ids = targets;
    }
    // 4.8 uses one countdown config for all three knights, not the king's limit.
    let mut knight_event = None;
    for id in &knight_stages {
        let event = tables
            .stage_rows()
            .and_then(|stages| stages.get(id))
            .and_then(|s| s["StageConfigData"].as_array())
            .and_then(|data| {
                data.iter()
                    .find(|row| row["BFLIFKBEOPJ"] == "_CreateBattleEvent")
            })
            .and_then(|row| row["MNDFOPKBHKP"].as_str())
            .and_then(|value| value.parse::<i64>().ok())
            .ok_or_else(|| err("knight _CreateBattleEvent"))?;
        if knight_event
            .replace(event)
            .is_some_and(|prior| prior != event)
        {
            return Err(err("different knight countdown bindings"));
        }
    }
    let knight_clock = knight_event
        .and_then(|id| tables.battle_events.as_ref()?.get(&id))
        .ok_or_else(|| err("knight countdown"))?;
    let knight_cycle_limit =
        rule_count(&knight_clock["ParamList"][1]["Value"], "knight cycle limit")?;
    if knight_cycle_limit == 0
        || knight_clock["EventSubType"] != "BattleVersusBarWarningEvent"
        || !knight_clock["AbilityList"].as_array().is_some_and(|list| {
            list.iter()
                .any(|name| name == "BattleEventAbility_ChallengePeakBattle_CountDown")
        })
    {
        return Err(err("knight ChallengePeakBattle_CountDown"));
    }
    let knight_targets = knight_target_ids
        .into_iter()
        .map(|id| peak_target(tables, id))
        .collect::<io::Result<_>>()?;
    let tier = match (knight_ids.contains(&level_id), extreme) {
        (true, false) => PeakTier::Knight,
        (false, false) => PeakTier::King,
        (false, true) => PeakTier::Extreme,
        _ => return Err(err("HardEventIDList")),
    };
    let tag_buff_ids = rule_ids(&level, if extreme { "HardTagList" } else { "TagList" })?;
    let selectable_buff_ids = if tier == PeakTier::Knight {
        Vec::new()
    } else {
        let boss = challenge_row(tables, "ChallengePeakBossConfig.json", "ID", level_id)?;
        rule_ids(boss, "BuffList")?
    };
    let target_ids = if extreme {
        vec![rule_id(&level, "HardTarget")?]
    } else {
        rule_ids(&level, "NormalTargetList")?
    };
    let targets = target_ids
        .into_iter()
        .map(|id| peak_target(tables, id))
        .collect::<io::Result<_>>()?;
    let tags = resolve_maze_buff_abilities(tables, &tag_buff_ids)?;
    if tags.len() != tag_buff_ids.len()
        || !stage.stage_affix_abilities.starts_with(&tags)
        || resolve_maze_buff_abilities(tables, &selectable_buff_ids)?.len()
            != selectable_buff_ids.len()
    {
        return Err(err("MazeBuff bindings"));
    }
    let battle_event_id = stage
        .stage_config_data
        .get("_CreateBattleEvent")
        .and_then(|s| s.parse::<i64>().ok())
        .ok_or_else(|| err("_CreateBattleEvent"))?;
    let event = stage
        .battle_events
        .iter()
        .find(|be| be.battle_event_id == battle_event_id)
        .ok_or_else(|| err("BattleEventConfig"))?;
    if event.event_sub_type != "BattleVersusBarWarningEvent"
        || event.effective_speed <= 0.0
        || !event
            .ability_list
            .iter()
            .any(|s| s == "BattleEventAbility_ChallengePeakBattle_CountDown")
    {
        return Err(err("ChallengePeakBattle_CountDown"));
    }
    let raw = tables
        .battle_events
        .as_ref()
        .and_then(|m| m.get(&battle_event_id))
        .ok_or_else(|| err("BattleEventConfig"))?;
    // CountDown.OnAdd maps BattleEventTurnLeftParam{,2} to ParamList[1,2].
    let cycle_limit = rule_count(&raw["ParamList"][1]["Value"], "BattleEventTurnLeftParam")?;
    let rage_window_cycles =
        rule_count(&raw["ParamList"][2]["Value"], "BattleEventTurnLeftParam2")?;
    if cycle_limit == 0 || rage_window_cycles > cycle_limit {
        return Err(err("BattleEventConfig.ParamList"));
    }
    let wave_count = stage.waves.len();
    if stage.stage_infinite_group_id.is_none()
        || stage
            .stage_config_data
            .get("_Wave")
            .and_then(|v| v.parse().ok())
            != Some(wave_count)
        || stage.waves.iter().any(|wave| {
            wave.infinite_wave_id.is_none()
                || wave.monsters.is_empty()
                || ![&tables.infinite_elite_groups, &tables.elite_groups]
                    .iter()
                    .any(|rows| {
                        rows.as_ref()
                            .is_some_and(|map| map.contains_key(&wave.elite_group))
                    })
        })
    {
        return Err(err("StageInfiniteGroup/waves/EliteGroup"));
    }
    let final_wave = stage
        .waves
        .last()
        .ok_or_else(|| err("final wave"))?
        .monsters
        .iter()
        .map(|m| (m.monster_id, m.max_phase))
        .collect();
    Ok(PeakRules {
        stage_id,
        group_id,
        level_id,
        knight_ids,
        knight_stages,
        knight_cycle_limit,
        knight_targets,
        tier,
        battle_event_id,
        cycle_limit,
        // CountDown.OnEnterBattle initializes delay and Lose limit only on wave 1.
        reset_cycle_gauge_on_wave_switch: false,
        rage_window_cycles,
        tag_buff_ids,
        selectable_buff_ids,
        targets,
        wave_count,
        final_wave,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChallengeMode {
    MemoryOfChaos,
    ApocalypticShadow,
}

#[derive(Debug, Clone)]
pub struct ChallengeRules {
    pub mode: ChallengeMode,
    pub stage_id: i64,
    pub maze_id: i64,
    pub group_id: i64,
    pub node: usize,
    pub stage_ids: Vec<i64>,
    pub node_wave_counts: Vec<usize>,
    pub cycle_limit: Option<u32>,
    pub battle_event_id: Option<i64>,
    pub environment_buff_id: i64,
    pub selectable_buff_ids: Vec<i64>,
    pub node_buffs: Vec<Vec<i64>>,
    pub targets: Vec<ChallengeTarget>,
    pub tierce_target: Option<ChallengeTarget>,
    pub wave_count: usize,
    pub final_wave: Vec<(i64, usize)>,
    pub scoring: Option<ShadowScoring>,
}

#[derive(Debug, Clone)]
pub struct ShadowScoring {
    pub hp_cap: u32,
    pub delay_cap: u32,
    pub max_delay_slice: u32,
}

impl ChallengeRules {
    pub fn validate_selection(&self, selected: Option<i64>) -> Result<(), String> {
        match (self.mode, selected) {
            (ChallengeMode::MemoryOfChaos, None) => Ok(()),
            (ChallengeMode::ApocalypticShadow, Some(id))
                if self.selectable_buff_ids.contains(&id) =>
            {
                Ok(())
            }
            _ => Err(format!(
                "stage {} node {}: invalid selectedBuffId {selected:?}, options {:?}",
                self.stage_id, self.node, self.selectable_buff_ids
            )),
        }
    }

    /// StageCommonTemplate.CreateBattleEventEntityFromStage adds the default countdown ability.
    pub fn decorate_stage(&self, stage: &mut CompiledStageSpec) -> Result<(), String> {
        if self.stage_id != stage.stage_id {
            return Err(format!(
                "challenge stage {} does not match {}",
                self.stage_id, stage.stage_id
            ));
        }
        if let Some(id) = self.battle_event_id {
            let event = stage
                .battle_events
                .iter_mut()
                .find(|be| be.battle_event_id == id)
                .ok_or_else(|| format!("stage {}: missing BattleEvent {id}", self.stage_id))?;
            let ability = "BattleEventAbility_ChallengeTurnLimit";
            if !event.ability_list.iter().any(|name| name == ability) {
                event.ability_list.push(ability.to_owned());
            }
        }
        Ok(())
    }
}

fn challenge_target(tables: &mut ExcelTables, file: &str, id: i64) -> io::Result<ChallengeTarget> {
    let row = challenge_row(tables, file, "ID", id)?;
    let condition = match row["ChallengeTargetType"].as_str() {
        Some("ROUNDS_LEFT") => ChallengeCondition::RoundsLeftAtLeast,
        Some("DEAD_AVATAR") if row["ChallengeTargetName"]["Hash"] == 15997122175768211822_u64 => {
            ChallengeCondition::DeathsAtMost
        }
        Some("TOTAL_SCORE") => ChallengeCondition::TotalScoreAtLeast,
        _ => return Err(invalid_rule(format!("{file}: unknown target {id}"))),
    };
    // 4.8.0 endgame-schedules.json:45819,39295 also has null for DEAD_AVATAR 253/603.
    let threshold = match row.get("ChallengeTargetParam1") {
        None if condition == ChallengeCondition::DeathsAtMost => None,
        _ => Some(rule_count(
            &row["ChallengeTargetParam1"],
            "ChallengeTargetParam1",
        )?),
    };
    Ok(ChallengeTarget {
        id,
        condition,
        threshold,
    })
}

fn shadow_scoring(tables: &mut ExcelTables, group: i64) -> io::Result<ShadowScoring> {
    let constants = tables.read_excel_rows("ConstValueChallengeCommon.json")?;
    let read = |key: &str| {
        let full = format!("Strong_Challenge_Battle_{key}");
        let row = constants
            .iter()
            .find(|row| row["ConstValueName"] == full)
            .ok_or_else(|| invalid_rule(format!("missing {full}")))?;
        rule_count(&row["Value"]["IntValue"], &full)
    };
    let hp_id = i64::from(read("HPScoringID")?);
    let delay_id = i64::from(read("DelayScoringID")?);
    // 4.8.0 actions.raw.jsonl:7714 k=3880 MStrongChallenge_Scoring_Ability_0002 @14131090:
    // defaults (ZigZag keys 237991194/2344327005) MaxDelaySlice = RemainDelaySlice = 2000.
    let scoring = ShadowScoring {
        hp_cap: read("MaxHPScore")?,
        delay_cap: read("MaxDelaySliceScore")?,
        max_delay_slice: 2000,
    };
    let config = challenge_row(tables, "ScoringGroup.json", "ScoringGroupID", group)?;
    if group != 902
        || (hp_id, delay_id) != (90004, 90005)
        || config["DisplayType"] != "Countdown"
        || rule_ids(config, "ScoringIDList")? != [hp_id, delay_id]
    {
        return Err(invalid_rule(format!("unsupported ScoringGroup {group}")));
    }
    for (id, name) in [
        (hp_id, "StrongChallenge_Scoring_Ability_0001"),
        (delay_id, "StrongChallenge_Scoring_Ability_0002"),
    ] {
        let row = challenge_row(tables, "ScoringConfig.json", "ScoringID", id)?;
        if row["AbilityName"] != name {
            return Err(invalid_rule(format!("unsupported ScoringConfig {id}")));
        }
    }
    let graph = tables
        .read_rel_json("Config/ConfigAbility/BattleEvent/StrongChallenge_Scoring_Ability.json")?;
    let callback = |ability: &str, modifier: &str, event: &str| {
        graph["AbilityList"]
            .as_array()?
            .iter()
            .find(|ab| ab["Name"] == ability)?["Modifiers"][modifier]["_CallbackList"]
            .as_array()?
            .iter()
            .find(|cb| cb["Event"] == event)?
            .get("CallbackConfig")
    };
    let delay = |event: &str| {
        callback(
            "StrongChallenge_Scoring_Ability_0002",
            "MStrongChallenge_Scoring_Ability_0002",
            event,
        )
        .ok_or_else(|| invalid_rule(format!("missing 90005 {event}")))
    };
    let max = dotnet_hash("MaxDelaySlice");
    let left = dotnet_hash("RemainDelaySlice");
    let task = &delay("OnCreate")?[0];
    let expr = &task["ModifyValue"]["PostfixExpr"];
    let leave = &delay("OnLeaveBattle")?[0];
    let reset = &leave["SuccessTaskList"][0];
    let update = delay("OnListenGlobalActionDelayChanged")?;
    let remainder = &update[1]["Value"]["PostfixExpr"];
    let timeout = &update[3]["Predicate"];
    let lose = &update[3]["SuccessTaskList"];
    if task["ScoringID"] != delay_id
        || task["$type"] != "RPG.GameCore.SetBattleScoringItem"
        || task["ModifyFunction"] != "Set"
        || expr["DynamicHashes"] != json!([left, max])
        || expr["OpCodes"] != "AQABAQUAAAQR"
        || expr["FixedValues"][0]["Value"] != scoring.delay_cap
        || (max, left) != (118995597, -1172163503)
        || leave["Predicate"]["PredicateList"][0]["$type"] != "RPG.GameCore.ByLocalWin"
        || leave["Predicate"]["PredicateList"][0]["Inverse"] != true
        || reset["ScoringID"] != delay_id
        || reset["ModifyFunction"] != "Set"
        || reset["ModifyValue"]["FixedValue"]["Value"] != 0
        || update[0]["DynamicKey"] != "GlobalActionDelay"
        || update[0]["VariateType"] != "ParamValue2"
        || update[1]["DynamicKey"]["Value"] != "RemainDelaySlice"
        || remainder["OpCodes"] != "AQAAAAEBAQIBAwABBAMQARACEQ=="
        || remainder["DynamicHashes"]
            != json!([
                dotnet_hash("max"),
                dotnet_hash("floor"),
                max,
                dotnet_hash("GlobalActionDelay")
            ])
        || remainder["FixedValues"] != json!([{"Value":0}, {"Value":10}])
        || &update[2] != task
        || timeout["DynamicKey"]["Value"] != "RemainDelaySlice"
        || timeout["CompareType"] != "LessEqual"
        || timeout["CompareValue"]["FixedValue"]["Value"] != 0
        || lose[1]["Reason"] != "TimeLimit"
        || lose[2]["CustomString"]["Value"] != "Level_SpecialLose"
    {
        return Err(invalid_rule("unverified 4.8.0 90005 countdown"));
    }
    let destroy = callback(
        "StrongChallenge_Scoring_Ability_0001",
        "MStrongChallenge_Scoring_Ability_0001_Enemy",
        "OnDestroy",
    )
    .ok_or_else(|| invalid_rule("missing 90004 OnDestroy"))?;
    let ordinary = &destroy[0]["SuccessTaskList"][3]["FailedTaskList"][1];
    let hp = &ordinary["ModifyValue"]["PostfixExpr"];
    if ordinary["$type"] != "RPG.GameCore.SetBattleScoringItem"
        || ordinary["ScoringID"] != hp_id
        || ordinary.get("ModifyFunction").is_some()
        || hp["OpCodes"] != "AQABAQMBAgEDAgEEAwUAAAQR"
        || hp["DynamicHashes"]
            != json!([
                "CurrentBossMaxHP",
                "CurrentBossLeftHP",
                "AllBossMaxHP",
                "SummonMonsterTotalHP",
                "NotIncludeMonsterTotalHP"
            ]
            .map(dotnet_hash))
        || hp["FixedValues"][0]["Value"] != scoring.hp_cap
    {
        return Err(invalid_rule("unverified 4.8.0 90004 HP expression"));
    }
    Ok(scoring)
}

/// Resolve a node within the requested season. The same StageID can belong to several GroupIDs.
pub fn load_challenge_rules(
    tables: &mut ExcelTables,
    stage: &CompiledStageSpec,
    group_id: i64,
    tierce: bool,
) -> io::Result<ChallengeRules> {
    use ChallengeMode::*;
    let stage_id = stage.stage_id;
    let err = |field: &str| {
        invalid_rule(format!(
            "challenge group {group_id}, stage {stage_id}: missing or inconsistent {field}"
        ))
    };
    let (mode, group_file, maze_file, tierce_file, target_file) =
        match stage.challenge_mode.as_str() {
            "MoC" => (
                MemoryOfChaos,
                "ChallengeGroupConfig.json",
                "ChallengeMazeConfig.json",
                "ChallengeMazeTierce.json",
                "ChallengeTargetConfig.json",
            ),
            "AS" => (
                ApocalypticShadow,
                "ChallengeBossGroupConfig.json",
                "ChallengeBossMazeConfig.json",
                "ChallengeBossMazeTierce.json",
                "ChallengeBossTargetConfig.json",
            ),
            _ => return Err(err("MoC/AS mode binding")),
        };
    let group = challenge_row(tables, group_file, "GroupID", group_id)?.clone();
    let third = if tierce {
        let tierce_id = rule_id(&group, "TierceID")?;
        Some(challenge_row(tables, tierce_file, "PHFMCACHFIJ", tierce_id)?.clone())
    } else {
        None
    };
    let mut matched = tables.read_excel_rows(maze_file)?.iter().filter(|row| {
        row["GroupID"] == group_id
            && match &third {
                Some(t) => row["ID"] == t["DLCKKJFMJOB"],
                None => {
                    has_event(row, "EventIDList1", stage_id)
                        || has_event(row, "EventIDList2", stage_id)
                }
            }
    });
    let maze = matched.next().ok_or_else(|| err("maze/node"))?.clone();
    if matched.next().is_some() || maze["StageNum"] != 2 {
        return Err(err("unique two-node maze"));
    }
    let maze_id = rule_id(&maze, "ID")?;
    let environment_buff_id = rule_id(&maze, "MazeBuffID")?;
    let one_stage = |row: &Value, key: &str| -> io::Result<i64> {
        match rule_ids(row, key)?.as_slice() {
            [id] => Ok(*id),
            _ => Err(err("multiple events for one node")),
        }
    };
    let mut stage_ids = vec![
        one_stage(&maze, "EventIDList1")?,
        one_stage(&maze, "EventIDList2")?,
    ];
    let (target_ids, tierce_target) = if let Some(t) = &third {
        stage_ids.push(one_stage(t, "HFIAAGAKFMD")?);
        (
            rule_ids(t, "OGEOMCGNNMP")?,
            Some(challenge_target(
                tables,
                target_file,
                rule_id(t, "GNGENMHNLAH")?,
            )?),
        )
    } else {
        (rule_ids(&maze, "ChallengeTargetID")?, None)
    };
    if stage_ids.iter().copied().collect::<FxHashSet<_>>().len() != stage_ids.len() {
        return Err(err("duplicate node"));
    }
    let node = stage_ids
        .iter()
        .position(|&id| id == stage_id)
        .ok_or_else(|| err("node stage ID"))?
        + 1;
    let targets = target_ids
        .into_iter()
        .map(|id| challenge_target(tables, target_file, id))
        .collect::<io::Result<Vec<_>>>()?;
    let raw_stages = tables.stage_rows().ok_or_else(|| err("StageConfig"))?;
    let raw = raw_stages
        .get(&stage_id)
        .ok_or_else(|| err("StageConfig"))?;
    let node_wave_counts = stage_ids
        .iter()
        .map(|id| {
            raw_stages
                .get(id)
                .and_then(|row| row["MonsterList"].as_array())
                .filter(|waves| !waves.is_empty())
                .map(Vec::len)
                .ok_or_else(|| err("node wave count"))
        })
        .collect::<io::Result<Vec<_>>>()?;
    let wave_count = stage.waves.len();
    if wave_count == 0
        || wave_count != node_wave_counts[node - 1]
        || stage
            .stage_config_data
            .get("_Wave")
            .and_then(|v| v.parse().ok())
            != Some(wave_count)
        || stage.waves.iter().any(|w| w.monsters.is_empty())
        || raw["LevelGraphPath"] != "Config/Level/StageCommonTemplate.json"
    {
        return Err(err("StageConfig waves or LevelGraphPath"));
    }
    let final_wave = stage.waves[wave_count - 1]
        .monsters
        .iter()
        .map(|m| (m.monster_id, m.max_phase))
        .collect();
    let mut node_buffs = vec![Vec::new(); stage_ids.len()];
    let (cycle_limit, battle_event_id, scoring) = match mode {
        MemoryOfChaos => {
            if group["ChallengeGroupType"] != "Memory"
                || group["MazeBuffID"] != environment_buff_id
                || raw["LevelWinCondition"] != json!([])
                || raw["LevelLoseCondition"] != json!([])
            {
                return Err(err("ChallengeGroupConfig or special conditions"));
            }
            let limit = match &third {
                Some(t) => rule_count(&t["GNOOAGPBNLD"], "tierce countdown")?,
                None => rule_count(&maze["ChallengeCountDown"], "ChallengeCountDown")?,
            };
            let id = stage
                .stage_config_data
                .get("_CreateBattleEvent")
                .and_then(|s| s.parse::<i64>().ok())
                .ok_or_else(|| err("MoC countdown"))?;
            let be = stage
                .battle_events
                .iter()
                .find(|be| be.battle_event_id == id)
                .ok_or_else(|| err("BattleEventConfig"))?;
            let buff = tables
                .maze_buffs
                .as_ref()
                .and_then(|rows| rows.get(&environment_buff_id))
                .ok_or_else(|| err("MazeBuff"))?;
            let event = tables
                .battle_events
                .as_ref()
                .and_then(|rows| rows.get(&id))
                .ok_or_else(|| err("BattleEventConfig"))?;
            if limit == 0
                || !matches!(
                    be.event_sub_type.as_str(),
                    "ChallengerEvent" | "AbyssTurnCountDownEvent"
                )
                || be.effective_speed <= 0.0
                || be.ability_list.is_empty()
                || buff["InBattleBindingKey"] != ""
                || !buff["ParamList"].is_array()
                || buff["ParamList"] != event["ParamList"]
            {
                return Err(err("MoC MazeBuff/BattleEventConfig"));
            }
            (Some(limit), Some(id), None)
        }
        ApocalypticShadow => {
            let scoring_group = rule_id(raw, "BattleScoringGroup")?;
            if group["ChallengeGroupType"] != "Boss"
                || raw["LevelWinCondition"] != json!(["[CDT_WaitCustomString:Level_SpecialWin]"])
                || raw["LevelLoseCondition"] != json!(["[CDT_WaitCustomString:Level_SpecialLose]"])
                || stage
                    .stage_config_data
                    .get("_BindingMazeBuff")
                    .and_then(|v| v.parse::<i64>().ok())
                    != Some(environment_buff_id)
            {
                return Err(err("AS stage bindings"));
            }
            let expected = resolve_maze_buff_abilities(tables, &[environment_buff_id])?;
            if expected.len() != 1 || stage.stage_affix_abilities != expected {
                return Err(err("AS environment MazeBuff"));
            }
            let extra = challenge_row(tables, "ChallengeBossGroupExtra.json", "GroupID", group_id)?;
            for (i, buffs) in node_buffs.iter_mut().enumerate() {
                *buffs = rule_ids(extra, &format!("BuffList{}", i + 1))?;
            }
            if resolve_maze_buff_abilities(tables, &node_buffs[node - 1])?.len()
                != node_buffs[node - 1].len()
            {
                return Err(err("AS selectable MazeBuff"));
            }
            (None, None, Some(shadow_scoring(tables, scoring_group)?))
        }
    };
    Ok(ChallengeRules {
        mode,
        stage_id,
        maze_id,
        group_id,
        node,
        stage_ids,
        node_wave_counts,
        cycle_limit,
        battle_event_id,
        environment_buff_id,
        selectable_buff_ids: node_buffs[node - 1].clone(),
        node_buffs,
        targets,
        tierce_target,
        wave_count,
        final_wave,
        scoring,
    })
}

#[derive(Debug, Clone)]
pub struct StageInvasionInfo {
    pub invasion_id: i64,
    pub maze_buff_id: i64,
    pub monster_params: Vec<f64>,
    pub monster_rules: FxHashMap<i64, Vec<bool>>,
}

pub fn get_hard_level_curve(
    tables: &mut ExcelTables,
    hard_level_group: i64,
    level: i64,
) -> io::Result<HardLevelCurveSpec> {
    tables.ensure_stage_lookup()?;
    let row = tables
        .hard_level_groups
        .as_ref()
        .unwrap()
        .get(&(hard_level_group, level))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("HardLevelGroup ({hard_level_group}, {level}) not found"),
            )
        })?;
    Ok(HardLevelCurveSpec {
        hard_level_group,
        level,
        hp_ratio: unwrap_excel_f64(row.get("HPRatio"), 1.0),
        atk_ratio: unwrap_excel_f64(row.get("AttackRatio"), 1.0),
        def_ratio: unwrap_excel_f64(row.get("DefenceRatio"), 1.0),
        speed_ratio: unwrap_excel_f64(row.get("SpeedRatio"), 1.0),
        stance_ratio: unwrap_excel_f64(row.get("StanceRatio"), 1.0),
        status_probability: unwrap_excel_f64(row.get("StatusProbability"), 0.0),
        status_resistance: unwrap_excel_f64(row.get("StatusResistance"), 0.0),
    })
}

pub fn get_elite_group(
    tables: &mut ExcelTables,
    elite_group_id: i64,
    prefer_infinite: bool,
) -> io::Result<EliteGroupSpec> {
    if elite_group_id <= 0 {
        return Ok(EliteGroupSpec::default());
    }
    tables.ensure_stage_lookup()?;
    let eg = tables.elite_groups.as_ref().unwrap();
    let ieg = tables.infinite_elite_groups.as_ref().unwrap();
    let row = if prefer_infinite {
        ieg.get(&elite_group_id).or_else(|| eg.get(&elite_group_id))
    } else {
        eg.get(&elite_group_id).or_else(|| ieg.get(&elite_group_id))
    };
    let Some(r) = row else {
        return Ok(EliteGroupSpec {
            elite_group: elite_group_id,
            ..Default::default()
        });
    };
    Ok(EliteGroupSpec {
        elite_group: elite_group_id,
        hp_ratio: unwrap_excel_f64(r.get("HPRatio"), 1.0),
        atk_ratio: unwrap_excel_f64(r.get("AttackRatio"), 1.0),
        def_ratio: unwrap_excel_f64(r.get("DefenceRatio"), 1.0),
        speed_ratio: unwrap_excel_f64(r.get("SpeedRatio"), 1.0),
        stance_ratio: unwrap_excel_f64(r.get("StanceRatio"), 1.0),
    })
}

pub fn resolve_monster_json_config_path(tables: &ExcelTables, trow: &Value) -> String {
    let json_path = trow
        .get("JsonConfig")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if !json_path.is_empty() && tables.has_rel_file(&json_path) {
        return json_path;
    }
    let group_id = unwrap_excel_i64(trow.get("TemplateGroupID"), 0);
    if group_id > 0 {
        if let Some(tmap) = tables.monster_templates.as_ref() {
            if let Some(gtrow) = tmap.get(&group_id) {
                let fb = gtrow
                    .get("JsonConfig")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if !fb.is_empty() && tables.has_rel_file(&fb) {
                    return fb;
                }
            }
        }
    }
    json_path
}

pub fn load_char_config_with_parent(
    tables: &mut ExcelTables,
    rel_path: &str,
) -> io::Result<Value> {
    if rel_path.is_empty() || !tables.has_rel_file(rel_path) {
        return Ok(Value::Object(Map::new()));
    }
    let raw = tables.read_rel_json(rel_path)?.clone();
    let parent = raw
        .get("ParentConfigPath")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if !parent.is_empty() && parent != rel_path {
        let mut merged = load_char_config_with_parent(tables, &parent)?
            .as_object()
            .cloned()
            .unwrap_or_default();
        if let Some(raw_obj) = raw.as_object() {
            for (k, v) in raw_obj {
                merged.insert(k.clone(), v.clone());
            }
        }
        Ok(Value::Object(merged))
    } else {
        Ok(raw)
    }
}

pub fn compile_battle_event(
    tables: &mut ExcelTables,
    battle_event_id: i64,
    curve: Option<&HardLevelCurveSpec>,
) -> io::Result<CompiledBattleEventSpec> {
    tables.ensure_stage_lookup()?;
    let row = tables
        .battle_events
        .as_ref()
        .unwrap()
        .get(&battle_event_id)
        .cloned()
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("BattleEventID {battle_event_id} not found"),
            )
        })?;
    let mut overrides = FxHashMap::default();
    if let Some(arr) = row.get("OverrideProperty").and_then(Value::as_array) {
        for item in arr {
            if let Some(pt) = item.get("PropertyType").and_then(Value::as_str) {
                overrides.insert(pt.to_string(), unwrap_excel_f64(item.get("Value"), 0.0));
            }
        }
    }
    let base_speed = if row.get("Speed").is_some() {
        unwrap_excel_f64(row.get("Speed"), 0.0)
    } else if let Some(&bs) = overrides.get("BaseSpeed") {
        bs
    } else {
        0.0
    };
    let hard_flag = row
        .get("HardLevel")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let eff_speed = if hard_flag && overrides.contains_key("BaseSpeed") {
        if let Some(c) = curve {
            base_speed * c.speed_ratio
        } else {
            base_speed
        }
    } else {
        base_speed
    };
    let ability_list = row
        .get("AbilityList")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default();
    let param_list = row
        .get("ParamList")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|p| unwrap_excel_f64(Some(p), 0.0)).collect())
        .unwrap_or_default();

    Ok(CompiledBattleEventSpec {
        battle_event_id,
        name: row
            .get("BattleEventName")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        team: row
            .get("Team")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        event_sub_type: row
            .get("EventSubType")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        ability_list,
        override_properties: overrides,
        base_speed,
        hard_level_scaling: hard_flag,
        effective_speed: eff_speed,
        param_list,
    })
}

fn eval_simple_dynamic_float(ratio_cfg: &Value, resolver: &dyn Fn(i32) -> f64, default: f64) -> f64 {
    let Some(obj) = ratio_cfg.as_object() else {
        return default;
    };
    if !obj
        .get("IsDynamic")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        let v = unwrap_excel_f64(obj.get("FixedValue"), default);
        return if v > 0.0 { v } else { default };
    }
    let Some(pe) = obj.get("PostfixExpr").and_then(Value::as_object) else {
        return default;
    };
    let b64 = pe.get("OpCodes").and_then(Value::as_str).unwrap_or("");
    let ops = decode_base64(b64);
    let fixed: Vec<f64> = pe
        .get("FixedValues")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|v| unwrap_excel_f64(Some(v), 0.0)).collect())
        .unwrap_or_default();
    let hashes: Vec<i32> = pe
        .get("DynamicHashes")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_i64).map(|x| x as i32).collect())
        .unwrap_or_default();

    if ops.is_empty() {
        return default;
    }
    let mut stack = Vec::with_capacity(16);
    let mut i = 0;
    let legacy = ops.last() == Some(&10);
    while i < ops.len() {
        let op = ops[i];
        match op {
            0 => {
                if i + 1 >= ops.len() {
                    break;
                }
                let idx = ops[i + 1] as usize;
                stack.push(fixed.get(idx).copied().unwrap_or(0.0));
                i += 2;
            }
            1 => {
                if i + 1 >= ops.len() {
                    break;
                }
                let idx = ops[i + 1] as usize;
                let v = hashes.get(idx).map(|&h| resolver(h)).unwrap_or(0.0);
                stack.push(v);
                i += 2;
            }
            2 | 3 | 4 | 5 => {
                let b = stack.pop().unwrap_or(0.0);
                let a = stack.pop().unwrap_or(0.0);
                let res = match op {
                    2 => a + b,
                    3 => a - b,
                    4 => a * b,
                    5 => {
                        if b != 0.0 {
                            a / b
                        } else {
                            0.0
                        }
                    }
                    _ => 0.0,
                };
                stack.push(res);
                i += 1;
            }
            7 if legacy => {
                let a = stack.pop().unwrap_or(0.0);
                stack.push(-a);
                i += 1;
            }
            14 if !legacy => {
                let a = stack.pop().unwrap_or(0.0);
                stack.push(-a);
                i += 1;
            }
            10 if legacy => break,
            17 if !legacy => break,
            _ => {
                return default;
            }
        }
    }
    let val = stack.pop().unwrap_or(default);
    if val > 0.0 {
        val
    } else {
        default
    }
}

fn decode_base64(input: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for b in input.bytes() {
        let val = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a' + 26) as u32,
            b'0'..=b'9' => (b - b'0' + 52) as u32,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' | b' ' => continue,
            _ => return Vec::new(),
        };
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    out
}

pub fn compile_monster(
    tables: &mut ExcelTables,
    ability_index: &AbilityIndex,
    monster_id: i64,
    level: i64,
    stage_hard_level_group: Option<i64>,
    stage_elite_group: Option<i64>,
    prefer_infinite_elite: bool,
) -> io::Result<CompiledMonsterSpec> {
    tables.ensure_stage_lookup()?;
    let mrow = tables
        .monster_rows()
        .unwrap()
        .get(&monster_id)
        .cloned()
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("MonsterID {monster_id} not found"),
            )
        })?;
    let template_id = unwrap_excel_i64(mrow.get("MonsterTemplateID"), 0);
    let trow = tables
        .monster_templates
        .as_ref()
        .unwrap()
        .get(&template_id)
        .cloned()
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("MonsterTemplateID {template_id} not found"),
            )
        })?;

    let hard_group_id =
        stage_hard_level_group.unwrap_or_else(|| unwrap_excel_i64(mrow.get("HardLevelGroup"), 1));
    let curve = get_hard_level_curve(tables, hard_group_id, level)?;

    let monster_eg_id = unwrap_excel_i64(mrow.get("EliteGroup"), 1);
    let monster_eg = get_elite_group(tables, monster_eg_id, false)?;
    let (effective_eg_id, eg_hp, eg_atk, eg_def, eg_spd, eg_stance) =
        if let Some(seg_id) = stage_elite_group.filter(|&x| x > 0) {
            let seg = get_elite_group(tables, seg_id, prefer_infinite_elite)?;
            (
                seg_id,
                seg.hp_ratio * monster_eg.hp_ratio,
                seg.atk_ratio * monster_eg.atk_ratio,
                seg.def_ratio * monster_eg.def_ratio,
                seg.speed_ratio * monster_eg.speed_ratio,
                seg.stance_ratio * monster_eg.stance_ratio,
            )
        } else {
            (
                monster_eg_id,
                monster_eg.hp_ratio,
                monster_eg.atk_ratio,
                monster_eg.def_ratio,
                monster_eg.speed_ratio,
                monster_eg.stance_ratio,
            )
        };

    let hp_base = unwrap_excel_f64(trow.get("HPBase"), 0.0);
    let atk_base = unwrap_excel_f64(trow.get("AttackBase"), 0.0);
    let def_base = unwrap_excel_f64(trow.get("DefenceBase"), 0.0);
    let speed_base = unwrap_excel_f64(trow.get("SpeedBase"), 0.0);
    let stance_base = unwrap_excel_f64(trow.get("StanceBase"), 0.0);
    let status_res_base = unwrap_excel_f64(trow.get("StatusResistanceBase"), 0.0);
    let initial_delay_ratio = unwrap_excel_f64(trow.get("InitialDelayRatio"), 0.0);
    let initial_distance = 10000.0 * initial_delay_ratio;

    let hp_mod = unwrap_excel_f64(mrow.get("HPModifyRatio"), 1.0);
    let atk_mod = unwrap_excel_f64(mrow.get("AttackModifyRatio"), 1.0);
    let def_mod = unwrap_excel_f64(mrow.get("DefenceModifyRatio"), 1.0);
    let speed_mod = unwrap_excel_f64(mrow.get("SpeedModifyRatio"), 1.0);
    let stance_mod = unwrap_excel_f64(mrow.get("StanceModifyRatio"), 1.0);
    let speed_mod_val = unwrap_excel_f64(mrow.get("SpeedModifyValue"), 0.0);
    let stance_mod_val = unwrap_excel_f64(mrow.get("StanceModifyValue"), 0.0);

    let eff_hp_base = snap_rational_base(hp_base, hp_mod);
    let raw_hp = hp_base * hp_mod * curve.hp_ratio * eg_hp;
    let hp = eff_hp_base * curve.hp_ratio * eg_hp;
    let atk = atk_base * atk_mod * curve.atk_ratio * eg_atk;
    let def_ = def_base * def_mod * curve.def_ratio * eg_def;
    let speed = speed_base * speed_mod * curve.speed_ratio * eg_spd + speed_mod_val;
    let toughness = stance_base * stance_mod * curve.stance_ratio * eg_stance + stance_mod_val;

    let weaknesses: Vec<String> = mrow
        .get("StanceWeakList")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(|s| normalize_element(s).to_string())
                .collect()
        })
        .unwrap_or_default();

    let mut damage_res: FxHashMap<String, f64> = ALL_DAMAGE_TYPES
        .iter()
        .map(|e| ((*e).to_string(), 0.0))
        .collect();
    if let Some(arr) = mrow.get("DamageTypeResistance").and_then(Value::as_array) {
        for item in arr {
            if let Some(dt) = item.get("DamageType").and_then(Value::as_str) {
                damage_res.insert(
                    normalize_element(dt).to_string(),
                    unwrap_excel_f64(item.get("Value"), 0.0),
                );
            }
        }
    }

    let mut debuff_resist = FxHashMap::default();
    if let Some(arr) = mrow.get("DebuffResist").and_then(Value::as_array) {
        for item in arr {
            if let Some(k) = item.get("Key").and_then(Value::as_str) {
                debuff_resist.insert(k.to_string(), unwrap_excel_f64(item.get("Value"), 0.0));
            }
        }
    }

    let mut override_map: FxHashMap<i64, Vec<f64>> = FxHashMap::default();
    if let Some(arr) = mrow.get("OverrideSkillParams").and_then(Value::as_array) {
        for ov in arr {
            let sid = unwrap_excel_i64(ov.get("BOKJJKFCFME").or_else(|| ov.get("SkillID")), 0);
            if sid > 0 {
                let plist = ov
                    .get("PBLPLDJKPEI")
                    .or_else(|| ov.get("ParamList"))
                    .and_then(Value::as_array)
                    .map(|a| a.iter().map(|p| unwrap_excel_f64(Some(p), -1.0)).collect())
                    .unwrap_or_default();
                override_map.insert(sid, plist);
            }
        }
    }

    let json_config_path = resolve_monster_json_config_path(tables, &trow);
    let char_cfg = load_char_config_with_parent(tables, &json_config_path)?;

    let mut tinfo_by_key: FxHashMap<String, Option<String>> = FxHashMap::default();
    let mut blast_keys = FxHashSet::default();
    let mut aoe_keys = FxHashSet::default();
    if let Some(slist) = char_cfg.get("SkillList").and_then(Value::as_array) {
        for sk_cfg in slist {
            let sk_name = sk_cfg.get("Name").and_then(Value::as_str).unwrap_or("");
            if let Some(t_info) = sk_cfg.get("TargetInfo").and_then(Value::as_object) {
                let tt = t_info
                    .get("TargetType")
                    .and_then(Value::as_str)
                    .map(|s| s.to_string());
                tinfo_by_key.insert(sk_name.to_string(), tt);
                if t_info.get("SubTargetType").and_then(Value::as_str)
                    == Some("TargetAdjoinEntity")
                {
                    blast_keys.insert(sk_name.to_string());
                }
                if t_info.get("TargetType").and_then(Value::as_str) == Some("AllEnemy") {
                    aoe_keys.insert(sk_name.to_string());
                }
            }
        }
    }

    let mut skills = FxHashMap::default();
    let mut skills_by_key = FxHashMap::default();
    let m_skills = tables.monster_skill_rows().unwrap();
    if let Some(sids) = mrow.get("SkillList").and_then(Value::as_array) {
        for sid_v in sids {
            let sid = unwrap_excel_i64(Some(sid_v), 0);
            let Some(srow) = m_skills.get(&sid) else {
                continue;
            };
            let base_params: Vec<f64> = srow
                .get("ParamList")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(|p| unwrap_excel_f64(Some(p), 0.0)).collect())
                .unwrap_or_default();
            let effective_params = if let Some(ov_vals) = override_map.get(&sid) {
                let mut eff = base_params.clone();
                for (idx, &v) in ov_vals.iter().enumerate() {
                    if idx < eff.len() && v != -1.0 {
                        eff[idx] = v;
                    }
                }
                eff
            } else {
                base_params.clone()
            };
            let tkey = srow
                .get("SkillTriggerKey")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let is_aoe_sk = aoe_keys.contains(&tkey);
            let sk_tt = tinfo_by_key.get(&tkey).cloned().flatten();
            let spec = CompiledMonsterSkillSpec {
                skill_id: sid,
                trigger_key: tkey.clone(),
                damage_type: srow
                    .get("DamageType")
                    .and_then(Value::as_str)
                    .map(|s| s.to_string()),
                attack_type: srow
                    .get("AttackType")
                    .and_then(Value::as_str)
                    .map(|s| s.to_string()),
                sp_hit_base: unwrap_excel_f64(srow.get("SPHitBase"), 0.0),
                base_params,
                effective_params,
                is_passive: tkey.starts_with("Passive"),
                is_blast: !is_aoe_sk && blast_keys.contains(&tkey),
                is_aoe: is_aoe_sk,
                hit_count: 1,
                delay_ratio: unwrap_excel_f64(srow.get("DelayRatio"), 1.0),
                target_type: sk_tt,
            };
            skills.insert(sid, spec.clone());
            if !tkey.is_empty() {
                skills_by_key.insert(tkey, spec);
            }
        }
    }

    let dyn_floats = char_cfg
        .get("DynamicValues")
        .and_then(|d| d.get("Floats"))
        .and_then(Value::as_object);
    let dyn_resolver = |h: i32| -> f64 {
        let Some(df) = dyn_floats else {
            return 0.0;
        };
        let Some(entry) = df.get(&h.to_string()) else {
            return 0.0;
        };
        let Some(ri) = entry.get("ReadInfo") else {
            return 0.0;
        };
        if ri.get("Type").and_then(Value::as_str) == Some("SkillParam") {
            let tkey = ri.get("TriggerKey").and_then(Value::as_str).unwrap_or("");
            let idx = ri.get("Index").and_then(Value::as_i64).unwrap_or(0) as usize;
            if let Some(sk) = skills_by_key.get(tkey) {
                return sk.effective_params.get(idx).copied().unwrap_or(1.0);
            }
        }
        0.0
    };

    let mut phases = Vec::new();
    if let Some(plist) = char_cfg.get("PhaseList").and_then(Value::as_array) {
        if !plist.is_empty() {
            for p_entry in plist {
                let pnum = unwrap_excel_i64(p_entry.get("PhaseNum"), phases.len() as i64 + 1);
                let ratio_mult = p_entry
                    .get("PhaseMaxHPRatio")
                    .map(|v| eval_simple_dynamic_float(v, &dyn_resolver, 1.0))
                    .unwrap_or(1.0);
                let stance_mult = p_entry
                    .get("PhaseStanceRatio")
                    .map(|v| eval_simple_dynamic_float(v, &dyn_resolver, 1.0))
                    .unwrap_or(1.0);
                phases.push(CompiledMonsterPhaseSpec {
                    phase_num: pnum,
                    max_hp_multiplier: ratio_mult,
                    max_hp: hp * ratio_mult,
                    raw_max_hp: raw_hp * ratio_mult,
                    stance_multiplier: stance_mult,
                    max_toughness: toughness * stance_mult,
                });
            }
        }
    }
    if phases.is_empty() {
        phases.push(CompiledMonsterPhaseSpec {
            phase_num: 1,
            max_hp_multiplier: 1.0,
            max_hp: hp,
            raw_max_hp: raw_hp,
            stance_multiplier: 1.0,
            max_toughness: toughness,
        });
    }

    let mut custom_values = FxHashMap::default();
    if let Some(arr) = mrow.get("CustomValues").and_then(Value::as_array) {
        for cv in arr {
            if let Some(k) = cv.get("BFLIFKBEOPJ").and_then(Value::as_str) {
                if let Some(v) = cv.get("MNDFOPKBHKP") {
                    custom_values.insert(k.to_string(), v.clone());
                }
            }
        }
    }
    if let Some(arr) = mrow.get("DynamicValues").and_then(Value::as_array) {
        for dv in arr {
            if let Some(k) = dv.get("BFLIFKBEOPJ").and_then(Value::as_str) {
                if !custom_values.contains_key(k) {
                    let v = unwrap_excel_f64(dv.get("MNDFOPKBHKP"), 0.0);
                    custom_values.insert(k.to_string(), json!(v));
                }
            }
        }
    }

    let mut summon_ids = Vec::new();
    if let Some(arr) = mrow.get("SummonIDList").and_then(Value::as_array) {
        for s_v in arr {
            let sid = unwrap_excel_i64(Some(s_v), 0);
            if sid > 0 && !summon_ids.contains(&sid) {
                summon_ids.push(sid);
            }
        }
    }
    // Preserve CustomValues / DynamicValues array order (matching Python's insertion-ordered dict)
    if let Some(arr) = mrow.get("CustomValues").and_then(Value::as_array) {
        for cv in arr {
            if let Some(k) = cv.get("BFLIFKBEOPJ").and_then(Value::as_str) {
                if k.contains("SummonID") {
                    if let Some(sid) = cv.get("MNDFOPKBHKP").and_then(Value::as_i64) {
                        if sid > 0 && !summon_ids.contains(&sid) {
                            summon_ids.push(sid);
                        }
                    }
                }
            }
        }
    }

    let mut ability_list = Vec::new();
    if let Some(arr) = mrow.get("AbilityNameList").and_then(Value::as_array) {
        for a in arr {
            if let Some(s) = a.as_str() {
                if !s.is_empty() {
                    ability_list.push(s.to_string());
                }
            }
        }
    }
    if let Some(arr) = char_cfg.get("AbilityList").and_then(Value::as_array) {
        for a in arr {
            if let Some(s) = a.as_str() {
                if !s.is_empty() {
                    ability_list.push(s.to_string());
                }
            }
        }
    }

    let custom_value_tags = mrow
        .get("CustomValueTags")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default();

    let mut found_be_ids = Vec::new();
    for ab_n in &ability_list {
        if let Some(ab) = ability_index.get_ability(ab_n) {
            collect_monster_be_ids(ab, &mut found_be_ids);
        }
    }
    let mut monster_bes = Vec::new();
    for bid in found_be_ids {
        if tables
            .battle_events
            .as_ref()
            .is_some_and(|m| m.contains_key(&bid))
        {
            if let Ok(be) = compile_battle_event(tables, bid, Some(&curve)) {
                monster_bes.push(be);
            }
        }
    }

    let seq_raw = mrow
        .get("OverrideAISkillSequence")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .or_else(|| trow.get("AISkillSequence").and_then(Value::as_array));
    let mut override_seq = Vec::new();
    if let Some(arr) = seq_raw {
        for x in arr {
            if let Some(n) = x.as_i64() {
                override_seq.push(n as i32);
            } else if let Some(n) = x.as_f64() {
                override_seq.push(n as i32);
            } else if let Some(s) = x.as_str() {
                if let Ok(n) = s.trim().parse::<i32>() {
                    override_seq.push(n);
                }
            } else if let Some(obj) = x.as_object() {
                for v in obj.values() {
                    if let Some(n) = v.as_i64() {
                        override_seq.push(n as i32);
                        break;
                    } else if let Some(n) = v.as_f64() {
                        override_seq.push(n as i32);
                        break;
                    } else if let Some(s) = v.as_str() {
                        if let Ok(n) = s.trim().parse::<i32>() {
                            override_seq.push(n);
                            break;
                        }
                    }
                }
            }
        }
    }

    let ai_path = mrow
        .get("OverrideAIPath")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| trow.get("AIPath").and_then(Value::as_str))
        .unwrap_or("")
        .to_string();
    let rank = trow
        .get("Rank")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    Ok(CompiledMonsterSpec {
        monster_id,
        monster_template_id: template_id,
        name: tables.get_monster_name(monster_id),
        rank,
        level,
        hard_level_group: hard_group_id,
        elite_group: effective_eg_id,
        initial_delay_ratio,
        initial_distance,
        stance_count: unwrap_excel_i64(trow.get("StanceCount"), 1).max(1),
        hp,
        raw_hp,
        atk,
        def_,
        speed,
        toughness,
        status_probability: curve.status_probability,
        status_resistance: status_res_base + curve.status_resistance,
        weaknesses,
        damage_res,
        debuff_resist,
        max_phase: phases.len(),
        phases,
        skills,
        skills_by_key,
        summon_ids,
        custom_values,
        json_config_path,
        ai_path,
        ability_list,
        battle_events: monster_bes,
        custom_value_tags,
        override_ai_skill_sequence: override_seq,
    })
}

fn collect_monster_be_ids(ab: &Value, out: &mut Vec<i64>) {
    for key in ["OnStart", "OnAdd"] {
        let Some(tasks) = ab.get(key).and_then(Value::as_array) else {
            continue;
        };
        for task in tasks {
            let Some(obj) = task.as_object() else {
                continue;
            };
            let t = obj.get("$type").and_then(Value::as_str).unwrap_or("");
            if t == "RPG.GameCore.PreloadBattleEventByID" {
                if let Some(ids) = obj.get("BattleEventID").and_then(Value::as_array) {
                    for id_v in ids {
                        let bid = unwrap_excel_i64(Some(id_v), 0);
                        if bid > 0 && !out.contains(&bid) {
                            out.push(bid);
                        }
                    }
                }
            } else if t == "RPG.GameCore.CreateBattleEvent" {
                if let Some(ev) = obj.get("EventID") {
                    let bid = unwrap_excel_i64(ev.get("FixedValue").or(Some(ev)), 0);
                    if bid > 0 && !out.contains(&bid) {
                        out.push(bid);
                    }
                }
            }
        }
    }
}

fn collect_summons(
    tables: &mut ExcelTables,
    ability_index: &AbilityIndex,
    monster: &CompiledMonsterSpec,
    level: i64,
    hard_level_group: i64,
    elite_group: Option<i64>,
    prefer_infinite_elite: bool,
    registry: &mut FxHashMap<i64, CompiledMonsterSpec>,
    pools: &mut std::collections::BTreeMap<i64, Value>,
) -> io::Result<()> {
    let mut cand_sids = monster.summon_ids.clone();
    // Pool choices are summon blueprints, not fixed SummonID01/02 slots.
    for (key, value) in &monster.custom_values {
        if !key.ends_with("RandomPoolID") {
            continue;
        }
        let id = unwrap_excel_i64(Some(value), 0);
        if let std::collections::btree_map::Entry::Vacant(entry) = pools.entry(id) {
            let rows = tables.read_excel_rows("MonsterRandomPool.json")?;
            let row = rows.iter().find(|r| r["RandomPoolID"] == id)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("missing monster pool {id}")))?;
            entry.insert(row.clone());
        }
        for field in ["ElitePool", "MinionPool"] {
            if let Some(ids) = pools[&id][field].as_array() {
                for mid in ids {
                    let mid = mid.as_i64().filter(|&n| n > 0).ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, format!("invalid {field} in monster pool {id}"))
                    })?;
                    if !tables.monster_rows().is_some_and(|m| m.contains_key(&mid)) {
                        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("unknown monster {mid} in pool {id}")));
                    }
                    cand_sids.push(mid);
                }
            }
        }
    }
    for v in monster.custom_values.values() {
        if let Some(sid) = v.as_i64() {
            if tables
                .monster_rows()
                .is_some_and(|m| m.contains_key(&sid))
                && !cand_sids.contains(&sid)
            {
                cand_sids.push(sid);
            }
        }
    }
    for sid in cand_sids {
        if !registry.contains_key(&sid)
            && tables
                .monster_rows()
                .is_some_and(|m| m.contains_key(&sid))
        {
            let sm = compile_monster(
                tables,
                ability_index,
                sid,
                level,
                Some(hard_level_group),
                elite_group,
                prefer_infinite_elite,
            )?;
            registry.insert(sid, sm.clone());
            collect_summons(
                tables,
                ability_index,
                &sm,
                level,
                hard_level_group,
                elite_group,
                prefer_infinite_elite,
                registry,
                pools,
            )?;
        }
    }
    Ok(())
}

pub fn resolve_maze_buff_abilities(
    tables: &mut ExcelTables,
    buff_ids: &[i64],
) -> io::Result<Vec<(String, Vec<f64>)>> {
    if buff_ids.is_empty() {
        return Ok(Vec::new());
    }
    tables.ensure_stage_lookup()?;
    let mb = tables.maze_buffs.as_ref().unwrap();
    let amb = tables.avatar_maze_buffs.as_ref().unwrap();
    let mut out = Vec::new();
    for &tid in buff_ids {
        let Some(row) = mb.get(&tid).or_else(|| amb.get(&tid)) else {
            continue;
        };
        let ab_key = row
            .get("InBattleBindingKey")
            .and_then(Value::as_str)
            .unwrap_or("");
        if ab_key.is_empty() {
            continue;
        }
        let params = row
            .get("ParamList")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|p| unwrap_excel_f64(Some(p), 0.0)).collect())
            .unwrap_or_default();
        out.push((ab_key.to_string(), params));
    }
    Ok(out)
}

fn load_stage_affix_abilities(
    tables: &mut ExcelTables,
    stage_id: i64,
    srow: &Value,
) -> io::Result<Vec<(String, Vec<f64>)>> {
    let mut tag_ids: Vec<i64> = Vec::new();
    let mut push_tag = |tid: i64| {
        if tid > 0 && !tag_ids.contains(&tid) {
            tag_ids.push(tid);
        }
    };

    for (fn_name, ev_key, tag_key) in [
        ("ChallengePeakConfig.json", "EventIDList", "TagList"),
        ("ChallengePeakBossConfig.json", "HardEventIDList", "HardTagList"),
    ] {
        let rows = tables.try_read_excel_rows(fn_name).to_vec();
        for row in rows {
            let matched = row
                .get(ev_key)
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|x| unwrap_excel_i64(Some(x), 0) == stage_id));
            if matched {
                if let Some(tlist) = row.get(tag_key).and_then(Value::as_array) {
                    for tid in tlist {
                        push_tag(unwrap_excel_i64(Some(tid), 0));
                    }
                }
            }
        }
    }

    for row in tables
        .try_read_excel_rows("ChallengeStoryMazeConfig.json")
        .to_vec()
    {
        let m1 = row
            .get("EventIDList1")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|x| unwrap_excel_i64(Some(x), 0) == stage_id));
        let m2 = row
            .get("EventIDList2")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|x| unwrap_excel_i64(Some(x), 0) == stage_id));
        if m1 || m2 {
            push_tag(unwrap_excel_i64(row.get("MazeBuffID"), 0));
        }
    }

    let t_rows = tables
        .try_read_excel_rows("ChallengeStoryMazeTierce.json")
        .to_vec();
    let g_rows = if !t_rows.is_empty() {
        tables
            .try_read_excel_rows("ChallengeStoryGroupConfig.json")
            .to_vec()
    } else {
        Vec::new()
    };
    for row in t_rows {
        let m = row
            .get("HFIAAGAKFMD")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|x| unwrap_excel_i64(Some(x), 0) == stage_id));
        if m {
            let tierce_id = unwrap_excel_i64(row.get("PHFMCACHFIJ"), 0);
            if tierce_id > 0 {
                for grow in &g_rows {
                    if unwrap_excel_i64(grow.get("TierceID"), 0) == tierce_id {
                        push_tag(unwrap_excel_i64(grow.get("MazeBuffID"), 0));
                    }
                }
            }
        }
    }

    let boss_rows = tables
        .try_read_excel_rows("ChallengeBossMazeConfig.json")
        .to_vec();
    if !boss_rows.is_empty() {
        let mut boss_by_id = FxHashMap::default();
        for row in &boss_rows {
            let rid = unwrap_excel_i64(row.get("ID"), 0);
            if rid > 0 {
                boss_by_id.insert(rid, row);
            }
            let m1 = row
                .get("EventIDList1")
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|x| unwrap_excel_i64(Some(x), 0) == stage_id));
            let m2 = row
                .get("EventIDList2")
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|x| unwrap_excel_i64(Some(x), 0) == stage_id));
            if m1 || m2 {
                push_tag(unwrap_excel_i64(row.get("MazeBuffID"), 0));
            }
        }
        for brow in tables
            .try_read_excel_rows("ChallengeBossMazeTierce.json")
            .to_vec()
        {
            let m = brow
                .get("HFIAAGAKFMD")
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|x| unwrap_excel_i64(Some(x), 0) == stage_id));
            if m {
                let parent_id = unwrap_excel_i64(brow.get("DLCKKJFMJOB"), 0);
                if let Some(prow) = boss_by_id.get(&parent_id) {
                    push_tag(unwrap_excel_i64(prow.get("MazeBuffID"), 0));
                }
            }
        }
    }

    if let Some(arr) = srow.get("StageConfigData").and_then(Value::as_array) {
        for entry in arr {
            if entry.get("BFLIFKBEOPJ").and_then(Value::as_str) == Some("_BindingMazeBuff") {
                if let Ok(bm_id) = entry
                    .get("MNDFOPKBHKP")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .parse::<i64>()
                {
                    push_tag(bm_id);
                }
            }
        }
    }

    resolve_maze_buff_abilities(tables, &tag_ids)
}

pub fn resolve_stage_invasion(
    tables: &mut ExcelTables,
    stage_id: i64,
) -> Option<StageInvasionInfo> {
    let cfg_rows = tables.try_read_excel_rows("StageInvasionConfig.json").to_vec();
    let matched = cfg_rows
        .into_iter()
        .find(|r| unwrap_excel_i64(r.get("StageID"), 0) == stage_id)?;
    let inv_id = unwrap_excel_i64(matched.get("InvasionID"), 0);
    let mut maze_buff_id = 0;
    for brow in tables.try_read_excel_rows("StageInvasionBuff.json") {
        if unwrap_excel_i64(brow.get("InvasionID"), 0) == inv_id {
            maze_buff_id = unwrap_excel_i64(brow.get("MazeBuffID"), 0);
            break;
        }
    }
    let mut monster_params = Vec::new();
    for prow in tables.try_read_excel_rows("StageMonsterInvasionParam.json") {
        if unwrap_excel_i64(prow.get("InvasionID"), 0) == inv_id {
            monster_params = prow
                .get("ParamList")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(|p| unwrap_excel_f64(Some(p), 0.0)).collect())
                .unwrap_or_default();
            break;
        }
    }
    let mut monster_rules = FxHashMap::default();
    if let Some(arr) = matched.get("MonsterInvasionList").and_then(Value::as_array) {
        for item in arr {
            let mid = unwrap_excel_i64(item.get("DBLDCKODNEN"), 0);
            let pat: Vec<bool> = item
                .get("LMEBOHHDIAG")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(|x| unwrap_excel_i64(Some(x), 0) != 0).collect())
                .unwrap_or_default();
            if mid > 0 {
                monster_rules.insert(mid, pat);
            }
        }
    }
    Some(StageInvasionInfo {
        invasion_id: inv_id,
        maze_buff_id,
        monster_params,
        monster_rules,
    })
}

/// Return selectable stage buff IDs (e.g. the 3-choice buffs in PF / AS / Peak Boss) for `stage_id`.
pub fn resolve_selectable_stage_buffs(tables: &mut ExcelTables, stage_id: i64) -> Vec<i64> {
    if stage_id <= 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut push_id = |id: i64| {
        if id > 0 && !out.contains(&id) {
            out.push(id);
        }
    };

    // 1. Pure Fiction (PF): ChallengeStoryMazeConfig.GroupID -> ChallengeStoryGroupExtra.BuffList
    let mut pf_group_id: Option<i64> = None;
    for row in tables.try_read_excel_rows("ChallengeStoryMazeConfig.json") {
        let m1 = row
            .get("EventIDList1")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|x| unwrap_excel_i64(Some(x), 0) == stage_id));
        let m2 = row
            .get("EventIDList2")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|x| unwrap_excel_i64(Some(x), 0) == stage_id));
        if m1 || m2 {
            let gid = unwrap_excel_i64(row.get("GroupID"), 0);
            if gid > 0 {
                pf_group_id = Some(gid);
                break;
            }
        }
    }
    if let Some(gid) = pf_group_id {
        for grow in tables.try_read_excel_rows("ChallengeStoryGroupExtra.json") {
            if unwrap_excel_i64(grow.get("GroupID"), 0) == gid {
                if let Some(arr) = grow.get("BuffList").and_then(Value::as_array) {
                    for x in arr {
                        push_id(unwrap_excel_i64(Some(x), 0));
                    }
                }
                break;
            }
        }
    }

    // 2. Apocalyptic Shadow (AS): ChallengeBossMazeConfig.(GroupID, EventIDList1/2) -> ChallengeBossGroupExtra.BuffList1/2
    let mut as_match: Option<(i64, bool)> = None;
    for row in tables.try_read_excel_rows("ChallengeBossMazeConfig.json") {
        let m1 = row
            .get("EventIDList1")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|x| unwrap_excel_i64(Some(x), 0) == stage_id));
        let m2 = row
            .get("EventIDList2")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|x| unwrap_excel_i64(Some(x), 0) == stage_id));
        if m1 || m2 {
            let gid = unwrap_excel_i64(row.get("GroupID"), 0);
            if gid > 0 {
                as_match = Some((gid, m1));
                break;
            }
        }
    }
    if let Some((gid, is_node1)) = as_match {
        let key = if is_node1 { "BuffList1" } else { "BuffList2" };
        for grow in tables.try_read_excel_rows("ChallengeBossGroupExtra.json") {
            if unwrap_excel_i64(grow.get("GroupID"), 0) == gid {
                if let Some(arr) = grow.get(key).and_then(Value::as_array) {
                    for x in arr {
                        push_id(unwrap_excel_i64(Some(x), 0));
                    }
                }
                break;
            }
        }
    }

    // 3. Peak Boss (AA): ChallengePeakConfig.(EventIDList -> ID) & ChallengePeakBossConfig.(ID/EventIDList/HardEventIDList) -> BuffList
    let mut peak_id: Option<i64> = None;
    for row in tables.try_read_excel_rows("ChallengePeakConfig.json") {
        let matched = row
            .get("EventIDList")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|x| unwrap_excel_i64(Some(x), 0) == stage_id));
        if matched {
            let pid = unwrap_excel_i64(row.get("ID"), 0);
            if pid > 0 {
                peak_id = Some(pid);
                break;
            }
        }
    }
    for row in tables.try_read_excel_rows("ChallengePeakBossConfig.json") {
        let m0 = peak_id.is_some_and(|pid| unwrap_excel_i64(row.get("ID"), 0) == pid);
        let m1 = row
            .get("EventIDList")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|x| unwrap_excel_i64(Some(x), 0) == stage_id));
        let m2 = row
            .get("HardEventIDList")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|x| unwrap_excel_i64(Some(x), 0) == stage_id));
        if m0 || m1 || m2 {
            if let Some(arr) = row.get("BuffList").and_then(Value::as_array) {
                for x in arr {
                    push_id(unwrap_excel_i64(Some(x), 0));
                }
            }
            break;
        }
    }

    out
}

pub fn load_stage(
    tables: &mut ExcelTables,
    ability_index: &AbilityIndex,
    stage_id: i64,
) -> io::Result<CompiledStageSpec> {
    tables.ensure_stage_lookup()?;
    let srow = tables
        .stage_rows()
        .unwrap()
        .get(&stage_id)
        .cloned()
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("StageID {stage_id} not found"),
            )
        })?;

    let level = unwrap_excel_i64(srow.get("Level"), 1);
    let hard_level_group = unwrap_excel_i64(srow.get("HardLevelGroup"), 1);
    let default_elite_group = unwrap_excel_i64(srow.get("EliteGroup"), 0);
    let curve = get_hard_level_curve(tables, hard_level_group, level)?;

    let mut stage_config_data = FxHashMap::default();
    let mut battle_event_ids = Vec::new();
    let mut stage_infinite_group_id = None;
    if let Some(arr) = srow.get("StageConfigData").and_then(Value::as_array) {
        for entry in arr {
            let key = entry
                .get("BFLIFKBEOPJ")
                .and_then(Value::as_str)
                .unwrap_or("");
            let val = entry
                .get("MNDFOPKBHKP")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !key.is_empty() {
                stage_config_data.insert(key.to_string(), val.to_string());
                if key == "_CreateBattleEvent" {
                    for part in val.split(',') {
                        if let Ok(bid) = part.trim().parse::<i64>() {
                            battle_event_ids.push(bid);
                        }
                    }
                } else if key == "_StageInfiniteGroup" {
                    if let Ok(gid) = val.trim().parse::<i64>() {
                        stage_infinite_group_id = Some(gid);
                    }
                }
            }
        }
    }
    let is_elite_battle = stage_config_data
        .get("_IsEliteBattle")
        .is_some_and(|v| v == "1");

    let mut waves = Vec::new();
    let mut summon_monsters = FxHashMap::default();
    let mut monster_random_pools = std::collections::BTreeMap::new();

    let inf_group = stage_infinite_group_id
        .and_then(|gid| tables.infinite_groups.as_ref().unwrap().get(&gid).cloned());
    if let Some(ig) = inf_group {
        let wave_ids: Vec<i64> = ig
            .get("WaveIDList")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|v| unwrap_excel_i64(Some(v), 0)).collect())
            .unwrap_or_default();
        for (w_idx, inf_wave_id) in wave_ids.into_iter().enumerate() {
            let inf_wave = tables
                .infinite_waves
                .as_ref()
                .unwrap()
                .get(&inf_wave_id)
                .cloned()
                .unwrap_or(Value::Null);
            let mg_ids: Vec<i64> = inf_wave
                .get("MonsterGroupIDList")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(|v| unwrap_excel_i64(Some(v), 0)).collect())
                .unwrap_or_default();
            let mut all_m_ids = Vec::new();
            let mut all_compiled = Vec::new();
            let mut wave_summons = FxHashMap::default();
            let mut wave_eg_id = default_elite_group;

            for (idx_mg, mg_id) in mg_ids.iter().enumerate() {
                let mg_row = tables
                    .infinite_monster_groups
                    .as_ref()
                    .unwrap()
                    .get(mg_id)
                    .cloned()
                    .unwrap_or(Value::Null);
                let mg_eg_id = unwrap_excel_i64(mg_row.get("EliteGroup"), default_elite_group);
                if idx_mg == 0 {
                    wave_eg_id = mg_eg_id;
                }
                let mg_m_ids: Vec<i64> = mg_row
                    .get("MonsterList")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().map(|v| unwrap_excel_i64(Some(v), 0)).collect())
                    .unwrap_or_default();
                for mid in mg_m_ids {
                    all_m_ids.push(mid);
                    let cm = compile_monster(
                        tables,
                        ability_index,
                        mid,
                        level,
                        Some(hard_level_group),
                        Some(mg_eg_id),
                        true,
                    )?;
                    collect_summons(
                        tables,
                        ability_index,
                        &cm,
                        level,
                        hard_level_group,
                        Some(mg_eg_id),
                        true,
                        &mut wave_summons,
                        &mut monster_random_pools,
                    )?;
                    all_compiled.push(cm);
                }
            }
            for (sid, sm) in &wave_summons {
                summon_monsters.entry(*sid).or_insert_with(|| sm.clone());
            }
            let wave_ab = inf_wave
                .get("Ability")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let wave_ab_params = inf_wave
                .get("ParamList")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(|p| unwrap_excel_f64(Some(p), 0.0)).collect())
                .unwrap_or_default();
            let clear_prev_ab = inf_wave
                .get("ClearPreviousAbility")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let max_mc = unwrap_excel_i64(inf_wave.get("MaxMonsterCount"), 0);
            let max_tc = unwrap_excel_i64(inf_wave.get("MaxTeammateCount"), 0);
            waves.push(CompiledWaveSpec {
                wave_index: w_idx,
                monster_ids: all_m_ids,
                monsters: all_compiled,
                elite_group: wave_eg_id,
                infinite_wave_id: Some(inf_wave_id),
                max_monster_count: (max_mc > 0).then_some(max_mc),
                max_teammate_count: (max_tc > 0).then_some(max_tc),
                wave_ability: wave_ab,
                wave_ability_params: wave_ab_params,
                clear_previous_ability: clear_prev_ab,
                summon_monsters: wave_summons,
            });
        }
    } else if let Some(wlist) = srow.get("MonsterList").and_then(Value::as_array) {
        for (w_idx, w_val) in wlist.iter().enumerate() {
            let Some(w_obj) = w_val.as_object() else {
                continue;
            };
            let mut keys: Vec<&String> = w_obj
                .keys()
                .filter(|k| k.starts_with("Monster"))
                .collect();
            keys.sort_by_key(|k| {
                k.strip_prefix("Monster")
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(999)
            });
            let m_ids: Vec<i64> = keys
                .into_iter()
                .map(|k| unwrap_excel_i64(w_obj.get(k), 0))
                .filter(|&id| id > 0)
                .collect();
            let mut compiled_monsters = Vec::with_capacity(m_ids.len());
            let mut wave_summons = FxHashMap::default();
            for &mid in &m_ids {
                let cm = compile_monster(
                    tables,
                    ability_index,
                    mid,
                    level,
                    Some(hard_level_group),
                    Some(default_elite_group),
                    false,
                )?;
                collect_summons(
                    tables,
                    ability_index,
                    &cm,
                    level,
                    hard_level_group,
                    Some(default_elite_group),
                    false,
                    &mut wave_summons,
                    &mut monster_random_pools,
                )?;
                compiled_monsters.push(cm);
            }
            for (sid, sm) in &wave_summons {
                summon_monsters.entry(*sid).or_insert_with(|| sm.clone());
            }
            waves.push(CompiledWaveSpec {
                wave_index: w_idx,
                monster_ids: m_ids,
                monsters: compiled_monsters,
                elite_group: default_elite_group,
                infinite_wave_id: None,
                max_monster_count: None,
                max_teammate_count: None,
                wave_ability: None,
                wave_ability_params: Vec::new(),
                clear_previous_ability: false,
                summon_monsters: wave_summons,
            });
        }
    }

    let mut compiled_bes = Vec::new();
    let mut seen_be = FxHashSet::default();
    for bid in battle_event_ids {
        if tables
            .battle_events
            .as_ref()
            .is_some_and(|m| m.contains_key(&bid))
            && seen_be.insert(bid)
        {
            compiled_bes.push(compile_battle_event(tables, bid, Some(&curve))?);
        }
    }
    for w in &waves {
        for m in &w.monsters {
            for be in &m.battle_events {
                if seen_be.insert(be.battle_event_id) {
                    compiled_bes.push(be.clone());
                }
            }
        }
    }

    let stage_affix_abilities = load_stage_affix_abilities(tables, stage_id, &srow)?;
    let challenge_mode = tables.detect_challenge_mode(stage_id);
    let has_cycle_aha_extra_turn = compiled_bes.iter().any(|be| {
        be.ability_list.iter().any(|ab_name| {
            ability_index
                .abilities
                .get(ab_name)
                .map(|ab| value_contains_str(ab, "Elation_StartElationTime"))
                .unwrap_or(false)
        })
    });

    Ok(CompiledStageSpec {
        stage_id,
        stage_type: srow
            .get("StageType")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        level,
        hard_level_group,
        default_elite_group,
        hard_level_curve: curve,
        is_elite_battle,
        stage_infinite_group_id,
        stage_config_data,
        waves,
        battle_events: compiled_bes,
        summon_monsters,
        monster_random_pools,
        stage_affix_abilities,
        challenge_mode,
        has_cycle_aha_extra_turn,
    })
}

fn value_contains_str(v: &Value, needle: &str) -> bool {
    match v {
        Value::String(s) => s.contains(needle),
        Value::Array(arr) => arr.iter().any(|x| value_contains_str(x, needle)),
        Value::Object(obj) => obj.values().any(|x| value_contains_str(x, needle)),
        _ => false,
    }
}

// Recognize the complete 4.8 input, not a monster, stage, skill name or desired target.
fn verified_hp_shield_ai(tables: &mut ExcelTables, skill: &Value) -> io::Result<bool> {
    const GROUP: &str = "BattleEvent20030_Ultra";
    const PATH: &str = "Config/ConfigAI/ComplexSkillAIGlobalGroup/BattleEvent/Avatar_BattleEvent20030_ComplexSkillAI.json";
    if skill.get("ComplexSkillAI").is_none()
        || skill["UseType"] != "SelectEntity"
        || skill["TargetInfo"] != json!({"TargetType":"EnemySelect","AllowEnemyServant":"Forbidden"})
        || skill["ComplexSkillAI"] != json!({
            "SkillBasicPower":{"Value":90},
            "Groups":[{"$type":"RPG.GameCore.ComplexSkillAIFactorGroupWeight", "GroupName":GROUP}]
        })
        || !tables.has_rel_file(PATH)
    {
        return Ok(false);
    }
    let factor = |prop: &str| json!({
        "Source": {
            "$type":"RPG.GameCore.ComplexSkillAISourcePropertyFormation",
            "ValueList":[{"ValueName":prop,"Property":prop}],
            "Expression":{"IsDynamic":true,"PostfixExpr":{
                "OpCodes":"AQAR", "FixedValues":[], "DynamicHashes":[dotnet_hash(prop)]
            }}
        },
        "Mapper": {
            "$type":"RPG.GameCore.ComplexSkillAIMapperMultiRange",
            "Ranges":[{"ymin":{"Value":1},"xmax":{"Value":100000},"ymax":{"Value":100000}}]
        }
    });
    Ok(tables.read_rel_json(PATH)?["GroupsMap"][GROUP]
        == json!({"Factors":[factor("CurrentHP"),factor("Shield")]}))
}

// A character-only variant gets its Excel metadata from the unique group that owns its entry.
fn skill_variant_owner<'a>(groups: &'a Value, entry: &str) -> Option<&'a str> {
    let mut owners = groups.as_array()?.iter().filter(|group| {
        group["AbilityList"]
            .as_array()
            .is_some_and(|list| list.iter().any(|ab| ab == entry))
    });
    let owner = owners.next()?["Skill"].as_str()?;
    owners.next().is_none().then_some(owner)
}

/// Compile a monster's `ConfigAI` + `ConfigCharacter` + `CompiledMonsterSpec` into the exact
/// JSON string expected by `hsr_kernel::stage::enemy_ai::EnemyAISpec`.
pub fn compile_monster_ai_json(
    tables: &mut ExcelTables,
    ability_index: &AbilityIndex,
    monster: &CompiledMonsterSpec,
) -> io::Result<String> {
    let ai_doc = if monster.ai_path.is_empty() || !tables.has_rel_file(&monster.ai_path) {
        Value::Object(Map::new())
    } else {
        tables.read_rel_json(&monster.ai_path)?.clone()
    };
    let char_cfg = load_char_config_with_parent(tables, &monster.json_config_path)?;

    let mut skill_config = FxHashMap::default();
    if let Some(slist) = char_cfg.get("SkillList").and_then(Value::as_array) {
        for sk_cfg in slist {
            if let Some(sk_n) = sk_cfg.get("Name").and_then(Value::as_str) {
                skill_config.insert(sk_n, sk_cfg);
            }
        }
    }

    let variants = skill_config.iter().filter_map(|(&key, &config)| {
        if monster.skills_by_key.contains_key(key)
            || config["SkillType"] != "Skill"
            || config["UseType"] != "SelectEntity"
            || config.get("UsableConditions").is_some()
            || config.get("ComplexSkillAI").is_some()
            || config["TargetInfo"].as_object()?.len() != 1
            || !matches!(config["TargetInfo"]["TargetType"].as_str()?, "AllEnemy" | "FriendSelect")
        {
            return None;
        }
        let entry = config["EntryAbility"].as_str()?;
        ability_index.get_ability(entry)?;
        let owner = skill_variant_owner(&char_cfg["SkillAbilityList"], entry)?;
        let parent = monster.skills_by_key.get(owner)?;
        (!parent.is_passive).then_some((key, parent))
    });
    let direct = monster
        .skills_by_key
        .iter()
        .map(|(key, sk)| (key.as_str(), sk));
    let mut skills_out = Map::new();
    for (sk_key, sk) in direct.chain(variants) {
        let config = skill_config.get(sk_key).copied().unwrap_or(&Value::Null);
        let entry_ab = config["EntryAbility"].as_str().unwrap_or_default();
        let mut tinfo = if !entry_ab.is_empty() {
            ability_index
                .get_ability(entry_ab)
                .and_then(|ab| ab.get("TargetInfo"))
                .and_then(|ti| ti.get("TargetType"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        } else {
            String::new()
        };
        if tinfo.is_empty() || tinfo == "SkillTargetEntityList" {
            if let Some(target) = config["TargetInfo"]["TargetType"]
                .as_str()
                .or(sk.target_type.as_deref())
            {
                tinfo = target.to_owned();
            }
        }
        let has_dmg = if !entry_ab.is_empty() {
            ability_has_damage(ability_index, entry_ab, &mut FxHashSet::default())
        } else {
            sk.damage_type.is_some()
        };
        let plain_friend_select = is_plain_friend_select_config(config);
        let avoid_self = config["TargetInfo"]["AvoidSelf"] == true;
        let friend_select_caster = plain_friend_select
            && !avoid_self
            && config["TargetInfo"].get("TargetFilter").is_none()
            && tinfo == "Caster";
        skills_out.insert(
            sk_key.to_owned(),
            json!({
                "trigger_key": sk_key,
                "skill_id": sk.skill_id,
                "entry_ability": entry_ab,
                "delay_ratio": sk.delay_ratio,
                "target_type": tinfo,
                "skill_target_type": config["TargetInfo"]["TargetType"].as_str().unwrap_or_default(),
                "allow_enemy_servant": config["TargetInfo"]["AllowEnemyServant"].as_str().unwrap_or_default(),
                "target_filter": config["TargetInfo"].get("TargetFilter"),
                "avoid_self": avoid_self,
                "complex_skill_ai": config.get("ComplexSkillAI"),
                "verified_hp_shield_ai": verified_hp_shield_ai(tables, config)?,
                "plain_friend_select": plain_friend_select,
                "friend_select_caster": friend_select_caster,
                "is_passive": sk.is_passive,
                "has_damage": has_dmg,
                "sp_hit_base": sk.sp_hit_base,
            }),
        );
    }

    let mut decisions_out = Vec::new();
    if let Some(dlist) = ai_doc.get("DecisionList").and_then(Value::as_array) {
        for dec in dlist {
            walk_ai_decision(dec, &[], &mut decisions_out);
        }
    }

    let initial_ai_flag = resolve_initial_ai_flag(monster, &char_cfg, &decisions_out);
    let has_one_more = detect_has_one_more(ability_index, monster, &char_cfg);

    let payload = json!({
        "initial_ai_flag": initial_ai_flag,
        "has_one_more": has_one_more,
        "decisions": decisions_out,
        "skills_by_key": Value::Object(skills_out),
        "override_ai_skill_sequence": monster.override_ai_skill_sequence,
    });
    Ok(payload.to_string())
}

fn parse_custom_ai_flag(v: &Value) -> Option<i32> {
    v.as_i64()
        .or_else(|| {
            v.as_f64()
                .filter(|f| f.is_finite() && f.fract() == 0.0)
                .map(|f| f as i64)
        })
        .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
        .and_then(|n| i32::try_from(n).ok())
}

fn decision_matches_phase_one(dec: &Value) -> bool {
    match dec["phase_condition"].as_i64() {
        None => true,
        Some(p) => match dec["phase_compare_type"].as_str().unwrap_or("Equal") {
            "Equal" => p == 1,
            "GreaterEqual" => 1 >= p,
            "Greater" => 1 > p,
            "LessEqual" => 1 <= p,
            "Less" => 1 < p,
            _ => false,
        },
    }
}

fn predicate_has_negative_ai_flag(pred: &Value) -> bool {
    match pred {
        Value::Object(obj) => {
            if obj.get("$type").and_then(Value::as_str)
                == Some("RPG.GameCore.ByCompareDynamicValue")
                && obj.get("DynamicKey").and_then(|d| {
                    d.get("Value")
                        .and_then(Value::as_str)
                        .or_else(|| d.as_str())
                }) == Some("AIFlag")
                && obj
                    .get("CompareValue")
                    .and_then(|cv| cv.get("FixedValue"))
                    .and_then(|fv| fv.get("Value"))
                    .and_then(Value::as_f64)
                    .is_some_and(|n| n < 0.0)
            {
                return true;
            }
            obj.values().any(predicate_has_negative_ai_flag)
        }
        Value::Array(arr) => arr.iter().any(predicate_has_negative_ai_flag),
        _ => false,
    }
}

fn resolve_initial_ai_flag(
    monster: &CompiledMonsterSpec,
    char_cfg: &Value,
    decisions: &[Value],
) -> i32 {
    if let Some(flag) = monster
        .custom_values
        .get("AIFlag")
        .and_then(parse_custom_ai_flag)
    {
        return flag;
    }
    if let Some(flag) = char_cfg
        .get("CustomValues")
        .and_then(|c| c.get("AIFlag"))
        .and_then(parse_custom_ai_flag)
    {
        return flag;
    }
    let has_negative_flag = decisions.iter().any(|dec| {
        dec["ai_flag_condition"].as_i64().is_some_and(|f| f < 0)
            || dec["condition_predicates"]
                .as_array()
                .is_some_and(|preds| preds.iter().any(predicate_has_negative_ai_flag))
    });
    let first_phase_one_requires_zero = decisions
        .iter()
        .find(|dec| decision_matches_phase_one(dec))
        .is_some_and(|dec| dec["ai_flag_condition"].as_i64() == Some(0));
    if first_phase_one_requires_zero && !has_negative_flag {
        0
    } else {
        1
    }
}

fn is_exact_target_alias(spec: &Value, alias: &str) -> bool {
    spec.as_object().is_some_and(|o| {
        o.len() == 2
            && o.get("$type").and_then(Value::as_str) == Some("RPG.GameCore.TargetAlias")
            && o.get("Alias").and_then(Value::as_str) == Some(alias)
    })
}

fn is_non_empty_name_or_value(v: &Value) -> bool {
    v.as_str().is_some_and(|s| !s.is_empty())
        || v.as_object().is_some_and(|o| {
            o.len() == 1
                && o.get("Value")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
        })
}

fn is_valid_custom_bool_key(v: &Value) -> bool {
    v.as_str().is_some_and(|s| !s.is_empty())
        || v.as_object().is_some_and(|o| {
            o.len() == 1
                && (o
                    .get("Value")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
                    || o.get("Hash")
                        .and_then(Value::as_i64)
                        .is_some_and(|h| i32::try_from(h).is_ok()))
        })
}

fn supported_friend_target_filter_predicate(pred: &Value) -> bool {
    let Some(obj) = pred.as_object() else {
        return false;
    };
    if !obj
        .get("TargetType")
        .is_some_and(|tt| is_exact_target_alias(tt, "ParamEntity"))
    {
        return false;
    }
    match obj.get("$type").and_then(Value::as_str) {
        Some("RPG.GameCore.ByIsContainModifier") => {
            obj.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "$type" | "TargetType" | "ModifierName" | "Inverse"
                )
            }) && obj
                .get("ModifierName")
                .is_some_and(is_non_empty_name_or_value)
                && obj.get("Inverse").is_none_or(Value::is_boolean)
        }
        Some("RPG.GameCore.ByCheckCustomValueBool") => {
            obj.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "$type" | "TargetType" | "Key" | "ExpectedValue" | "Inverse"
                )
            }) && obj.get("Key").is_some_and(is_valid_custom_bool_key)
                && obj.get("ExpectedValue").is_none_or(Value::is_boolean)
                && obj.get("Inverse").is_none_or(Value::is_boolean)
        }
        _ => false,
    }
}

// Only the verified deterministic FriendSelect TargetFilter ASTs; the runtime
// target resolver is permissive on unknown suffixes, steps, and predicates.
fn supported_friend_target_filter(spec: &Value) -> bool {
    if is_exact_target_alias(spec, "Caster") {
        return true;
    }
    let Some(obj) = spec.as_object() else {
        return false;
    };
    if obj.len() != 2
        || obj.get("$type").and_then(Value::as_str) != Some("RPG.GameCore.TargetSequence")
    {
        return false;
    }
    let Some(steps) = obj.get("Sequence").and_then(Value::as_array) else {
        return false;
    };
    let [step0, step1] = steps.as_slice() else {
        return false;
    };
    is_exact_target_alias(step0, "AllDarkTeam")
        && step1.as_object().is_some_and(|o| {
            o.len() == 2
                && o.get("$type").and_then(Value::as_str) == Some("RPG.GameCore.TargetFilter")
                && o.get("Predicate")
                    .is_some_and(supported_friend_target_filter_predicate)
        })
}

fn is_plain_friend_select_config(config: &Value) -> bool {
    if config["UseType"] != "SelectEntity"
        || config.get("UsableConditions").is_some()
        || config.get("ComplexSkillAI").is_some()
        || config.get("ComplexSkillAIPreCheck").is_some()
    {
        return false;
    }
    let Some(ti) = config["TargetInfo"].as_object() else {
        return false;
    };
    ti.get("TargetType").and_then(Value::as_str) == Some("FriendSelect")
        && ti.keys().all(|k| {
            matches!(
                k.as_str(),
                "TargetType" | "AvoidSelf" | "TargetFilter" | "IsDynamicTarget"
            )
        })
        && ti.get("AvoidSelf").is_none_or(Value::is_boolean)
        && ti.get("IsDynamicTarget").is_none_or(Value::is_boolean)
        && ti
            .get("TargetFilter")
            .is_none_or(supported_friend_target_filter)
}

fn ability_has_damage(
    ability_index: &AbilityIndex,
    ab_name: &str,
    seen: &mut FxHashSet<String>,
) -> bool {
    if ab_name.is_empty() || !seen.insert(ab_name.to_string()) {
        return false;
    }
    let Some(ab_doc) = ability_index.get_ability(ab_name) else {
        return false;
    };
    if value_contains_str(ab_doc, "RPG.GameCore.DamageByAttackProperty") {
        return true;
    }
    let mut refs = Vec::new();
    if let Some(on_start) = ab_doc.get("OnStart") {
        find_trigger_abilities(on_start, &mut refs);
    }
    refs.into_iter()
        .any(|r| ability_has_damage(ability_index, &r, seen))
}

fn find_trigger_abilities(node: &Value, out: &mut Vec<String>) {
    match node {
        Value::Object(obj) => {
            if obj.get("$type").and_then(Value::as_str) == Some("RPG.GameCore.TriggerAbility") {
                if let Some(an) = obj.get("AbilityName") {
                    let s = an
                        .get("Value")
                        .and_then(Value::as_str)
                        .or_else(|| an.as_str())
                        .unwrap_or("");
                    if !s.is_empty() && !s.contains("Camera") {
                        out.push(s.to_string());
                    }
                }
            }
            for v in obj.values() {
                find_trigger_abilities(v, out);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                find_trigger_abilities(item, out);
            }
        }
        _ => {}
    }
}

fn detect_has_one_more(
    ability_index: &AbilityIndex,
    monster: &CompiledMonsterSpec,
    char_cfg: &Value,
) -> bool {
    if !matches!(
        monster.rank.as_str(),
        "Elite" | "LittleBoss" | "Boss" | "BigBoss"
    ) {
        return false;
    }
    let mut q: VecDeque<String> = VecDeque::new();
    if let Some(arr) = char_cfg.get("SkillList").and_then(Value::as_array) {
        for sk in arr {
            let is_passive = sk
                .get("UseType")
                .and_then(Value::as_str)
                .is_some_and(|u| u == "Passive")
                || sk
                    .get("SkillType")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s == "Passive");
            if is_passive {
                if let Some(ea) = sk.get("EntryAbility").and_then(Value::as_str) {
                    if !ea.is_empty() {
                        q.push_back(ea.to_string());
                    }
                }
            }
        }
    }
    if q.is_empty() {
        for a in &monster.ability_list {
            if !a.contains("_Insert") && !a.contains("Phase02") {
                q.push_back(a.clone());
            }
        }
    }
    let mut seen = FxHashSet::default();
    let mut resolved = false;
    while let Some(ab_n) = q.pop_front() {
        if ab_n.is_empty() || !seen.insert(ab_n.clone()) {
            continue;
        }
        let Some(ab_d) = ability_index.get_ability(&ab_n) else {
            continue;
        };
        resolved = true;
        if let Some(on_start) = ab_d.get("OnStart") {
            if scan_one_more(on_start, &seen, &mut q) {
                return true;
            }
        }
    }
    if resolved {
        false
    } else {
        matches!(monster.rank.as_str(), "Elite" | "Boss" | "BigBoss")
    }
}

fn scan_one_more(node: &Value, seen: &FxHashSet<String>, q: &mut VecDeque<String>) -> bool {
    match node {
        Value::String(s) => s == "OneMorePerTurn",
        Value::Object(obj) => {
            let nt = obj.get("$type").and_then(Value::as_str).unwrap_or("");
            // Conditional branches (PredicateTaskList / Retarget) are evaluated at runtime by the VM;
            // do not statically assume OneMorePerTurn from guarded branches (e.g. template-ID or phase-2 checks).
            if matches!(
                nt,
                "RPG.GameCore.PredicateTaskList"
                    | "RPG.GameCore.Retarget"
                    | "RPG.GameCore.RemoveModifier"
            ) {
                return false;
            }
            if nt == "RPG.GameCore.TriggerAbility" {
                if let Some(an) = obj.get("AbilityName") {
                    let av = an
                        .get("Value")
                        .and_then(Value::as_str)
                        .or_else(|| an.as_str())
                        .unwrap_or("");
                    if !av.is_empty() && !seen.contains(av) {
                        q.push_back(av.to_string());
                    }
                }
            } else if nt == "RPG.GameCore.TriggerParallelAbility" {
                if let Some(arr) = obj.get("ParallelAbilityList").and_then(Value::as_array) {
                    for pe in arr {
                        if let Some(an) = pe.get("AbilityName") {
                            let av = an
                                .get("Value")
                                .and_then(Value::as_str)
                                .or_else(|| an.as_str())
                                .unwrap_or("");
                            if !av.is_empty() && !seen.contains(av) {
                                q.push_back(av.to_string());
                            }
                        }
                    }
                }
            }
            obj.values().any(|v| scan_one_more(v, seen, q))
        }
        Value::Array(arr) => arr.iter().any(|x| scan_one_more(x, seen, q)),
        _ => false,
    }
}

fn walk_ai_decision(node: &Value, inherited_axes: &[Value], out: &mut Vec<Value>) {
    let Some(obj) = node.as_object() else {
        return;
    };
    let dt = obj.get("$type").and_then(Value::as_str).unwrap_or("");
    let is_group = dt.contains("Stepper")
        || (obj.get("DecisionList").is_some_and(Value::is_array) && !obj.contains_key("RootTask"));
    if is_group {
        let mut next_axes = inherited_axes.to_vec();
        if let Some(arr) = obj.get("ConsiderAxisList").and_then(Value::as_array) {
            for ax in arr {
                if ax.is_object() {
                    next_axes.push(ax.clone());
                }
            }
        }
        if let Some(dlist) = obj.get("DecisionList").and_then(Value::as_array) {
            for sub in dlist {
                walk_ai_decision(sub, &next_axes, out);
            }
        }
        return;
    }

    let root_task = obj
        .get("RootTask")
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    let mut use_skills = Vec::new();
    let mut next_flags = Vec::new();
    extract_use_skills_and_flag(&root_task, &mut use_skills, &mut next_flags);

    let own_axes: Vec<Value> = obj
        .get("ConsiderAxisList")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter(|x| x.is_object()).cloned().collect())
        .unwrap_or_default();
    let mut all_axes = inherited_axes.to_vec();
    all_axes.extend(own_axes.iter().cloned());

    let mut phase_conds: Vec<(String, i64)> = Vec::new();
    let mut flag_conds: Vec<i64> = Vec::new();
    let mut cond_preds: Vec<Value> = Vec::new();
    let mut usability_axes: Vec<Value> = Vec::new();
    let mut axis_scores: Vec<f64> = Vec::new();

    for ax in &all_axes {
        if let Some(pred) = ax.get("Predicate").filter(|p| p.is_object()) {
            cond_preds.push(pred.clone());
            if ax["$type"] == "RPG.GameCore.CheckPredicateAxis"
                && ax.as_object().is_some_and(|fields| {
                    fields
                        .keys()
                        .all(|k| matches!(k.as_str(), "$type" | "Predicate" | "SuccessScore"))
                })
            {
                extract_axis_conditions(pred, &mut phase_conds, &mut flag_conds);
            }
        }
        if ax.get("$type").and_then(Value::as_str) == Some("RPG.GameCore.CheckSkillUsabilityAxis") {
            if let Some(sk_nm) = ax.get("SkillName").and_then(Value::as_str) {
                let init_cd = unwrap_excel_i64(ax.get("InitialCD"), 0);
                let cd = unwrap_excel_i64(ax.get("CD"), 0);
                let cs = unwrap_excel_f64(ax.get("CheckScore"), 0.1);
                usability_axes.push(json!({
                    "skill_name": sk_nm,
                    "initial_cd": init_cd,
                    "cd": cd,
                    "check_score": cs,
                }));
            }
        }
    }
    for ax in &own_axes {
        if let Some(ss) = ax.get("SuccessScore").filter(|v| v.is_object()) {
            axis_scores.push(unwrap_excel_f64(Some(ss), 1.0));
        }
    }
    if axis_scores.is_empty() {
        for ax in inherited_axes {
            if let Some(ss) = ax.get("SuccessScore").filter(|v| v.is_object()) {
                axis_scores.push(unwrap_excel_f64(Some(ss), 1.0));
            }
        }
    }
    if axis_scores.is_empty() {
        for ua in &usability_axes {
            if let Some(cs) = ua.get("check_score").and_then(Value::as_f64) {
                axis_scores.push(cs);
            }
        }
    }
    let success_score = axis_scores.into_iter().fold(f64::NEG_INFINITY, f64::max);
    let success_score = if success_score.is_finite() {
        success_score
    } else {
        1.0
    };

    out.push(json!({
        "decision_name": obj.get("DecisionName").and_then(Value::as_str).unwrap_or(""),
        "phase_condition": phase_conds.first().map(|p| p.1),
        "phase_compare_type": phase_conds.first().map(|p| p.0.as_str()).unwrap_or("Equal"),
        "ai_flag_condition": flag_conds.first().copied(),
        "next_ai_flag": next_flags.last().copied().flatten(),
        "use_skills": use_skills,
        "condition_predicates": cond_preds,
        "root_task": root_task,
        "success_score": success_score,
        "usability_axes": usability_axes,
    }));
}

fn is_ai_flag_dynamic_key(obj: &Map<String, Value>) -> bool {
    let Some(dk) = obj.get("DynamicKey").or_else(|| obj.get("Key")) else {
        return false;
    };
    let h_aiflag = dotnet_hash("AIFlag");
    match dk {
        Value::Number(n) => n.as_i64().map(|x| x as i32) == Some(h_aiflag),
        Value::String(s) => s == "AIFlag",
        Value::Object(m) => {
            if let Some(h) = m.get("Hash").and_then(Value::as_i64) {
                return h as i32 == h_aiflag;
            }
            let name = m
                .get("Value")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    m.get("RawString")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                });
            name == Some("AIFlag")
        }
        _ => false,
    }
}

fn writes_caster_entity_dynamic(obj: &Map<String, Value>) -> bool {
    let target_ok = obj.get("TargetType").is_none_or(|tt| {
        tt.get("Alias").and_then(Value::as_str) == Some("Caster")
            && tt
                .get("$type")
                .is_none_or(|ty| ty == "RPG.GameCore.TargetAlias")
    });
    let scope_ok = obj
        .get("ContextScope")
        .and_then(Value::as_str)
        .is_none_or(|s| matches!(s, "" | "TargetEntity" | "ContextCaster" | "ContextOwner"));
    target_ok && scope_ok
}

fn extract_static_dynamic_flag_value(obj: &Map<String, Value>) -> Option<i32> {
    let to_i32 = |f: f64| {
        f.is_finite()
            .then(|| f.round() as i64)
            .and_then(|n| i32::try_from(n).ok())
    };
    // HSR omits default ResetValue=0 on DefineDynamicValue (and vm/executor.rs defaults
    // omitted Value/ResetValue to 0.0 for both DefineDynamicValue and SetDynamicValue).
    let Some(val_spec) = obj.get("Value").or_else(|| obj.get("ResetValue")) else {
        return Some(0);
    };
    match val_spec {
        Value::Null => Some(0),
        Value::Number(n) => n.as_f64().and_then(to_i32),
        Value::Bool(b) => Some(i32::from(*b)),
        Value::String(s) => s.parse::<f64>().ok().and_then(to_i32),
        Value::Object(vs) => {
            if vs
                .get("IsDynamic")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                return None;
            }
            if let Some(fv) = vs.get("FixedValue") {
                return match fv {
                    Value::Null => Some(0),
                    Value::Number(n) => n.as_f64().and_then(to_i32),
                    Value::Object(fv_obj) => match fv_obj.get("Value") {
                        None | Some(Value::Null) => Some(0),
                        Some(v) => v.as_f64().and_then(to_i32),
                    },
                    _ => None,
                };
            }
            if let Some(v) = vs.get("Value") {
                return match v {
                    Value::Null => Some(0),
                    Value::Number(n) => n.as_f64().and_then(to_i32),
                    _ => None,
                };
            }
            if vs.contains_key("PostfixExpr") || vs.contains_key("DynamicKey") {
                return None;
            }
            Some(0)
        }
        _ => None,
    }
}

fn extract_use_skills_and_flag(
    node: &Value,
    use_skills: &mut Vec<String>,
    next_flags: &mut Vec<Option<i32>>,
) {
    match node {
        Value::Array(arr) => {
            for item in arr {
                extract_use_skills_and_flag(item, use_skills, next_flags);
            }
        }
        Value::Object(obj) => {
            let t = obj.get("$type").and_then(Value::as_str).unwrap_or("");
            if t == "RPG.GameCore.UseSkill" {
                if let Some(sk) = obj.get("SkillName").and_then(Value::as_str) {
                    if !sk.is_empty() {
                        use_skills.push(sk.to_string());
                    }
                }
                return;
            } else if matches!(
                t,
                "RPG.GameCore.DefineDynamicValue" | "RPG.GameCore.SetDynamicValue"
            ) && is_ai_flag_dynamic_key(obj)
                && writes_caster_entity_dynamic(obj)
            {
                next_flags.push(extract_static_dynamic_flag_value(obj));
            }
            for (k, v) in obj {
                if k != "$type" {
                    extract_use_skills_and_flag(v, use_skills, next_flags);
                }
            }
        }
        _ => {}
    }
}

fn extract_axis_conditions(
    pred: &Value,
    phase_conds: &mut Vec<(String, i64)>,
    flag_conds: &mut Vec<i64>,
) {
    // A prefilter must be necessary: never lift one arm of ByAny, a negation, or another target.
    let Some(obj) = pred.as_object() else { return };
    if obj.contains_key("Inverse") {
        return;
    }
    let kind = pred["$type"].as_str().unwrap_or_default();
    if kind == "RPG.GameCore.ByAnd" && obj.len() == 2 {
        if let Some(items) = pred["PredicateList"].as_array() {
            for item in items {
                extract_axis_conditions(item, phase_conds, flag_conds);
            }
        }
        return;
    }
    let target = obj.get("TargetType");
    if target.is_some_and(|t| *t != json!({"$type":"RPG.GameCore.TargetAlias", "Alias":"Caster"})) {
        return;
    }
    let fields = obj.len() - usize::from(target.is_some());
    let value = &pred["CompareValue"];
    let Some(n) = value["FixedValue"]["Value"].as_i64() else {
        return;
    };
    if i32::try_from(n).is_err() || *value != json!({"IsDynamic":false,"FixedValue":{"Value":n}}) {
        return;
    }
    let cmp = pred["CompareType"].as_str().unwrap_or_default();
    match kind {
        "RPG.GameCore.ByCompareMonsterPhase"
            if fields == 3
                && matches!(
                    cmp,
                    "Equal" | "GreaterEqual" | "Greater" | "LessEqual" | "Less"
                ) =>
        {
            phase_conds.push((cmp.to_string(), n));
        }
        "RPG.GameCore.ByCompareDynamicValue"
            if fields == 5
                && cmp == "Equal"
                && pred["ContextScope"] == "TargetEntity"
                && pred["DynamicKey"]["Value"] == "AIFlag" =>
        {
            flag_conds.push(n);
        }
        _ => {}
    }
}

/// Collect monster blueprint extras (`char_cfg`, `passive_start_abilities`, `initial_dynamics`).
pub fn collect_monster_blueprint_extras(
    tables: &mut ExcelTables,
    monster: &CompiledMonsterSpec,
) -> io::Result<(Value, Vec<String>, FxHashMap<i32, f64>)> {
    let char_cfg = load_char_config_with_parent(tables, &monster.json_config_path)?;
    let mut passive_starts = Vec::new();
    if let Some(slist) = char_cfg.get("SkillList").and_then(Value::as_array) {
        for sk_cfg in slist {
            let entry = sk_cfg
                .get("EntryAbility")
                .and_then(Value::as_str)
                .unwrap_or("");
            if entry.is_empty() {
                continue;
            }
            let stype = sk_cfg.get("SkillType").and_then(Value::as_str).unwrap_or("");
            let utype = sk_cfg.get("UseType").and_then(Value::as_str).unwrap_or("");
            if stype == "Passive" || utype == "Passive" {
                if !passive_starts.contains(&entry.to_string()) {
                    passive_starts.push(entry.to_string());
                }
            }
        }
    }

    let mut init_dyns = FxHashMap::default();
    if let Some(cvals) = char_cfg.get("CustomValues").and_then(Value::as_object) {
        for (ck, cv) in cvals {
            if ck == "AIFlag" {
                continue;
            }
            if let Some(n) = cv.as_f64() {
                init_dyns.insert(dotnet_hash(ck), n);
            }
        }
    }
    if let Some(floats) = char_cfg
        .get("DynamicValues")
        .and_then(|d| d.get("Floats"))
        .and_then(Value::as_object)
    {
        let cvals = char_cfg.get("CustomValues").and_then(Value::as_object);
        if monster.max_phase > 1 {
            for pf in [
                "ChangePhase",
                "InsertCheck",
                "PhaseInsertCheck",
                "ChangePhaseCheck",
            ] {
                let h_pf = dotnet_hash(pf);
                let has_cv = cvals.is_some_and(|c| c.contains_key(pf));
                if floats.contains_key(&h_pf.to_string()) && !has_cv {
                    init_dyns.entry(h_pf).or_insert(1.0);
                }
            }
        }
        for key in ["Phase_Flag", "AIFlag_IF"] {
            let h = dotnet_hash(key);
            let h_str = h.to_string();
            let has_cv = cvals.is_some_and(|c| c.contains_key(key))
                || monster.custom_values.contains_key(key)
                || monster.custom_values.contains_key(&h_str);
            if floats.contains_key(&h_str) && !has_cv {
                init_dyns.entry(h).or_insert(1.0);
            }
        }
        for (h_str, entry) in floats {
            let Ok(h) = h_str.parse::<i32>() else {
                continue;
            };
            let Some(ri) = entry.get("ReadInfo") else {
                continue;
            };
            if ri.get("Type").and_then(Value::as_str) != Some("SkillParam") {
                continue;
            }
            let tkey = ri.get("TriggerKey").and_then(Value::as_str).unwrap_or("");
            let idx = ri.get("Index").and_then(Value::as_i64).unwrap_or(0) as usize;
            if let Some(sk) = monster.skills_by_key.get(tkey) {
                if let Some(&val) = sk.effective_params.get(idx) {
                    init_dyns.insert(h, val);
                }
            }
        }
    }
    for (ck, cv) in &monster.custom_values {
        if ck == "AIFlag" {
            continue;
        }
        if let Some(n) = cv.as_f64() {
            let ki = ck.parse::<i32>().unwrap_or_else(|_| dotnet_hash(ck));
            init_dyns.insert(ki, n);
        }
    }
    for (idx, &sid) in monster.summon_ids.iter().enumerate() {
        let one_based = idx + 1;
        init_dyns
            .entry(dotnet_hash(&format!("SummonID{one_based:02}")))
            .or_insert(sid as f64);
        init_dyns
            .entry(dotnet_hash(&format!("_SummonID{one_based:02}")))
            .or_insert(sid as f64);
        init_dyns
            .entry(dotnet_hash(&format!("SummonEliteID_{one_based}")))
            .or_insert(sid as f64);
    }

    Ok((char_cfg, passive_starts, init_dyns))
}

/// Normalize element name helper re-export for convenience.
#[inline]
pub fn normalize_elem(raw: &str) -> &'static str {
    normalize_element(raw)
}

#[allow(dead_code)]
fn _unused(_p: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    #[ignore = "requires fixed 4.8.0 tables from prepare-axis480.sh"]
    fn challenge_rules_480_distinguish_tierce_group_and_node() {
        let root = std::env::var_os("HSR_AXIS_DATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480"));
        let mut tables = ExcelTables::new(root);
        let index = AbilityIndex::default();
        let mut stage = load_stage(&mut tables, &index, 30128121).unwrap();
        let moc = load_challenge_rules(&mut tables, &stage, 1038, false).unwrap();
        assert_eq!(
            (moc.maze_id, moc.cycle_limit, moc.node),
            (5712, Some(30), 1)
        );
        assert_eq!(moc.stage_ids, [30128121, 30128122]);
        assert_eq!(moc.battle_event_id, Some(30151));
        assert!(moc.validate_selection(Some(3111083)).is_err());
        assert!(load_challenge_rules(&mut tables, &stage, 1037, false).is_err());
        moc.decorate_stage(&mut stage).unwrap();
        moc.decorate_stage(&mut stage).unwrap();
        assert_eq!(
            stage.battle_events[0]
                .ability_list
                .iter()
                .filter(|a| { a.as_str() == "BattleEventAbility_ChallengeTurnLimit" })
                .count(),
            1
        );
        let third = load_stage(&mut tables, &index, 30128123).unwrap();
        assert!(load_challenge_rules(&mut tables, &third, 1038, false).is_err());
        let tierce = load_challenge_rules(&mut tables, &third, 1038, true).unwrap();
        assert_eq!((tierce.node, tierce.cycle_limit), (3, Some(45)));
        assert_eq!(tierce.tierce_target.unwrap().threshold, Some(33));
        assert_eq!(tierce.targets[2].threshold, None);
        let first = load_stage(&mut tables, &index, 420594).unwrap();
        for (group_id, maze_id) in [(3023, 30234), (3024, 30244)] {
            let shadow = load_challenge_rules(&mut tables, &first, group_id, false).unwrap();
            assert_eq!(shadow.maze_id, maze_id);
            assert_eq!(shadow.environment_buff_id, 3110019);
            assert_eq!(shadow.selectable_buff_ids, [3111083, 3111084, 3111080]);
            assert!(shadow.validate_selection(Some(3111083)).is_ok());
            assert!(shadow.validate_selection(Some(3111092)).is_err());
            let scoring = shadow.scoring.unwrap();
            assert_eq!(
                (scoring.hp_cap, scoring.delay_cap, scoring.max_delay_slice),
                (2000, 2000, 2000)
            );
        }
        let last = load_stage(&mut tables, &index, 420614).unwrap();
        assert!(load_challenge_rules(&mut tables, &last, 3024, false).is_err());
        let shadow = load_challenge_rules(&mut tables, &last, 3024, true).unwrap();
        assert_eq!(shadow.stage_ids, [420594, 420604, 420614]);
        assert_eq!(shadow.selectable_buff_ids, [3111089, 3111093, 3111068]);
        assert_eq!(shadow.tierce_target.unwrap().threshold, Some(10200));
    }

    #[test]
    #[ignore = "requires fixed 4.8.0 tables from prepare-axis480.sh"]
    fn peak_rules_follow_480_stage_binding_not_shared_boss_id() {
        let root = std::env::var_os("HSR_AXIS_DATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480"));
        let mut tables = ExcelTables::new(root);
        let index = AbilityIndex::default();
        let hard = load_stage(&mut tables, &index, 30512022).unwrap();
        let rules = load_peak_rules(&mut tables, &hard).unwrap();
        assert_eq!(
            (rules.group_id, rules.level_id, rules.tier),
            (12, 1204, PeakTier::Extreme)
        );
        assert_eq!(rules.knight_ids, [1201, 1202, 1203]);
        assert_eq!(rules.knight_cycle_limit, 7);
        assert_eq!((hard.level, hard.waves[0].elite_group), (120, 169));
        assert_eq!(rules.final_wave, [(503501202, 3)]);
        assert_eq!(rules.tag_buff_ids, [3033094, 3033052, 3033072]);
        assert_eq!(rules.selectable_buff_ids, [3033096, 3033060, 3033066]);
        assert!(rules.validate_selection(Some(3033096)).is_ok());
        assert!(rules.validate_selection(Some(3033094)).is_err());
        assert!(rules.validate_selection(None).is_err());
        assert_eq!(
            (
                rules.battle_event_id,
                rules.cycle_limit,
                rules.rage_window_cycles
            ),
            (30504, 3, 0)
        );
        assert!(!rules.reset_cycle_gauge_on_wave_switch);
        assert_eq!(
            rules.targets,
            [ChallengeTarget {
                id: 3007,
                condition: ChallengeCondition::TurnsAtMost,
                threshold: Some(2)
            }]
        );
        let normal = load_stage(&mut tables, &index, 30512021).unwrap();
        let king = load_peak_rules(&mut tables, &normal).unwrap();
        assert_eq!(
            (normal.level, normal.waves[0].elite_group, king.tier),
            (100, 369, PeakTier::King)
        );
        assert_eq!(king.final_wave, rules.final_wave);
        assert_eq!(king.tag_buff_ids, [3033093, 3033051]);
        assert_eq!(king.selectable_buff_ids, rules.selectable_buff_ids);
        assert_eq!(
            (
                king.battle_event_id,
                king.cycle_limit,
                king.rage_window_cycles
            ),
            (30503, 7, 4)
        );
        assert_eq!(
            king.targets.iter().map(|t| t.threshold).collect::<Vec<_>>(),
            [Some(6), Some(4), Some(2)]
        );
        for (stage_id, wave_count) in [(30512011, 2), (30512012, 3), (30512013, 2)] {
            let stage = load_stage(&mut tables, &index, stage_id).unwrap();
            let knight = load_peak_rules(&mut tables, &stage).unwrap();
            assert_eq!(
                (knight.tier, knight.wave_count),
                (PeakTier::Knight, wave_count)
            );
            assert_eq!(
                knight.targets[2].condition,
                ChallengeCondition::DeathsAtMost
            );
            assert!(knight.validate_selection(None).is_ok());
            assert!(knight.validate_selection(Some(3033096)).is_err());
        }
        tables
            .battle_events
            .as_mut()
            .unwrap()
            .get_mut(&30504)
            .unwrap()["ParamList"][2] = Value::Null;
        assert!(load_peak_rules(&mut tables, &hard).is_err());
    }

    #[test]
    fn test_resolve_selectable_stage_buffs_peak_normal() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("data")
            .join("TurnBasedGameData");
        if !root.join("ExcelOutput").is_dir() {
            return;
        }
        let mut tables = ExcelTables::new(&root);
        let buffs = resolve_selectable_stage_buffs(&mut tables, 30510021);
        assert_eq!(buffs, vec![3033082, 3033083, 3033084]);
    }

    #[test]
    fn ai_prefilter_only_extracts_required_caster_conditions() {
        let flag = |n: i64| {
            json!({
                "$type": "RPG.GameCore.ByCompareDynamicValue", "ContextScope": "TargetEntity",
                "DynamicKey": {"Value": "AIFlag"}, "CompareType": "Equal",
                "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": n}}
            })
        };
        let phase = json!({
            "$type": "RPG.GameCore.ByCompareMonsterPhase", "CompareType": "Equal",
            "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
        });
        // Monster_W2_Xuanlu_00_AI_IF:56–97. Flag 3 must reach the full predicate too.
        let either = json!({"$type":"RPG.GameCore.ByAny", "PredicateList":[flag(1), flag(3)]});
        let mut decision = Vec::new();
        walk_ai_decision(
            &json!({"RootTask":{}, "ConsiderAxisList":[
                {"$type":"RPG.GameCore.CheckPredicateAxis", "Predicate": either},
                {"$type":"RPG.GameCore.CheckPredicateAxis", "Inverse":true, "Predicate":flag(2)}
            ]}),
            &[json!({"$type":"RPG.GameCore.CheckPredicateAxis",
                "Predicate":{"$type":"RPG.GameCore.ByAnd", "PredicateList":[phase]}})],
            &mut decision,
        );
        assert_eq!(decision[0]["phase_condition"], 1);
        assert_eq!(decision[0]["ai_flag_condition"], Value::Null);
        assert_eq!(decision[0]["condition_predicates"][1], either);

        let mut phases = Vec::new();
        let mut flags = Vec::new();
        let mut other = phase.clone();
        other["TargetType"] = json!({"$type":"RPG.GameCore.TargetAlias", "Alias":"PartEntity0"});
        let mut scoped = flag(2);
        scoped["ContextScope"] = json!("ContextTaskTemplate");
        let mut inverse = flag(4);
        inverse["Inverse"] = json!(true);
        let mut local = flag(5);
        local["DynamicKey"]["Value"] = json!("Monster_XP_Elite02_00_AIFlag");
        let mut dynamic = flag(7);
        dynamic["CompareValue"]["PostfixExpr"] = json!({});
        for pred in [
            other,
            scoped,
            inverse,
            local,
            dynamic,
            json!({"$type":"RPG.GameCore.ByNot", "Predicate":flag(2)}),
            json!({"$type":"RPG.GameCore.ByAnd", "Inverse":true, "PredicateList":[phase]}),
            json!({"$type":"RPG.GameCore.ByAnd", "PredicateList":[flag(6), either]}),
        ] {
            extract_axis_conditions(&pred, &mut phases, &mut flags);
        }
        assert!(phases.is_empty());
        assert_eq!(flags, [6]);
    }

    #[test]
    fn skill_variant_owner_rejects_missing_or_ambiguous_entries() {
        let groups = json!([
            {"Skill":"A", "AbilityList":["one", "shared"]},
            {"Skill":"B", "AbilityList":["shared"]}
        ]);
        assert_eq!(skill_variant_owner(&groups, "one"), Some("A"));
        assert_eq!(skill_variant_owner(&groups, "shared"), None);
        assert_eq!(skill_variant_owner(&groups, "missing"), None);
    }

    #[test]
    #[ignore = "requires fixed 4.8.0 tables from prepare-axis480.sh"]
    fn gluttony_ai_variants_use_their_own_entry_and_bound_excel_skill() {
        let root = std::env::var_os("HSR_AXIS_DATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480"));
        let mut tables = ExcelTables::new(root);
        let mut index = AbilityIndex::default();
        let path = "Config/ConfigAbility/Monster/Monster_W5_Gluttony_01_Ability.json";
        index.ingest_json_value(path, tables.read_rel_json(path).unwrap());
        let stage = load_stage(&mut tables, &index, 30512022).unwrap();
        let king = stage.waves[0]
            .monsters
            .iter()
            .find(|m| m.monster_id == 503501202)
            .unwrap();
        let ai = compile_monster_ai_json(&mut tables, &index, king).unwrap();
        let ai: Value = serde_json::from_str(&ai).unwrap();
        let rows = &ai["skills_by_key"];
        let attack = &rows["Skill092"];
        assert_eq!(
            attack["entry_ability"],
            "Monster_W5_Gluttony_01_Skill012_Phase01"
        );
        assert_eq!(attack["target_type"], "AllEnemy");
        assert_eq!(attack["skill_id"], 503501211);
        assert_eq!(attack["sp_hit_base"], 10.0);
        assert_eq!(attack["has_damage"], true);
        let charge = &rows["Skill102"];
        assert_eq!(
            charge["entry_ability"],
            "Monster_W5_Gluttony_01_Skill022_Phase01"
        );
        assert_eq!(charge["skill_target_type"], "FriendSelect");
        assert_eq!(charge["plain_friend_select"], true);
        assert_eq!(charge["friend_select_caster"], true);
        assert_eq!(charge["skill_id"], 503501212);
        assert_eq!(charge["delay_ratio"], 1.0);
        let (_, _, dyns) = collect_monster_blueprint_extras(&mut tables, king).unwrap();
        assert_eq!(dyns[&-2072376638], 4.5); // Skill09[1] after 503501202 override
        assert_eq!(dyns[&-1083274558], 50.0); // Skill10[2]
    }

    #[test]
    fn test_passive_start_abilities_excludes_active_skills_named_passiveskill() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("data")
            .join("TurnBasedGameData");
        if !root.join("ExcelOutput").is_dir() {
            return;
        }
        let mut loader = crate::GameDataLoader::new(&root);
        let stage = loader.load_stage(1052086).unwrap();
        let boss = &stage.waves[0].monsters[0];
        let (_cfg, passive_starts, _dyns) =
            collect_monster_blueprint_extras(&mut loader.tables, boss).unwrap();
        assert!(
            passive_starts
                .iter()
                .any(|a| a == "Monster_W4_IronTombCore_00_PassiveSkillInitiate"),
            "expected PassiveSkillInitiate in {passive_starts:?}"
        );
        assert!(
            !passive_starts
                .iter()
                .any(|a| a == "Monster_W4_IronTombCore_00_PassiveSkill_Insert"),
            "active Skill named PassiveSkillInsert must not auto-start: {passive_starts:?}"
        );
        let part = stage.waves[0]
            .summon_monsters
            .get(&4032060)
            .expect("missing body part 4032060");
        let (_pcfg, part_passives, _pdyns) =
            collect_monster_blueprint_extras(&mut loader.tables, part).unwrap();
        assert!(
            !part_passives
                .iter()
                .any(|a| a == "Monster_W4_IronTombCorePart_00_PassiveSkill02_Insert"),
            "active Skill named PassiveSkill02 must not auto-start: {part_passives:?}"
        );
    }

    #[test]
    fn friend_select_target_info_whitelist_and_fail_closed() {
        let filter_seq = json!({
            "$type": "RPG.GameCore.TargetSequence",
            "Sequence": [
                {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
                {
                    "$type": "RPG.GameCore.TargetFilter",
                    "Predicate": {
                        "$type": "RPG.GameCore.ByIsContainModifier",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                        "ModifierName": {"Value": "Test_Boss_Passive"}
                    }
                }
            ]
        });
        let filter_custom_bool = json!({
            "$type": "RPG.GameCore.TargetSequence",
            "Sequence": [
                {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
                {
                    "$type": "RPG.GameCore.TargetFilter",
                    "Predicate": {
                        "$type": "RPG.GameCore.ByCheckCustomValueBool",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                        "Key": {"Hash": -635409194}
                    }
                }
            ]
        });
        let filter_caster = json!({"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"});

        // All 4 supported monster FriendSelect TargetInfo shapes pass.
        for cfg in [
            json!({"UseType": "SelectEntity", "TargetInfo": {"TargetType": "FriendSelect"}}),
            json!({"UseType": "SelectEntity", "TargetInfo": {"TargetType": "FriendSelect", "AvoidSelf": true}}),
            json!({"UseType": "SelectEntity", "TargetInfo": {"TargetType": "FriendSelect", "AvoidSelf": false}}),
            json!({"UseType": "SelectEntity", "TargetInfo": {"TargetType": "FriendSelect", "IsDynamicTarget": true}}),
            json!({"UseType": "SelectEntity", "TargetInfo": {"TargetType": "FriendSelect", "TargetFilter": filter_seq}}),
            json!({"UseType": "SelectEntity", "TargetInfo": {"TargetType": "FriendSelect", "TargetFilter": filter_custom_bool}}),
            json!({"UseType": "SelectEntity", "TargetInfo": {"TargetType": "FriendSelect", "TargetFilter": filter_caster}}),
            json!({"UseType": "SelectEntity", "TargetInfo": {"TargetType": "FriendSelect", "AvoidSelf": true, "IsDynamicTarget": true, "TargetFilter": filter_seq}}),
        ] {
            assert!(
                is_plain_friend_select_config(&cfg),
                "expected valid FriendSelect config to pass: {cfg}"
            );
        }

        // Unknown keys, wrong value types, unverified TargetFilter ASTs, ComplexSkillAI,
        // ComplexSkillAIPreCheck, UsableConditions (including null), and non-SelectEntity fail closed.
        let with_filter = |f: Value| json!({"UseType": "SelectEntity", "TargetInfo": {"TargetType": "FriendSelect", "TargetFilter": f}});
        for bad in [
            json!({"UseType": "SelectEntity", "TargetInfo": {"TargetType": "FriendSelect", "UnknownRule": true}}),
            json!({"UseType": "SelectEntity", "TargetInfo": {"TargetType": "FriendSelect", "AllowFriendServant": "Forbidden"}}),
            json!({"UseType": "SelectEntity", "TargetInfo": {"TargetType": "FriendSelect", "AliveState": "AliveOrLimbo"}}),
            json!({"UseType": "SelectEntity", "TargetInfo": {"TargetType": "FriendSelect", "AvoidSelf": "true"}}),
            json!({"UseType": "SelectEntity", "TargetInfo": {"TargetType": "FriendSelect", "IsDynamicTarget": 1}}),
            with_filter(json!("Caster")),
            with_filter(json!({})),
            with_filter(json!({"$type": "RPG.GameCore.UnknownTargetType"})),
            with_filter(
                json!({"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam.UnknownSuffix"}),
            ),
            with_filter(json!({"$type": "RPG.GameCore.TargetAlias", "Alias": "RandomEnemy"})),
            with_filter(
                json!({"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster", "Extra": true}),
            ),
            with_filter(json!({"$type": "RPG.GameCore.TargetSequence", "Sequence": [
                {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
                {"$type": "RPG.GameCore.TargetShuffle"}
            ]})),
            with_filter(json!({"$type": "RPG.GameCore.TargetSequence", "Sequence": [
                {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam.UnknownSuffix"},
                {"$type": "RPG.GameCore.TargetFilter", "Predicate": {
                    "$type": "RPG.GameCore.ByIsContainModifier",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                    "ModifierName": {"Value": "Test_Boss_Passive"}
                }}
            ]})),
            with_filter(json!({"$type": "RPG.GameCore.TargetSequence", "Sequence": [
                {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
                {"$type": "RPG.GameCore.TargetFilter", "Predicate": {
                    "$type": "RPG.GameCore.ByRandomChance",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                    "Chance": 0.5
                }}
            ]})),
            with_filter(json!({"$type": "RPG.GameCore.TargetSequence", "Sequence": [
                {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
                {"$type": "RPG.GameCore.TargetFilter", "Predicate": {
                    "$type": "RPG.GameCore.ByUnknownPredicate",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"}
                }}
            ]})),
            with_filter(json!({"$type": "RPG.GameCore.TargetSequence", "Sequence": [
                {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
                {"$type": "RPG.GameCore.TargetFilter", "Predicate": {
                    "$type": "RPG.GameCore.ByIsContainModifier",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                    "ModifierName": {"Value": "Test_Boss_Passive"},
                    "ExtraField": true
                }}
            ]})),
            with_filter(json!({"$type": "RPG.GameCore.TargetSequence", "Sequence": [
                {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
                {"$type": "RPG.GameCore.TargetFilter", "Predicate": {
                    "$type": "RPG.GameCore.ByIsContainModifier",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                    "ModifierName": {"Value": "Test_Boss_Passive"}
                }}
            ]})),
            with_filter(json!({"$type": "RPG.GameCore.TargetSequence", "Sequence": [
                {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
                {"$type": "RPG.GameCore.TargetFilter", "Predicate": {
                    "$type": "RPG.GameCore.ByCheckCustomValueBool",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                    "Key": {"Hash": 3000000000i64}
                }}
            ]})),
            with_filter(json!({"$type": "RPG.GameCore.TargetSequence", "Sequence": [
                {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
                {"$type": "RPG.GameCore.TargetFilter", "Predicate": {
                    "$type": "RPG.GameCore.ByIsContainModifier",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                    "ModifierName": {"Value": "Test_Boss_Passive"}
                }},
                {"$type": "RPG.GameCore.TargetTake", "Count": {"IsDynamic": false, "FixedValue": {"Value": 1}}}
            ]})),
            json!({"UseType": "SelectEntity", "TargetInfo": {"TargetType": "FriendSelect"}, "ComplexSkillAI": {"Groups": []}}),
            json!({"UseType": "SelectEntity", "TargetInfo": {"TargetType": "FriendSelect"}, "ComplexSkillAI": null}),
            json!({"UseType": "SelectEntity", "TargetInfo": {"TargetType": "FriendSelect"}, "ComplexSkillAIPreCheck": {}}),
            json!({"UseType": "SelectEntity", "TargetInfo": {"TargetType": "FriendSelect"}, "UsableConditions": []}),
            json!({"UseType": "SelectEntity", "TargetInfo": {"TargetType": "FriendSelect"}, "UsableConditions": null}),
            json!({"UseType": "Passive", "TargetInfo": {"TargetType": "FriendSelect"}}),
            json!({"TargetInfo": {"TargetType": "FriendSelect"}}),
            json!({"UseType": "SelectEntity", "TargetInfo": {"TargetType": "EnemySelect"}}),
            json!({"UseType": "SelectEntity", "TargetInfo": {"TargetType": "AllTeamMember"}}),
        ] {
            assert!(
                !is_plain_friend_select_config(&bad),
                "expected unsupported FriendSelect config to fail closed: {bad}"
            );
        }

        // End-to-end compile_monster_ai_json check via in-memory store.
        let mut store = crate::MemoryDataStore::new();
        store.insert_json(
            "Config/ConfigAI/Test_FriendSelect_AI.json",
            json!({"DecisionList": []}),
        );
        store.insert_json(
            "Config/ConfigCharacter/Monster/Test_FriendSelect_Config.json",
            json!({
                "SkillList": [
                    {
                        "Name": "Skill01",
                        "UseType": "SelectEntity",
                        "TargetInfo": {"TargetType": "FriendSelect", "TargetFilter": filter_seq},
                        "EntryAbility": "Test_Skill01"
                    },
                    {
                        "Name": "Skill02",
                        "UseType": "SelectEntity",
                        "TargetInfo": {"TargetType": "FriendSelect", "AvoidSelf": true},
                        "EntryAbility": "Test_Skill02"
                    },
                    {
                        "Name": "Skill03",
                        "UseType": "SelectEntity",
                        "TargetInfo": {"TargetType": "FriendSelect", "IsDynamicTarget": true},
                        "EntryAbility": "Test_Skill03"
                    },
                    {
                        "Name": "Skill04",
                        "UseType": "SelectEntity",
                        "TargetInfo": {"TargetType": "FriendSelect", "UnknownRule": true},
                        "EntryAbility": "Test_Skill04"
                    },
                    {
                        "Name": "Skill05",
                        "UseType": "SelectEntity",
                        "TargetInfo": {"TargetType": "FriendSelect"},
                        "ComplexSkillAI": {"Groups": []},
                        "EntryAbility": "Test_Skill05"
                    },
                    {
                        "Name": "Skill06",
                        "UseType": "SelectEntity",
                        "TargetInfo": {"TargetType": "FriendSelect", "AvoidSelf": true},
                        "EntryAbility": "Test_Skill03"
                    },
                    {
                        "Name": "Skill07",
                        "UseType": "SelectEntity",
                        "TargetInfo": {"TargetType": "FriendSelect", "TargetFilter": filter_seq},
                        "EntryAbility": "Test_Skill03"
                    }
                ]
            }),
        );
        let mut tables = ExcelTables::from_memory(store);
        let mut index = AbilityIndex::default();
        index.ingest_json_value(
            "test_abilities.json",
            &json!({
                "AbilityList": [
                    {"Name": "Test_Skill01", "TargetInfo": {"TargetType": "SkillTargetEntityList"}},
                    {"Name": "Test_Skill02", "TargetInfo": {"TargetType": "SkillTargetEntityList"}},
                    {"Name": "Test_Skill03", "TargetInfo": {"TargetType": "Caster"}},
                    {"Name": "Test_Skill04", "TargetInfo": {"TargetType": "Caster"}},
                    {"Name": "Test_Skill05", "TargetInfo": {"TargetType": "SkillTargetEntityList"}}
                ]
            }),
        );
        let mut monster = CompiledMonsterSpec {
            monster_id: 9999001,
            monster_template_id: 9999001,
            name: "TestFriendSelect".into(),
            rank: "Minion".into(),
            level: 80,
            hard_level_group: 1,
            elite_group: 1,
            initial_delay_ratio: 1.0,
            initial_distance: 10000.0,
            stance_count: 1,
            hp: 1000.0,
            raw_hp: 1000.0,
            atk: 100.0,
            def_: 200.0,
            speed: 100.0,
            toughness: 30.0,
            status_probability: 0.0,
            status_resistance: 0.0,
            weaknesses: Vec::new(),
            damage_res: FxHashMap::default(),
            debuff_resist: FxHashMap::default(),
            max_phase: 1,
            phases: Vec::new(),
            skills: FxHashMap::default(),
            skills_by_key: FxHashMap::default(),
            summon_ids: Vec::new(),
            custom_values: FxHashMap::default(),
            json_config_path: "Config/ConfigCharacter/Monster/Test_FriendSelect_Config.json".into(),
            ai_path: "Config/ConfigAI/Test_FriendSelect_AI.json".into(),
            ability_list: Vec::new(),
            battle_events: Vec::new(),
            custom_value_tags: Vec::new(),
            override_ai_skill_sequence: Vec::new(),
        };
        for (i, key) in [
            "Skill01", "Skill02", "Skill03", "Skill04", "Skill05", "Skill06", "Skill07",
        ]
        .into_iter()
        .enumerate()
        {
            monster.skills_by_key.insert(
                key.into(),
                CompiledMonsterSkillSpec {
                    skill_id: 99990010 + i as i64,
                    trigger_key: key.into(),
                    damage_type: None,
                    attack_type: None,
                    sp_hit_base: 0.0,
                    base_params: Vec::new(),
                    effective_params: Vec::new(),
                    is_passive: false,
                    is_blast: false,
                    is_aoe: false,
                    hit_count: 1,
                    delay_ratio: 1.0,
                    target_type: None,
                },
            );
        }
        let compiled = compile_monster_ai_json(&mut tables, &index, &monster).unwrap();
        let compiled: Value = serde_json::from_str(&compiled).unwrap();
        let rows = &compiled["skills_by_key"];
        assert_eq!(rows["Skill01"]["plain_friend_select"], true);
        assert_eq!(rows["Skill01"]["friend_select_caster"], false);
        assert_eq!(rows["Skill01"]["target_filter"], filter_seq);
        assert_eq!(rows["Skill02"]["plain_friend_select"], true);
        assert_eq!(rows["Skill02"]["avoid_self"], true);
        assert_eq!(rows["Skill03"]["plain_friend_select"], true);
        assert_eq!(rows["Skill03"]["friend_select_caster"], true);
        assert_eq!(rows["Skill04"]["plain_friend_select"], false);
        assert_eq!(rows["Skill04"]["friend_select_caster"], false);
        assert_eq!(rows["Skill05"]["plain_friend_select"], false);
        assert_eq!(rows["Skill05"]["friend_select_caster"], false);
        // AvoidSelf: true or TargetFilter with Caster EntryAbility must NOT emit friend_select_caster: true.
        assert_eq!(rows["Skill06"]["plain_friend_select"], true);
        assert_eq!(rows["Skill06"]["avoid_self"], true);
        assert_eq!(rows["Skill06"]["friend_select_caster"], false);
        assert_eq!(rows["Skill07"]["plain_friend_select"], true);
        assert_eq!(rows["Skill07"]["friend_select_caster"], false);
    }

    #[test]
    #[ignore = "requires fixed 4.8.0 tables from prepare-axis480.sh"]
    fn ripper_part_and_xuanlu_twig_friend_select_compile_with_filters() {
        let root = std::env::var_os("HSR_AXIS_DATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480")
            });
        let mut tables = ExcelTables::new(root);
        let mut index = AbilityIndex::default();
        for path in [
            "Config/ConfigAbility/Monster/Monster_W5_RipperPart_00_Ability.json",
            "Config/ConfigAbility/Monster/Monster_W2_Xuanlu_02_Ability.json",
        ] {
            index.ingest_json_value(path, tables.read_rel_json(path).unwrap());
        }

        // Stage 30506021 Wave 3 summon 5022010 (RipperPart Skill01: TargetFilter on Ripper passive)
        let stage_ripper = load_stage(&mut tables, &index, 30506021).unwrap();
        let ripper_part = stage_ripper
            .summon_monsters
            .get(&5022010)
            .expect("missing RipperPart summon 5022010 in stage 30506021");
        let ai_ripper: Value = serde_json::from_str(
            &compile_monster_ai_json(&mut tables, &index, ripper_part).unwrap(),
        )
        .unwrap();
        let rp_s1 = &ai_ripper["skills_by_key"]["Skill01"];
        assert_eq!(rp_s1["skill_target_type"], "FriendSelect");
        assert_eq!(rp_s1["plain_friend_select"], true);
        assert_eq!(rp_s1["friend_select_caster"], false);
        assert_eq!(
            rp_s1["target_filter"]["Sequence"][1]["Predicate"]["ModifierName"]["Value"],
            "Monster_W5_Ripper_00_Passive"
        );

        // Stage 420502 summon 202208202 (Xuanlu Twig Skill02 TargetFilter=Caster, Skill01 TargetFilter=Xuanlu tag)
        let stage_xuanlu = load_stage(&mut tables, &index, 420502).unwrap();
        let twig = stage_xuanlu
            .summon_monsters
            .get(&202208202)
            .expect("missing Xuanlu twig summon 202208202 in stage 420502");
        let ai_twig: Value =
            serde_json::from_str(&compile_monster_ai_json(&mut tables, &index, twig).unwrap())
                .unwrap();
        let twig_s2 = &ai_twig["skills_by_key"]["Skill02"];
        assert_eq!(twig_s2["skill_target_type"], "FriendSelect");
        assert_eq!(twig_s2["plain_friend_select"], true);
        assert_eq!(twig_s2["friend_select_caster"], false);
        assert_eq!(
            twig_s2["target_filter"],
            json!({"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"})
        );
        let twig_s1 = &ai_twig["skills_by_key"]["Skill01"];
        assert_eq!(twig_s1["skill_target_type"], "FriendSelect");
        assert_eq!(twig_s1["plain_friend_select"], true);
        assert_eq!(
            twig_s1["target_filter"]["Sequence"][1]["Predicate"]["Key"]["Hash"],
            -635409194
        );
    }

    #[test]
    fn synthetic_initial_ai_flag_phase_flag_ai_flag_if_and_summon_elite_seeding() {
        let eq_flag = |flag: i64| {
            json!({
                "$type": "RPG.GameCore.ByCompareDynamicValue",
                "DynamicKey": {"Value": "AIFlag"},
                "ContextScope": "TargetEntity",
                "CompareType": "Equal",
                "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": flag}}
            })
        };
        let eq_phase = |phase: i64| {
            json!({
                "$type": "RPG.GameCore.ByCompareMonsterPhase",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                "CompareType": "Equal",
                "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": phase}}
            })
        };
        let decision = |name: &str, phase: Option<i64>, flag: i64| {
            let mut preds = vec![eq_flag(flag)];
            if let Some(p) = phase {
                preds.push(eq_phase(p));
            }
            json!({
                "$type": "RPG.GameCore.AIDecisionConfig",
                "DecisionName": name,
                "RootTask": {"TaskList": []},
                "ConsiderAxisList": [{
                    "$type": "RPG.GameCore.CheckPredicateAxis",
                    "Predicate": {
                        "$type": "RPG.GameCore.ByAnd",
                        "PredicateList": preds
                    }
                }]
            })
        };

        let h_phase_flag = dotnet_hash("Phase_Flag");
        let h_ai_flag_if = dotnet_hash("AIFlag_IF");
        let mut store = crate::MemoryDataStore::new();
        // AI 1: Huanlong-like — first Phase-1 decision requires AIFlag == 0, no negative flags.
        store.insert_json(
            "Config/ConfigAI/Test_ZeroFirst_AI.json",
            json!({"DecisionList": [
                decision("Phase2Only", Some(2), 1),
                decision("Decision00", Some(1), 0),
                decision("Decision01", Some(1), 1)
            ]}),
        );
        // AI 2: Vtuber-like — has AIFlag == 0 later and negative AIFlag == -1.
        store.insert_json(
            "Config/ConfigAI/Test_VtuberLike_AI.json",
            json!({"DecisionList": [
                decision("DecA", Some(1), 2),
                decision("DecB", Some(1), 1),
                decision("DecNeg", Some(1), -1),
                decision("DecZero", Some(1), 0)
            ]}),
        );
        // AI 3: first Phase-1 decision checks 0, but another decision checks negative AIFlag in ByAny.
        store.insert_json(
            "Config/ConfigAI/Test_ZeroWithNeg_AI.json",
            json!({"DecisionList": [
                decision("Decision00", Some(1), 0),
                {
                    "$type": "RPG.GameCore.AIDecisionConfig",
                    "DecisionName": "NegAny",
                    "RootTask": {"TaskList": []},
                    "ConsiderAxisList": [{
                        "$type": "RPG.GameCore.CheckPredicateAxis",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByAny",
                            "PredicateList": [eq_flag(-1), eq_flag(2)]
                        }
                    }]
                }
            ]}),
        );
        // AI 4: Phase-2-only AIFlag == 0 before Phase-1 AIFlag == 1.
        store.insert_json(
            "Config/ConfigAI/Test_Phase2Zero_AI.json",
            json!({"DecisionList": [
                decision("P2Zero", Some(2), 0),
                decision("P1One", Some(1), 1)
            ]}),
        );
        store.insert_json(
            "Config/ConfigCharacter/Monster/Test_NoCv_Config.json",
            json!({
                "DynamicValues": {
                    "Floats": {
                        h_phase_flag.to_string(): {"ReadInfo": {"Type": "None", "Index": 0}},
                        h_ai_flag_if.to_string(): {"ReadInfo": {"Type": "None", "Index": 0}}
                    }
                }
            }),
        );
        store.insert_json(
            "Config/ConfigCharacter/Monster/Test_ExplicitCv_Config.json",
            json!({
                "CustomValues": {
                    "AIFlag": 1,
                    "Phase_Flag": 0,
                    "AIFlag_IF": 2,
                    "SummonEliteID_2": 7777
                },
                "DynamicValues": {
                    "Floats": {
                        h_phase_flag.to_string(): {"ReadInfo": {"Type": "None", "Index": 0}},
                        h_ai_flag_if.to_string(): {"ReadInfo": {"Type": "None", "Index": 0}}
                    }
                }
            }),
        );
        store.insert_json(
            "Config/ConfigCharacter/Monster/Test_EmptyFloats_Config.json",
            json!({"DynamicValues": {"Floats": {}}}),
        );

        let mut tables = ExcelTables::from_memory(store);
        let index = AbilityIndex::default();
        let make_monster = |cfg_path: &str, ai_path: &str| CompiledMonsterSpec {
            monster_id: 9999100,
            monster_template_id: 9999100,
            name: "TestInit".into(),
            rank: "Elite".into(),
            level: 80,
            hard_level_group: 1,
            elite_group: 1,
            initial_delay_ratio: 1.0,
            initial_distance: 10000.0,
            stance_count: 1,
            hp: 1000.0,
            raw_hp: 1000.0,
            atk: 100.0,
            def_: 200.0,
            speed: 100.0,
            toughness: 30.0,
            status_probability: 0.0,
            status_resistance: 0.0,
            weaknesses: Vec::new(),
            damage_res: FxHashMap::default(),
            debuff_resist: FxHashMap::default(),
            max_phase: 1,
            phases: Vec::new(),
            skills: FxHashMap::default(),
            skills_by_key: FxHashMap::default(),
            summon_ids: Vec::new(),
            custom_values: FxHashMap::default(),
            json_config_path: cfg_path.into(),
            ai_path: ai_path.into(),
            ability_list: Vec::new(),
            battle_events: Vec::new(),
            custom_value_tags: Vec::new(),
            override_ai_skill_sequence: Vec::new(),
        };

        let ai_flag_of = |tables: &mut ExcelTables, m: &CompiledMonsterSpec| -> i64 {
            let compiled: Value =
                serde_json::from_str(&compile_monster_ai_json(tables, &index, m).unwrap()).unwrap();
            compiled["initial_ai_flag"].as_i64().unwrap()
        };

        // 1. initial_ai_flag inference and precedence
        let m_zero = make_monster(
            "Config/ConfigCharacter/Monster/Test_NoCv_Config.json",
            "Config/ConfigAI/Test_ZeroFirst_AI.json",
        );
        assert_eq!(ai_flag_of(&mut tables, &m_zero), 0);

        let m_vtuber = make_monster(
            "Config/ConfigCharacter/Monster/Test_NoCv_Config.json",
            "Config/ConfigAI/Test_VtuberLike_AI.json",
        );
        assert_eq!(ai_flag_of(&mut tables, &m_vtuber), 1);

        let m_zero_neg = make_monster(
            "Config/ConfigCharacter/Monster/Test_NoCv_Config.json",
            "Config/ConfigAI/Test_ZeroWithNeg_AI.json",
        );
        assert_eq!(ai_flag_of(&mut tables, &m_zero_neg), 1);

        let m_p2_zero = make_monster(
            "Config/ConfigCharacter/Monster/Test_NoCv_Config.json",
            "Config/ConfigAI/Test_Phase2Zero_AI.json",
        );
        assert_eq!(ai_flag_of(&mut tables, &m_p2_zero), 1);

        let mut m_override = make_monster(
            "Config/ConfigCharacter/Monster/Test_ExplicitCv_Config.json",
            "Config/ConfigAI/Test_ZeroFirst_AI.json",
        );
        // char_cfg CustomValues.AIFlag = 1 wins over inferred 0
        assert_eq!(ai_flag_of(&mut tables, &m_override), 1);
        // monster.custom_values.AIFlag = 3 wins over char_cfg CustomValues.AIFlag = 1
        m_override.custom_values.insert("AIFlag".into(), json!(3));
        assert_eq!(ai_flag_of(&mut tables, &m_override), 3);
        // float representation (e.g. from MonsterConfig.DynamicValues) is also honored
        m_override.custom_values.insert("AIFlag".into(), json!(0.0));
        assert_eq!(ai_flag_of(&mut tables, &m_override), 0);

        // 2. Phase_Flag, AIFlag_IF, and SummonEliteID_{1..N} seeding
        let mut m_seed = m_zero.clone();
        m_seed.summon_ids = vec![800302201, 800301201, 300301401, 301301201];
        let (_, _, dyns) = collect_monster_blueprint_extras(&mut tables, &m_seed).unwrap();
        assert_eq!(dyns.get(&h_phase_flag), Some(&1.0));
        assert_eq!(dyns.get(&h_ai_flag_if), Some(&1.0));
        assert_eq!(
            dyns.get(&dotnet_hash("SummonEliteID_1")),
            Some(&800302201.0)
        );
        assert_eq!(
            dyns.get(&dotnet_hash("SummonEliteID_2")),
            Some(&800301201.0)
        );
        assert_eq!(
            dyns.get(&dotnet_hash("SummonEliteID_3")),
            Some(&300301401.0)
        );
        assert_eq!(
            dyns.get(&dotnet_hash("SummonEliteID_4")),
            Some(&301301201.0)
        );

        // Explicit char_cfg and monster CustomValues must NOT be overwritten
        let mut m_explicit = make_monster(
            "Config/ConfigCharacter/Monster/Test_ExplicitCv_Config.json",
            "Config/ConfigAI/Test_ZeroFirst_AI.json",
        );
        m_explicit.summon_ids = vec![800302201, 800301201];
        let (_, _, dyns_cv) = collect_monster_blueprint_extras(&mut tables, &m_explicit).unwrap();
        assert_eq!(dyns_cv.get(&h_phase_flag), Some(&0.0));
        assert_eq!(dyns_cv.get(&h_ai_flag_if), Some(&2.0));
        assert_eq!(
            dyns_cv.get(&dotnet_hash("SummonEliteID_1")),
            Some(&800302201.0)
        );
        assert_eq!(dyns_cv.get(&dotnet_hash("SummonEliteID_2")), Some(&7777.0));

        // Monster-level custom_values override for Phase_Flag = 0.0 is also preserved
        let mut m_monster_cv = m_zero.clone();
        m_monster_cv
            .custom_values
            .insert("Phase_Flag".into(), json!(0.0));
        let (_, _, dyns_mcv) =
            collect_monster_blueprint_extras(&mut tables, &m_monster_cv).unwrap();
        assert_eq!(dyns_mcv.get(&h_phase_flag), Some(&0.0));
        assert_eq!(dyns_mcv.get(&h_ai_flag_if), Some(&1.0));

        // Absent from DynamicValues.Floats -> not seeded
        let m_empty = make_monster(
            "Config/ConfigCharacter/Monster/Test_EmptyFloats_Config.json",
            "Config/ConfigAI/Test_ZeroFirst_AI.json",
        );
        let (_, _, dyns_empty) = collect_monster_blueprint_extras(&mut tables, &m_empty).unwrap();
        assert!(!dyns_empty.contains_key(&h_phase_flag));
        assert!(!dyns_empty.contains_key(&h_ai_flag_if));
    }

    #[test]
    #[ignore = "requires fixed 4.8.0 tables from prepare-axis480.sh"]
    fn monster_ai_flag_and_dynamic_defaults_match_480_data() {
        let root = std::env::var_os("HSR_AXIS_DATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480")
            });
        let mut tables = ExcelTables::new(root);
        let index = AbilityIndex::default();

        fn find_monster(stage: &CompiledStageSpec, mid: i64) -> &CompiledMonsterSpec {
            stage
                .waves
                .iter()
                .flat_map(|w| w.monsters.iter())
                .find(|m| m.monster_id == mid)
                .unwrap_or_else(|| panic!("missing monster {mid} in stage {}", stage.stage_id))
        }

        // 1. 2033010 LycanMecha (max_phase == 1): Phase_Flag seeded to 1.0, initial_ai_flag == 1
        let stage_lycan = load_stage(&mut tables, &index, 312051).unwrap();
        let lycan = find_monster(&stage_lycan, 2033010);
        let ai_lycan: Value =
            serde_json::from_str(&compile_monster_ai_json(&mut tables, &index, lycan).unwrap())
                .unwrap();
        assert_eq!(ai_lycan["initial_ai_flag"], 1);
        let (_, _, dyns_lycan) = collect_monster_blueprint_extras(&mut tables, lycan).unwrap();
        assert_eq!(dyns_lycan.get(&dotnet_hash("Phase_Flag")), Some(&1.0));

        // 2. 801502202 Huanlong_00_IF: initial_ai_flag == 0, Phase_Flag seeded to 1.0
        let stage_huanlong = load_stage(&mut tables, &index, 420142).unwrap();
        let huanlong = find_monster(&stage_huanlong, 801502202);
        let ai_huanlong: Value =
            serde_json::from_str(&compile_monster_ai_json(&mut tables, &index, huanlong).unwrap())
                .unwrap();
        assert_eq!(ai_huanlong["initial_ai_flag"], 0);
        let (_, _, dyns_huanlong) =
            collect_monster_blueprint_extras(&mut tables, huanlong).unwrap();
        assert_eq!(dyns_huanlong.get(&dotnet_hash("Phase_Flag")), Some(&1.0));

        // 3. 5014010 Vtuber_00 negative check: must stay initial_ai_flag == 1
        let stage_vtuber = load_stage(&mut tables, &index, 30120121).unwrap();
        let vtuber = find_monster(&stage_vtuber, 5014010);
        let ai_vtuber: Value =
            serde_json::from_str(&compile_monster_ai_json(&mut tables, &index, vtuber).unwrap())
                .unwrap();
        assert_eq!(ai_vtuber["initial_ai_flag"], 1);

        // 4. 200401401 Kafka IF03: SummonEliteID_1..4 seeded from SummonIDList
        let stage_kafka = load_stage(&mut tables, &index, 420131).unwrap();
        let kafka = find_monster(&stage_kafka, 200401401);
        let (_, _, dyns_kafka) = collect_monster_blueprint_extras(&mut tables, kafka).unwrap();
        assert_eq!(
            dyns_kafka.get(&dotnet_hash("SummonEliteID_1")),
            Some(&800302201.0)
        );
        assert_eq!(
            dyns_kafka.get(&dotnet_hash("SummonEliteID_2")),
            Some(&800301201.0)
        );
        assert_eq!(
            dyns_kafka.get(&dotnet_hash("SummonEliteID_3")),
            Some(&300301401.0)
        );
        assert_eq!(
            dyns_kafka.get(&dotnet_hash("SummonEliteID_4")),
            Some(&301301201.0)
        );

        // 5. 301301201 Dinosaur_01_IF (Kafka summon): AIFlag_IF seeded to 1.0
        let dino = stage_kafka
            .summon_monsters
            .get(&301301201)
            .expect("missing 301301201 summon in stage 420131");
        let (_, _, dyns_dino) = collect_monster_blueprint_extras(&mut tables, dino).unwrap();
        assert_eq!(dyns_dino.get(&dotnet_hash("AIFlag_IF")), Some(&1.0));
    }

    #[test]
    fn define_and_set_dynamic_value_next_ai_flag_defaults_and_guards() {
        let compile_decisions = |decisions: Value| -> Vec<Value> {
            let mut out = Vec::new();
            for dec in decisions.as_array().unwrap() {
                walk_ai_decision(dec, &[], &mut out);
            }
            out
        };
        let dec = |name: &str, tasks: Value| {
            json!({
                "$type": "RPG.GameCore.AIDecisionConfig",
                "DecisionName": name,
                "RootTask": {
                    "$type": "RPG.GameCore.SequenceConfig",
                    "TaskList": tasks
                }
            })
        };
        let caster = json!({"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"});
        let h_aiflag = dotnet_hash("AIFlag");
        let out = compile_decisions(json!([
            dec(
                "define_omit_reset",
                json!([
                    {
                        "$type": "RPG.GameCore.DefineDynamicValue",
                        "TargetType": caster,
                        "DynamicKey": {"Value": "AIFlag"},
                        "ContextScope": "TargetEntity"
                    },
                    {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill07"}
                ])
            ),
            dec(
                "define_empty_fixed",
                json!([
                    {
                        "$type": "RPG.GameCore.DefineDynamicValue",
                        "TargetType": caster,
                        "DynamicKey": {"Value": "AIFlag"},
                        "ResetValue": {"IsDynamic": false, "FixedValue": {}},
                        "ContextScope": "TargetEntity"
                    }
                ])
            ),
            dec(
                "define_fixed_false_only",
                json!([
                    {
                        "$type": "RPG.GameCore.DefineDynamicValue",
                        "DynamicKey": {"Hash": h_aiflag},
                        "ResetValue": {"IsDynamic": false}
                    }
                ])
            ),
            dec(
                "define_explicit_neg1",
                json!([
                    {
                        "$type": "RPG.GameCore.DefineDynamicValue",
                        "TargetType": caster,
                        "DynamicKey": {"Value": "AIFlag"},
                        "ResetValue": {"IsDynamic": false, "FixedValue": {"Value": -1}},
                        "ContextScope": "TargetEntity"
                    }
                ])
            ),
            dec(
                "set_omit_value",
                json!([
                    {
                        "$type": "RPG.GameCore.SetDynamicValue",
                        "DynamicKey": {"Value": "AIFlag"},
                        "ContextScope": "TargetEntity"
                    }
                ])
            ),
            dec(
                "set_explicit_3",
                json!([
                    {
                        "$type": "RPG.GameCore.SetDynamicValue",
                        "DynamicKey": {"Value": "AIFlag"},
                        "Value": {"IsDynamic": false, "FixedValue": {"Value": 3}},
                        "ContextScope": "TargetEntity"
                    }
                ])
            ),
            dec(
                "static_then_dynamic_clears_static",
                json!([
                    {
                        "$type": "RPG.GameCore.DefineDynamicValue",
                        "TargetType": caster,
                        "DynamicKey": {"Value": "AIFlag"},
                        "ResetValue": {"IsDynamic": false, "FixedValue": {"Value": 2}},
                        "ContextScope": "TargetEntity"
                    },
                    {
                        "$type": "RPG.GameCore.SetDynamicValue",
                        "TargetType": caster,
                        "DynamicKey": {"Value": "AIFlag"},
                        "Value": {
                            "IsDynamic": true,
                            "PostfixExpr": {"OpCodes": "AQAR", "FixedValues": [], "DynamicHashes": [h_aiflag]}
                        },
                        "ContextScope": "TargetEntity"
                    }
                ])
            ),
            dec(
                "foreign_target_and_ability_scope_ignored",
                json!([
                    {
                        "$type": "RPG.GameCore.DefineDynamicValue",
                        "TargetType": caster,
                        "DynamicKey": {"Value": "AIFlag"},
                        "ResetValue": {"IsDynamic": false, "FixedValue": {"Value": 4}},
                        "ContextScope": "TargetEntity"
                    },
                    {
                        "$type": "RPG.GameCore.DefineDynamicValue",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "LevelEntity"},
                        "DynamicKey": {"Value": "AIFlag"},
                        "ContextScope": "TargetEntity"
                    },
                    {
                        "$type": "RPG.GameCore.DefineDynamicValue",
                        "TargetType": caster,
                        "DynamicKey": {"Value": "AIFlag"},
                        "ContextScope": "ContextAbility"
                    }
                ])
            ),
            dec(
                "non_aiflag_ignored",
                json!([
                    {
                        "$type": "RPG.GameCore.DefineDynamicValue",
                        "TargetType": caster,
                        "DynamicKey": {"Value": "Phase_Flag"},
                        "ContextScope": "TargetEntity"
                    }
                ])
            ),
            dec(
                "suffixed_aiflag_ignored_and_preserves_aiflag",
                json!([
                    {
                        "$type": "RPG.GameCore.DefineDynamicValue",
                        "TargetType": caster,
                        "DynamicKey": {"Value": "AIFlag"},
                        "ResetValue": {"IsDynamic": false, "FixedValue": {"Value": 3}},
                        "ContextScope": "TargetEntity"
                    },
                    {
                        "$type": "RPG.GameCore.DefineDynamicValue",
                        "TargetType": caster,
                        "DynamicKey": {"Value": "Monster_XP_Elite02_00_AIFlag"},
                        "ResetValue": {"IsDynamic": false, "FixedValue": {"Value": 6}},
                        "ContextScope": "TargetEntity"
                    },
                    {
                        "$type": "RPG.GameCore.DefineDynamicValue",
                        "TargetType": caster,
                        "DynamicKey": {"Value": "Monster_XP_Elite02_00_AIFlag"},
                        "ContextScope": "TargetEntity"
                    }
                ])
            ),
            dec(
                "suffixed_aiflag_only_omitting_reset",
                json!([
                    {
                        "$type": "RPG.GameCore.DefineDynamicValue",
                        "TargetType": caster,
                        "DynamicKey": {"Value": "Monster_XP_Elite02_00_AIFlag"},
                        "ContextScope": "TargetEntity"
                    }
                ])
            ),
            dec(
                "empty_value_with_aiflag_hash",
                json!([
                    {
                        "$type": "RPG.GameCore.DefineDynamicValue",
                        "TargetType": caster,
                        "DynamicKey": {"Value": "", "Hash": h_aiflag},
                        "ContextScope": "TargetEntity"
                    }
                ])
            )
        ]));

        let flag_of = |name: &str| {
            out.iter().find(|d| d["decision_name"] == name).unwrap()["next_ai_flag"].clone()
        };
        assert_eq!(flag_of("define_omit_reset"), json!(0));
        assert_eq!(flag_of("define_empty_fixed"), json!(0));
        assert_eq!(flag_of("define_fixed_false_only"), json!(0));
        assert_eq!(flag_of("define_explicit_neg1"), json!(-1));
        assert_eq!(flag_of("set_omit_value"), json!(0));
        assert_eq!(flag_of("set_explicit_3"), json!(3));
        assert_eq!(flag_of("static_then_dynamic_clears_static"), Value::Null);
        assert_eq!(
            flag_of("foreign_target_and_ability_scope_ignored"),
            json!(4)
        );
        assert_eq!(flag_of("non_aiflag_ignored"), Value::Null);
        assert_eq!(
            flag_of("suffixed_aiflag_ignored_and_preserves_aiflag"),
            json!(3)
        );
        assert_eq!(flag_of("suffixed_aiflag_only_omitting_reset"), Value::Null);
        assert_eq!(flag_of("empty_value_with_aiflag_hash"), json!(0));
    }

    #[test]
    #[ignore = "requires fixed 4.8.0 tables from prepare-axis480.sh"]
    fn define_dynamic_value_omitting_reset_value_compiles_zero_across_480_bosses() {
        let root = std::env::var_os("HSR_AXIS_DATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480")
            });
        let mut tables = ExcelTables::new(root);
        let index = AbilityIndex::default();

        // 1. Real compiled Huanlong AS 801502202: Skill07 & Skill06 decisions reset AIFlag -> 0.
        let stage_hl = load_stage(&mut tables, &index, 420212).unwrap();
        let hl = &stage_hl.waves[0].monsters[0];
        assert_eq!(hl.monster_id, 801502202);
        let hl_ai: Value =
            serde_json::from_str(&compile_monster_ai_json(&mut tables, &index, hl).unwrap())
                .unwrap();
        let hl_decs = hl_ai["decisions"].as_array().unwrap();
        for skill in ["Skill07", "Skill06"] {
            let dec = hl_decs
                .iter()
                .find(|d| {
                    d["phase_condition"] == 1
                        && d["ai_flag_condition"] == 5
                        && d["use_skills"] == json!([skill])
                })
                .unwrap_or_else(|| panic!("missing Phase 1 AIFlag=5 {skill} decision"));
            assert_eq!(
                dec["next_ai_flag"],
                json!(0),
                "Huanlong {skill} omitting ResetValue must compile next_ai_flag=0"
            );
        }

        // 2. Real compiled Vtuber 5014010: AIFlag == -1 decisions reset AIFlag -> 0.
        let stage_vt = load_stage(&mut tables, &index, 30120121).unwrap();
        let vt = stage_vt
            .waves
            .iter()
            .flat_map(|w| w.monsters.iter())
            .find(|m| m.monster_id == 5014010)
            .expect("missing Vtuber 5014010 in stage 30120121");
        let vt_ai: Value =
            serde_json::from_str(&compile_monster_ai_json(&mut tables, &index, vt).unwrap())
                .unwrap();
        let vt_neg_decs: Vec<&Value> = vt_ai["decisions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|d| d["ai_flag_condition"] == -1)
            .collect();
        assert_eq!(vt_neg_decs.len(), 2);
        for dec in vt_neg_decs {
            assert_eq!(
                dec["next_ai_flag"],
                json!(0),
                "Vtuber AIFlag==-1 decision must compile next_ai_flag=0"
            );
        }

        // 3. Direct ConfigAI walk across representative 4.8.0 boss AIs omitting ResetValue
        //    (static decisions; PredicateTaskList decisions like Pollux Decision07 run dynamically).
        for (rel_path, expected_zero_count) in [
            ("Config/ConfigAI/Monster_W1_Gepard_00_AI_IF_03.json", 1usize),
            ("Config/ConfigAI/Monster_W2_Huanlong_00_AI_IF.json", 2),
            ("Config/ConfigAI/Monster_W3_Sam_00_AI.json", 1),
            ("Config/ConfigAI/Monster_W4_IronTombCore_00_AI.json", 1),
            ("Config/ConfigAI/Monster_W4_Nikadory_00_AI_IF.json", 1),
            ("Config/ConfigAI/Monster_W4_Pollux_00_AI.json", 2),
            ("Config/ConfigAI/Monster_W5_Vtuber_00_AI.json", 2),
        ] {
            let doc = tables.read_rel_json(rel_path).unwrap().clone();
            let mut decs = Vec::new();
            for dec in doc["DecisionList"].as_array().unwrap() {
                walk_ai_decision(dec, &[], &mut decs);
            }
            let zero_count = decs.iter().filter(|d| d["next_ai_flag"] == 0).count();
            assert_eq!(
                zero_count, expected_zero_count,
                "{rel_path}: unexpected count of next_ai_flag == 0 decisions"
            );
        }
    }
}
