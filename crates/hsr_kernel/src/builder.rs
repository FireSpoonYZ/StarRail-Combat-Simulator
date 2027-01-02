//! Pure-Rust `t=0` Battle Builder & 7-Phase Bootstrap (`hsr_kernel::builder`).
//!
//! Replaces Python `simulator/vm/factory.py`, `simulator/vm/runtime.py` (`register_character`,
//! `enter_battle`), `simulator/vm/stage_director.py` (7-phase bootstrap), and
//! `simulator/vm/rust_bridge.py` (`export_sim_to_rust`).

use crate::damage::CritMode;
use crate::entity::{Entity, EntityId};
use crate::simulator::{ActorSkillSet, TurnSimulator};
use crate::sp::SkillPointManager;
use crate::stage::director::WaveSpec;
use crate::status::StatType;
use crate::vm::executor::{
    AbilityContinuation, InitStep, AvatarChangeBlueprint, BattleEventBlueprint, BattleEventSkillMeta, CommonSkillDef,
    ElationSkillSpec, ServantBlueprint, SummonMonsterBlueprint,
};
use crate::vm::target_alias::ExecutionContext;
use hsr_data::ability_index::{visit_tasks, AbilityIndex};
use hsr_data::character::{
    get_avatar_base_stats, get_equipment_ability, get_relic_ability,
    get_servant_base_inheritance, load_character, load_servant, parse_skill_tree_overrides,
    CompiledCharacterSpec,
};
use hsr_data::excel::{
    dotnet_hash, normalize_element, unwrap_excel_f64, unwrap_excel_i64, ExcelTables,
};
use hsr_data::stage::{
    collect_monster_blueprint_extras, compile_monster_ai_json, load_stage,
    resolve_maze_buff_abilities, resolve_stage_invasion, CompiledBattleEventSpec,
    CompiledMonsterSpec, CompiledStageSpec,
};
use hsr_data::GameDataLoader;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use std::collections::VecDeque;

const BUILTIN_STANCE_HASHES: [i32; 3] = [1659254037, 1182064154, -1315627076];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PreBattlePanelStats {
    pub raw: FxHashMap<String, f64>,
}

impl PreBattlePanelStats {
    pub fn from_map(raw: FxHashMap<String, f64>) -> Self {
        Self { raw }
    }

    #[inline]
    pub fn get(&self, key: &str) -> Option<f64> {
        self.raw.get(key).copied()
    }

    pub fn is_complete(&self) -> bool {
        self.get("MaxHP").unwrap_or(0.0) > 0.0
            && self.get("Attack").unwrap_or(0.0) > 0.0
            && self.get("Defence").unwrap_or(0.0) > 0.0
            && self.get("Speed").unwrap_or(0.0) > 0.0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamMemberSetup {
    pub avatar_id: i64,
    #[serde(default)]
    pub name: String,
    #[serde(default = "default_level")]
    pub level: i64,
    #[serde(default)]
    pub promotion: Option<i64>,
    #[serde(default)]
    pub eidolon: i64,
    #[serde(default)]
    pub enhanced: bool,
    #[serde(default)]
    pub ex_ranks: Vec<i64>,
    #[serde(default)]
    pub light_cone_id: Option<i64>,
    #[serde(default = "default_level")]
    pub light_cone_level: i64,
    #[serde(default)]
    pub light_cone_promotion: Option<i64>,
    #[serde(default = "default_one")]
    pub light_cone_superimposition: i64,
    /// `(set_id, pieces)` pairs (e.g. `(105, 2), (105, 4)` or `(105, 4)` — 4pc auto-includes 2pc if missing).
    #[serde(default)]
    pub relic_sets: Vec<(i64, i64)>,
    #[serde(default)]
    pub skill_levels: FxHashMap<String, i64>,
    #[serde(default)]
    pub skill_tree: FxHashMap<i64, i64>,
    #[serde(default)]
    pub disabled_traces: Vec<String>,
    #[serde(default)]
    pub pre_battle_panel: Option<PreBattlePanelStats>,
    #[serde(default = "default_policy")]
    pub policy: String,
    #[serde(default)]
    pub default_ally_target: Option<String>,
    #[serde(default)]
    pub initial_energy: Option<f64>,
    #[serde(default)]
    pub initial_hp: Option<f64>,
}

fn default_level() -> i64 {
    80
}
fn default_one() -> i64 {
    1
}
fn default_policy() -> String {
    "E".to_string()
}

impl Default for TeamMemberSetup {
    fn default() -> Self {
        Self {
            avatar_id: 0,
            name: String::new(),
            level: 80,
            promotion: None,
            eidolon: 0,
            enhanced: false,
            ex_ranks: Vec::new(),
            light_cone_id: None,
            light_cone_level: 80,
            light_cone_promotion: None,
            light_cone_superimposition: 1,
            relic_sets: Vec::new(),
            skill_levels: FxHashMap::default(),
            skill_tree: FxHashMap::default(),
            disabled_traces: Vec::new(),
            pre_battle_panel: None,
            policy: "E".to_string(),
            default_ally_target: None,
            initial_energy: None,
            initial_hp: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BattleSetupSpec {
    pub stage_id: i64,
    pub team: Vec<TeamMemberSetup>,
    #[serde(default)]
    pub technique_users: Vec<String>,
    #[serde(default)]
    pub extra_maze_buff_ids: Vec<i64>,
    #[serde(default = "default_sp")]
    pub initial_sp: i32,
    #[serde(default)]
    pub initial_energies: FxHashMap<String, f64>,
    #[serde(default)]
    pub override_initial_hps: FxHashMap<String, f64>,
    #[serde(default)]
    pub auto_ult: bool,
    #[serde(default)]
    pub crit_mode: Option<CritMode>,
    #[serde(default)]
    pub team_leader: Option<String>,
    #[serde(default)]
    pub entry_element: Option<String>,
    #[serde(default)]
    pub entry_toughness: Option<f64>,
    #[serde(default)]
    pub defer_opening_drain: bool,
}

fn default_sp() -> i32 {
    3
}

impl Default for BattleSetupSpec {
    fn default() -> Self {
        Self {
            stage_id: 0,
            team: Vec::new(),
            technique_users: Vec::new(),
            extra_maze_buff_ids: Vec::new(),
            initial_sp: 3,
            initial_energies: FxHashMap::default(),
            override_initial_hps: FxHashMap::default(),
            auto_ult: false,
            crit_mode: None,
            team_leader: None,
            entry_element: None,
            entry_toughness: None,
            defer_opening_drain: false,
        }
    }
}

struct CompiledMemberArtifacts {
    entity_name: String,
    setup: TeamMemberSetup,
    char_spec: CompiledCharacterSpec,
    skill_set: ActorSkillSet,
    passive_abilities: Vec<String>,
    lc_ability: Option<(String, FxHashMap<i32, f64>)>,
    relic_abilities: Vec<(String, FxHashMap<i32, f64>)>,
    servant_bp: Option<ServantBlueprint>,
    servant_preload_abilities: Vec<String>,
    servant_ability_stance_lists: FxHashMap<String, Vec<f64>>,
    servant_ability_stance_damage_types: FxHashMap<String, Option<String>>,
    skill_props: FxHashMap<String, FxHashMap<String, f64>>,
    elation_skills: Vec<ElationSkillSpec>,
    entity_skill_list: Vec<(String, String)>,
    entity_skills_by_key: FxHashMap<String, (String, String)>,
    hold_turn_skills: FxHashSet<String>,
    damaging_control_skills: FxHashSet<String>,
    entity_skill_tags: FxHashMap<String, Vec<(i32, i32)>>,
    avatar_base_type: String,
}

/// Normalize `(set_id, pieces)` list so 4-piece sets always include their 2-piece pair.
fn normalize_relic_pairs(raw: &[(i64, i64)]) -> Vec<(i64, i64)> {
    let mut has_pair: FxHashSet<(i64, i64)> = FxHashSet::default();
    let mut out = Vec::new();
    for &(sid, pcs) in raw {
        if pcs >= 4 && has_pair.insert((sid, 2)) {
            out.push((sid, 2));
        }
        if has_pair.insert((sid, pcs)) {
            out.push((sid, pcs));
        }
    }
    out
}

fn build_skill_set_and_props(
    tables: &mut ExcelTables,
    _ability_index: &AbilityIndex,
    char_spec: &CompiledCharacterSpec,
    is_servant: bool,
) -> Result<
    (
        ActorSkillSet,
        FxHashMap<String, FxHashMap<String, f64>>,
        Vec<ElationSkillSpec>,
        Vec<(String, String)>,
        FxHashMap<String, (String, String)>,
        FxHashSet<String>,
        FxHashSet<String>,
        FxHashMap<String, Vec<(i32, i32)>>,
    ),
    String,
> {
    let mut ss = ActorSkillSet::default();
    let mut skill_props: FxHashMap<String, FxHashMap<String, f64>> = FxHashMap::default();
    let mut elation_skills: Vec<ElationSkillSpec> = Vec::new();
    let mut entity_skill_list: Vec<(String, String)> = Vec::new();
    let mut entity_skills_by_key: FxHashMap<String, (String, String)> = FxHashMap::default();
    let mut hold_turn_skills: FxHashSet<String> = FxHashSet::default();
    let mut damaging_control_skills: FxHashSet<String> = FxHashSet::default();
    let mut entity_skill_tags: FxHashMap<String, Vec<(i32, i32)>> = FxHashMap::default();

    let mut sk_cfg_by_name: FxHashMap<String, &Value> = FxHashMap::default();
    if let Some(slist) = char_spec.config.get("SkillList").and_then(Value::as_array) {
        for sk in slist {
            if let Some(nm) = sk.get("Name").and_then(Value::as_str) {
                sk_cfg_by_name.insert(nm.to_string(), sk);
            }
        }
    }
    let mut sa_by_skill: FxHashMap<String, Vec<String>> = FxHashMap::default();
    if let Some(salist) = char_spec.config.get("SkillAbilityList").and_then(Value::as_array) {
        for item in salist {
            let sk_k = item.get("Skill").and_then(Value::as_str).unwrap_or("");
            if sk_k.is_empty() {
                continue;
            }
            let abs: Vec<String> = item
                .get("AbilityList")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(|s| s.to_string())
                        .collect()
                })
                .unwrap_or_default();
            sa_by_skill.insert(sk_k.to_string(), abs);
        }
    }

    let skill_ids: Vec<i64> = if is_servant {
        tables
            .servants
            .as_ref()
            .and_then(|m| m.get(&char_spec.unit_id))
            .and_then(|r| r.get("SkillIDList"))
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|v| unwrap_excel_i64(Some(v), 0)).collect())
            .unwrap_or_default()
    } else {
        tables
            .get_avatar_config(char_spec.unit_id, char_spec.enhanced)
            .map_err(|e| e.to_string())?
            .and_then(|r| r.get("SkillList").and_then(Value::as_array).cloned())
            .map(|a| a.iter().map(|v| unwrap_excel_i64(Some(v), 0)).collect())
            .unwrap_or_default()
    };

    let skill_rows = tables.skill_rows(is_servant).unwrap();

    let mut sp_cost_by_key: FxHashMap<String, i32> = FxHashMap::default();
    let mut atk_type_by_key: FxHashMap<String, String> = FxHashMap::default();
    let mut sp_need_by_key: FxHashMap<String, f64> = FxHashMap::default();
    let mut skill_id_by_key: FxHashMap<String, i64> = FxHashMap::default();

    for sid in skill_ids {
        if sid <= 0 {
            continue;
        }
        let lv = char_spec.skill_levels.get(&sid).copied().unwrap_or(1);
        let Some(row) = skill_rows.get(&(sid, lv)).or_else(|| skill_rows.get(&(sid, 1))) else {
            continue;
        };
        let tkey = row
            .get("SkillTriggerKey")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if tkey.is_empty() {
            continue;
        }
        skill_id_by_key.insert(tkey.clone(), sid);
        let atk_type = row
            .get("AttackType")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if !is_servant {
            let eff_atk = if !atk_type.is_empty() {
                atk_type.as_str()
            } else if tkey == "Skill01" {
                "Normal"
            } else {
                ""
            };
            let ctrl_k = match eff_atk {
                "Normal" => Some("ControlSkill01"),
                "BPSkill" => Some("ControlSkill02"),
                "Ultra" => Some("ControlSkill03"),
                _ => None,
            };
            let sk_eff = row.get("SkillEffect").and_then(Value::as_str).unwrap_or("");
            if let Some(ck) = ctrl_k {
                if matches!(sk_eff, "SingleAttack" | "Blast" | "AoEAttack" | "Bounce") {
                    damaging_control_skills.insert(ck.to_string());
                }
            }
        }
        if matches!(
            row.get("SkillEffect").and_then(Value::as_str).unwrap_or(""),
            "SingleAttack" | "Blast" | "AoEAttack" | "Bounce"
        ) {
            ss.damaging_skill_keys.insert(tkey.clone());
        }
        let sp_base = unwrap_excel_f64(row.get("SPBase"), 0.0);
        let sp_need = unwrap_excel_f64(row.get("SPNeed"), 0.0);
        let bp_need = unwrap_excel_i64(row.get("BPNeed"), 0) as i32;
        let bp_add = unwrap_excel_i64(row.get("BPAdd"), 0) as i32;
        let hide_in_ui = row
            .get("HideInUI")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let mut props = FxHashMap::default();
        if bp_need != 0 {
            props.insert("BPNeed".to_string(), bp_need as f64);
        }
        if bp_add != 0 {
            props.insert("BPAdd".to_string(), bp_add as f64);
        }
        if sp_base != 0.0 {
            props.insert("SPBase".to_string(), sp_base);
        }
        if sp_need != 0.0 {
            props.insert("SPNeed".to_string(), sp_need);
        }
        if let Some(ssl) = row.get("ShowStanceList").and_then(Value::as_array) {
            if let Some(v) = ssl.first() {
                props.insert("Stance_One".to_string(), unwrap_excel_f64(Some(v), 0.0));
            }
            if let Some(v) = ssl.get(1) {
                props.insert("Stance_All".to_string(), unwrap_excel_f64(Some(v), 0.0));
            }
            if let Some(v) = ssl.get(2) {
                props.insert("Stance_Spread".to_string(), unwrap_excel_f64(Some(v), 0.0));
            }
        }
        if !props.is_empty() {
            skill_props.insert(tkey.clone(), props);
        }

        if sp_base != 0.0 {
            ss.skill_sp_bases.insert(tkey.clone(), sp_base);
        }
        if sp_need > 0.0 {
            ss.skill_sp_needs.insert(tkey.clone(), sp_need);
            sp_need_by_key.insert(tkey.clone(), sp_need);
        }
        atk_type_by_key.insert(tkey.clone(), atk_type.clone());

        let cost = if bp_need > 0 {
            bp_need
        } else if bp_add > 0 {
            -bp_add
        } else if bp_need < 0 && !hide_in_ui {
            bp_need
        } else {
            0
        };
        sp_cost_by_key.insert(tkey.clone(), cost);
    }

    // Populate abilities, skill_list, hold_turn_skills, elation_skills, skill_tags
    for (idx_sk, sk_cfg) in char_spec
        .config
        .get("SkillList")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
        .iter()
        .enumerate()
    {
        let sk_name = sk_cfg.get("Name").and_then(Value::as_str).unwrap_or("");
        if sk_name.is_empty() {
            continue;
        }
        let mut entry_ab = sk_cfg
            .get("EntryAbility")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if entry_ab.is_empty() {
            if let Some(first_ab) = sa_by_skill.get(sk_name).and_then(|v| v.first()) {
                entry_ab = first_ab.clone();
            }
        }
        if !entry_ab.is_empty() {
            ss.skill_abilities_by_key
                .insert(sk_name.to_string(), entry_ab.clone());
            if ss.damaging_skill_keys.contains(sk_name) {
                ss.damaging_skill_keys.insert(entry_ab.clone());
            }
        }
        if let Some(&sid) = skill_id_by_key.get(sk_name) {
            ss.skill_ids_by_key.insert(sk_name.to_string(), sid as i32);
        }
        if let Some(children) = sk_cfg.get("ChildSkillList").and_then(Value::as_array) {
            let names: Vec<String> = children
                .iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            if !names.is_empty() {
                ss.skill_child_lists.insert(sk_name.to_string(), names);
            }
        }
        if let Some(ti) = sk_cfg.get("TargetInfo").filter(|v| v.is_object()) {
            let is_dyn_target = ti
                .get("IsDynamicTarget")
                .and_then(|v| {
                    v.as_bool()
                        .or_else(|| v.as_str().map(|s| s.eq_ignore_ascii_case("true")))
                })
                .unwrap_or(false);
            if is_dyn_target {
                ss.dynamic_target_skill_keys.insert(sk_name.to_string());
                if !entry_ab.is_empty() {
                    ss.dynamic_target_skill_keys.insert(entry_ab.clone());
                }
            }
            ss.skill_target_infos.insert(sk_name.to_string(), ti.clone());
        }
        let is_silence = sk_cfg
            .get("IsSilence")
            .and_then(|v| {
                v.as_bool()
                    .or_else(|| v.as_str().map(|s| s.eq_ignore_ascii_case("true")))
            })
            .unwrap_or(false);
        if is_silence {
            ss.silent_skill_keys.insert(sk_name.to_string());
            if !entry_ab.is_empty() {
                ss.silent_skill_keys.insert(entry_ab.clone());
            }
        }
        let mut conds: Vec<Value> = Vec::new();
        if let Some(arr) = sk_cfg.get("UsableConditions").and_then(Value::as_array) {
            for c in arr {
                if let Some(pred) = c
                    .get("UsableCondition")
                    .filter(|v| v.is_object())
                    .or_else(|| c.is_object().then_some(c))
                {
                    conds.push(pred.clone());
                }
            }
        }
        if let Some(vis) = sk_cfg.get("VisibleCondition").filter(|v| v.is_object()) {
            conds.push(vis.clone());
        }
        if !conds.is_empty() {
            ss.skill_usable_conditions.insert(sk_name.to_string(), conds);
        }

        let sk_type_raw = sk_cfg
            .get("SkillType")
            .and_then(Value::as_str)
            .unwrap_or("");
        entity_skill_list.push((entry_ab.clone(), sk_type_raw.to_string()));
        if !sk_name.is_empty() && !entry_ab.is_empty() {
            entity_skills_by_key.insert(
                sk_name.to_string(),
                (entry_ab.clone(), sk_type_raw.to_string()),
            );
        }

        if let Some(fake) = sk_cfg.get("FakeSkillConfig").filter(|f| f["IsFakeSkill"] != false) {
            hold_turn_skills.insert(sk_name.to_string());
            if fake["PendingUltraSkill"] == true {
                ss.pending_ultra_skills.insert(sk_name.to_string());
            }
        }

        // Skill tags (official ConfigCharacter uses "Tags" with EnumIndex/Value)
        let mut tags = Vec::new();
        if let Some(tarr) = sk_cfg.get("Tags").and_then(Value::as_array) {
            for tg in tarr {
                if !tg.is_object() {
                    continue;
                }
                let ei = unwrap_excel_i64(tg.get("EnumIndex"), 0) as i32;
                let tv = unwrap_excel_i64(tg.get("Value"), 0) as i32;
                let pair = (ei, tv);
                if !tags.contains(&pair) {
                    tags.push(pair);
                }
            }
        }
        if let Some(tarr) = sk_cfg.get("SkillTagList").and_then(Value::as_array) {
            for tg in tarr {
                let th = tg
                    .get("Tag")
                    .and_then(|t| t.get("Hash"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0) as i32;
                let tv = unwrap_excel_i64(tg.get("Value"), 0) as i32;
                if th != 0 && !tags.contains(&(th, tv)) {
                    tags.push((th, tv));
                }
            }
        }
        if !tags.is_empty() {
            entity_skill_tags.insert(sk_name.to_string(), tags);
        }

        // Elation skills (SkillType == "Elation" or AttackType == "Elation")
        let row_atk_type = atk_type_by_key
            .get(sk_name)
            .map(String::as_str)
            .unwrap_or("");
        if sk_type_raw == "Elation" || row_atk_type == "Elation" {
            let sid = skill_id_by_key
                .get(sk_name)
                .copied()
                .unwrap_or_else(|| unwrap_excel_i64(sk_cfg.get("SkillID"), 0));
            let prio = if sid > 0 {
                tables.get_elation_skill_priority(sid) as i32
            } else {
                9999 + idx_sk as i32
            };
            let t_type = sk_cfg
                .get("TargetInfo")
                .and_then(|t| t.get("TargetType"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let sp_base = ss.skill_sp_bases.get(sk_name).copied().unwrap_or(0.0);
            let has_static_8_1 = entity_skill_tags
                .get(sk_name)
                .is_some_and(|tags| tags.iter().any(|&(h, v)| h == 8 && v == 1));
            elation_skills.push(ElationSkillSpec {
                sk_name: sk_name.to_string(),
                entry_ability: entry_ab.clone(),
                skill_id: sid as i32,
                sp_base,
                attack_type: if row_atk_type.is_empty() {
                    "ElationDamage".to_string()
                } else {
                    row_atk_type.to_string()
                },
                priority: prio,
                target_type: t_type,
                has_static_8_1,
            });
        }
    }

    // Populate AbilityName -> SPBase aliases (matching rust_bridge.py lines 596-609 & 1775-1789)
    for (sk_k, abs) in &sa_by_skill {
        if let Some(&sp_v) = ss.skill_sp_bases.get(sk_k) {
            for ab_n in abs {
                if !ab_n.is_empty() {
                    ss.skill_sp_bases.entry(ab_n.clone()).or_insert(sp_v);
                }
            }
        }
    }
    if let Some(slist) = char_spec.config.get("SkillList").and_then(Value::as_array) {
        for sk in slist {
            let sk_k = sk.get("Name").and_then(Value::as_str).unwrap_or("");
            let ab_n = sk.get("EntryAbility").and_then(Value::as_str).unwrap_or("");
            if !sk_k.is_empty() && !ab_n.is_empty() {
                if let Some(&sp_v) = ss.skill_sp_bases.get(sk_k) {
                    ss.skill_sp_bases.entry(ab_n.to_string()).or_insert(sp_v);
                }
            }
        }
    }

    // Bind basic/skill/ult/technique primary abilities
    if let Some(ab) = ss.skill_abilities_by_key.get("Skill01").cloned() {
        ss.basic_ability = ab;
    } else if is_servant {
        if let Some(ab) = ss.skill_abilities_by_key.get("Skill02").cloned() {
            ss.basic_ability = ab;
        }
    }
    if let Some(&c) = sp_cost_by_key.get("Skill01") {
        ss.basic_sp_delta = if c != 0 { -c } else { 1 };
    } else {
        ss.basic_sp_delta = 1;
    }

    if let Some(ab) = ss.skill_abilities_by_key.get("Skill02").cloned() {
        ss.skill_ability = ab;
    } else if is_servant && !ss.basic_ability.is_empty() {
        ss.skill_ability = ss.basic_ability.clone();
    }
    if let Some(&c) = sp_cost_by_key.get("Skill02") {
        ss.skill_sp_delta = -c;
    } else {
        ss.skill_sp_delta = -1;
    }

    if let Some(ab) = ss.skill_abilities_by_key.get("Skill03").cloned() {
        ss.ult_ability = ab;
    }
    if let Some(ab) = ss.skill_abilities_by_key.get("SkillMaze").cloned() {
        ss.technique_ability = ab;
    }

    Ok((
        ss,
        skill_props,
        elation_skills,
        entity_skill_list,
        entity_skills_by_key,
        hold_turn_skills,
        damaging_control_skills,
        entity_skill_tags,
    ))
}

#[allow(dead_code)]
fn ability_tree_has_damage(
    ability_index: &AbilityIndex,
    node: &Value,
    seen: &mut FxHashSet<String>,
) -> bool {
    match node {
        Value::Object(obj) => {
            let t = obj.get("$type").and_then(Value::as_str).unwrap_or("");
            if t == "RPG.GameCore.DamageByAttackProperty" {
                return true;
            }
            if t == "RPG.GameCore.TriggerAbility" {
                if let Some(an) = obj.get("AbilityName") {
                    let s = an
                        .get("Value")
                        .and_then(Value::as_str)
                        .or_else(|| an.as_str())
                        .unwrap_or("");
                    if !s.is_empty() && seen.insert(s.to_string()) {
                        if let Some(sub) = ability_index.get_ability(s) {
                            if ability_tree_has_damage(ability_index, sub, seen) {
                                return true;
                            }
                        }
                    }
                }
            }
            obj.values()
                .any(|v| ability_tree_has_damage(ability_index, v, seen))
        }
        Value::Array(arr) => arr
            .iter()
            .any(|v| ability_tree_has_damage(ability_index, v, seen)),
        _ => false,
    }
}

fn collect_passive_abilities(char_spec: &CompiledCharacterSpec) -> Vec<String> {
    let mut passives = Vec::new();
    let mut seen = FxHashSet::default();
    let mut push = |ab: &str| {
        let s = ab.trim();
        if !s.is_empty() && seen.insert(s.to_string()) {
            passives.push(s.to_string());
        }
    };

    for ab in &char_spec.extra_passive_abilities {
        push(ab);
    }
    if let Some(ab_list) = char_spec.config.get("AbilityList").and_then(Value::as_array) {
        for ab_v in ab_list {
            if let Some(s) = ab_v.as_str() {
                if s.contains("PassiveSkill") {
                    push(s);
                }
            }
        }
    }
    let mut entry_by_skill: FxHashMap<String, String> = FxHashMap::default();
    if let Some(slist) = char_spec.config.get("SkillList").and_then(Value::as_array) {
        for sk in slist {
            let sk_name = sk.get("Name").and_then(Value::as_str).unwrap_or("");
            let ea = sk
                .get("EntryAbility")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if !sk_name.is_empty() && !ea.is_empty() {
                entry_by_skill.insert(sk_name.to_string(), ea.to_string());
            }
        }
    }
    if let Some(sa_list) = char_spec
        .config
        .get("SkillAbilityList")
        .and_then(Value::as_array)
    {
        for item in sa_list {
            let sk = item.get("Skill").and_then(Value::as_str).unwrap_or("");
            if sk.starts_with("SkillP") {
                if let Some(ea) = entry_by_skill.get(sk) {
                    push(ea);
                } else if let Some(abs) = item.get("AbilityList").and_then(Value::as_array) {
                    for ab_v in abs {
                        if let Some(s) = ab_v.as_str() {
                            if (s.contains("Passive")
                                || s.contains("BattleCry")
                                || s.contains("DeathRattle"))
                                && !s.contains("Insert")
                                && !s.contains("Resummon")
                                && !s.contains("Camera")
                            {
                                push(s);
                            }
                        }
                    }
                }
            }
        }
    }
    if let Some(slist) = char_spec.config.get("SkillList").and_then(Value::as_array) {
        for sk in slist {
            let st = sk.get("SkillType").and_then(Value::as_str);
            let ut = sk.get("UseType").and_then(Value::as_str);
            if st == Some("Passive") || ut == Some("Passive") {
                if let Some(ea) = sk.get("EntryAbility").and_then(Value::as_str) {
                    push(ea);
                }
            }
        }
    }
    passives
}

fn apply_pre_battle_panel(ent: &mut Entity, panel: &PreBattlePanelStats) {
    if let Some(v) = panel.get("BaseHP") {
        ent.base_white_hp = v;
    }
    if let Some(v) = panel.get("BaseAttack") {
        ent.base_white_atk = v;
    }
    if let Some(v) = panel.get("BaseDefence") {
        ent.base_white_def = v;
    }
    if let Some(v) = panel.get("BaseSpeed") {
        ent.base_white_speed = v;
    }
    if let Some(v) = panel.get("AggroBase") {
        ent.base_aggro = v;
    }

    if let Some(v) = panel.get("MaxHP") {
        ent.base_max_hp = v;
        if let Some(chp) = panel.get("CurrentHP") {
            ent.current_hp = chp;
        } else {
            ent.current_hp = v;
        }
    }
    if let Some(v) = panel.get("Attack") {
        ent.base_atk = v;
    }
    if let Some(v) = panel.get("Defence") {
        ent.base_def = v;
    }
    if let Some(v) = panel.get("Speed") {
        ent.base_speed = v;
    }
    if let Some(v) = panel.get("CriticalChance") {
        ent.base_crit_rate = v;
    }
    if let Some(v) = panel.get("CriticalDamage") {
        ent.base_crit_dmg = v;
    }
    if let Some(v) = panel
        .get("BreakDamageAddedRatioBase")
        .or_else(|| panel.get("BreakDamageAddedRatio"))
    {
        ent.base_break_effect = v;
    }
    if let Some(v) = panel.get("StatusProbability") {
        ent.base_effect_hit_rate = v;
    }
    if let Some(v) = panel.get("StatusResistance") {
        ent.base_effect_res = v;
    }
    if let Some(v) = panel.get("SPRatio") {
        ent.base_err = v;
    }
    if let Some(v) = panel.get("HealRatio") {
        ent.base_outgoing_healing = v;
    }
    if let Some(v) = panel.get("ElationDamageAddedRatio") {
        ent.base_elation = v;
    }
    if let Some(v) = panel.get("AllDamageTypeAddedRatio") {
        ent.base_dmg_boost = v;
    }

    for (prop, elem) in crate::entity::STATIC_ELEM_DMG_PROPS {
        if let Some(v) = panel.get(prop) {
            ent.set_base_elem_dmg_boost(elem, v);
        }
    }
    if let Some(v) = panel.get("MaxSP").or_else(|| panel.get("MaxSpecialSP")) {
        if v > 0.0 {
            ent.max_energy = v;
        }
    }
}

fn compile_battle_event_blueprint(
    tables: &mut ExcelTables,
    ability_index: &AbilityIndex,
    be: &CompiledBattleEventSpec,
    stage_level: i64,
    curve: &hsr_data::stage::HardLevelCurveSpec,
) -> Result<(BattleEventBlueprint, Vec<String>), String> {
    tables.ensure_stage_lookup().map_err(|e| e.to_string())?;
    tables.ensure_elation_tables();
    let bed_row = tables
        .battle_event_data
        .as_ref()
        .and_then(|m| m.get(&be.battle_event_id))
        .cloned()
        .unwrap_or(Value::Null);

    let cfg_path = bed_row
        .get("Config")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let cfg = if !cfg_path.is_empty() && tables.has_rel_file(&cfg_path) {
        tables
            .read_rel_json(&cfg_path)
            .map_err(|e| e.to_string())?
            .clone()
    } else {
        Value::Null
    };

    let mut skills = FxHashMap::default();
    let mut skill_list = Vec::new();
    let mut skill_tags: FxHashMap<String, Vec<(i32, i32)>> = FxHashMap::default();
    let mut elation_skills = Vec::new();
    let mut default_skill_key = String::new();
    let mut passive_start_abilities = Vec::new();
    // Keep `ability_list` strictly to BattleEventConfig.AbilityList (matching rust_bridge.py L1690);
    // `collect_ab_names` holds all char_cfg abilities solely for bundle preloading & ReadInfo scanning.
    let ability_list = be.ability_list.clone();
    let mut collect_ab_names = be.ability_list.clone();

    if let Some(arr) = cfg.get("AbilityList").and_then(Value::as_array) {
        for a in arr {
            if let Some(s) = a.as_str() {
                if !s.is_empty() && !collect_ab_names.iter().any(|x| x == s) {
                    collect_ab_names.push(s.to_string());
                }
            }
        }
    }
    if let Some(arr) = cfg.get("SkillAbilityList").and_then(Value::as_array) {
        for sa in arr {
            if let Some(alist) = sa.get("AbilityList").and_then(Value::as_array) {
                for a in alist {
                    if let Some(s) = a.as_str() {
                        if !s.is_empty() && !collect_ab_names.iter().any(|x| x == s) {
                            collect_ab_names.push(s.to_string());
                        }
                    }
                }
            }
        }
    }

    let cfg_slist = cfg
        .get("SkillList")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let bed_sids: Vec<i64> = bed_row
        .get("SkillIDList")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|v| unwrap_excel_i64(Some(v), 0)).filter(|&x| x > 0).collect())
        .unwrap_or_default();

    // Load BattleEventSkillConfig.json (matching rust_bridge.py L1514-1533)
    let mut be_skill_params: FxHashMap<String, Vec<f64>> = FxHashMap::default();
    let mut be_skill_meta_by_key: FxHashMap<String, (i64, String, f64, f64)> = FxHashMap::default();
    for row in tables.try_read_excel_rows("BattleEventSkillConfig.json") {
        let sid = unwrap_excel_i64(row.get("SkillID"), 0);
        if sid <= 0 {
            continue;
        }
        let matches_be = if !bed_sids.is_empty() {
            bed_sids.contains(&sid)
        } else {
            sid / 100 == be.battle_event_id
        };
        if !matches_be {
            continue;
        }
        let tkey = row
            .get("SkillTriggerKey")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if tkey.is_empty() {
            continue;
        }
        let plist: Vec<f64> = row
            .get("ParamList")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|p| unwrap_excel_f64(Some(p), 0.0)).collect())
            .unwrap_or_default();
        be_skill_params.entry(tkey.clone()).or_insert(plist);
        be_skill_meta_by_key.entry(tkey).or_insert_with(|| {
            let atk_t = row
                .get("AttackType")
                .and_then(Value::as_str)
                .unwrap_or("Normal")
                .to_string();
            let sp_b = unwrap_excel_f64(row.get("SPBase"), 0.0);
            let sp_n = unwrap_excel_f64(row.get("SPNeed"), 0.0);
            (sid, atk_t, sp_b, sp_n)
        });
    }

    for (idx, sk_cfg) in cfg_slist.iter().enumerate() {
        let sk_name = sk_cfg.get("Name").and_then(Value::as_str).unwrap_or("");
        let entry_ab = sk_cfg
            .get("EntryAbility")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let sk_type = sk_cfg
            .get("SkillType")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        skill_list.push((entry_ab.clone(), sk_type.clone()));

        if !entry_ab.is_empty() {
            if !collect_ab_names.iter().any(|x| x == &entry_ab) {
                collect_ab_names.push(entry_ab.clone());
            }
            if entry_ab.ends_with("_Phase01") {
                let p2 = entry_ab.replace("_Phase01", "_Phase02");
                if !collect_ab_names.iter().any(|x| x == &p2) {
                    collect_ab_names.push(p2);
                }
            }
        }
        if sk_name.is_empty() {
            continue;
        }
        if sk_type == "Passive" || sk_name.starts_with("SkillP") || sk_name.starts_with("Passive") {
            if !entry_ab.is_empty() && !passive_start_abilities.contains(&entry_ab) {
                passive_start_abilities.push(entry_ab.clone());
            }
        }
        let (sid, atk_type, sp_base, sp_need) = be_skill_meta_by_key
            .get(sk_name)
            .cloned()
            .unwrap_or_else(|| (bed_sids.get(idx).copied().unwrap_or(0), "Normal".to_string(), 0.0, 0.0));
        let always_auto_lock = sk_cfg
            .get("AlwaysAutoLock")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        if default_skill_key.is_empty() && sk_type != "Passive" && !sk_name.starts_with("Passive") {
            default_skill_key = sk_name.to_string();
        }
        skills.insert(
            sk_name.to_string(),
            BattleEventSkillMeta {
                skill_id: sid as i32,
                entry_ability: entry_ab.clone(),
                skill_type: sk_type.clone(),
                attack_type: atk_type.clone(),
                use_type: sk_cfg.get("UseType").and_then(Value::as_str).unwrap_or_default().into(),
                target_info: sk_cfg.get("TargetInfo").filter(|v| v.is_object()).cloned(),
                always_auto_lock,
                sp_need,
            },
        );

        let mut tags = Vec::new();
        if let Some(tarr) = sk_cfg.get("Tags").and_then(Value::as_array) {
            for tg in tarr {
                if !tg.is_object() {
                    continue;
                }
                let ei = unwrap_excel_i64(tg.get("EnumIndex"), 0) as i32;
                let tv = unwrap_excel_i64(tg.get("Value"), 0) as i32;
                let pair = (ei, tv);
                if !tags.contains(&pair) {
                    tags.push(pair);
                }
            }
        }
        if let Some(tarr) = sk_cfg.get("SkillTagList").and_then(Value::as_array) {
            for tg in tarr {
                let th = tg
                    .get("Tag")
                    .and_then(|t| t.get("Hash"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0) as i32;
                let tv = unwrap_excel_i64(tg.get("Value"), 0) as i32;
                if th != 0 && !tags.contains(&(th, tv)) {
                    tags.push((th, tv));
                }
            }
        }
        if !tags.is_empty() {
            skill_tags.insert(sk_name.to_string(), tags);
        }

        if sk_type == "Elation" || atk_type == "Elation" {
            let prio = if sid > 0 {
                tables
                    .elation_skill_priority
                    .as_ref()
                    .and_then(|m| m.get(&sid).copied())
                    .unwrap_or(9999) as i32
            } else {
                9999
            };
            let t_type = sk_cfg
                .get("TargetInfo")
                .and_then(|t| t.get("TargetType"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let has_static_8_1 = skill_tags
                .get(sk_name)
                .is_some_and(|tags| tags.iter().any(|&(h, v)| h == 8 && v == 1));
            elation_skills.push(ElationSkillSpec {
                sk_name: sk_name.to_string(),
                entry_ability: entry_ab,
                skill_id: sid as i32,
                sp_base,
                attack_type: if atk_type.is_empty() {
                    "Unknown".to_string()
                } else {
                    atk_type
                },
                priority: prio,
                target_type: t_type,
                has_static_8_1,
            });
        }
    }
    if default_skill_key.is_empty() {
        default_skill_key = "Skill01".to_string();
    }

    let mut initial_dynamics = FxHashMap::default();
    if let Some(cvals) = cfg.get("CustomValues").and_then(Value::as_object) {
        for (ck, cv) in cvals {
            if let Some(n) = cv.as_f64() {
                initial_dynamics.insert(dotnet_hash(ck), n);
            }
        }
    }
    // BattleEventBlueprint.initial_dynamics only reads CustomValues + DynamicValues.Floats (ReadInfo),
    // matching simulator/vm/rust_bridge.py L1534-1548 (no generic MAZE_BUFF_PARAM_HASHES injection).
    if let Some(floats) = cfg
        .get("DynamicValues")
        .and_then(|d| d.get("Floats"))
        .and_then(Value::as_object)
    {
        for (h_str, entry) in floats {
            let Ok(h) = h_str.parse::<i32>() else {
                continue;
            };
            let Some(ri) = entry.get("ReadInfo") else {
                continue;
            };
            let rtype = ri.get("Type").and_then(Value::as_str);
            if rtype == Some("SkillParam") {
                let tkey = ri.get("TriggerKey").and_then(Value::as_str).unwrap_or("");
                let idx = ri.get("Index").and_then(Value::as_i64).unwrap_or(0) as usize;
                if let Some(&pv) = be_skill_params.get(tkey).and_then(|a| a.get(idx)) {
                    initial_dynamics.insert(h, pv);
                }
            } else if rtype == Some("BattleEvent") {
                let idx = ri.get("Index").and_then(Value::as_i64).unwrap_or(0) as usize;
                if let Some(&pv) = be.param_list.get(idx) {
                    initial_dynamics.insert(h, pv);
                }
            }
        }
    }
    for ab_n in &collect_ab_names {
        let insert_ab = format!("{ab_n}_Insert");
        for check_ab in [ab_n.as_str(), insert_ab.as_str()] {
            if let Some(ab_doc) = ability_index.get_ability(check_ab) {
                if let Some(floats) = ab_doc
                    .get("DynamicValues")
                    .and_then(|d| d.get("Floats"))
                    .and_then(Value::as_object)
                {
                    for (h_str, entry) in floats {
                        let Ok(h) = h_str.parse::<i32>() else {
                            continue;
                        };
                        let Some(ri) = entry.get("ReadInfo") else {
                            continue;
                        };
                        if ri.get("Type").and_then(Value::as_str) == Some("BattleEvent") {
                            let idx = ri.get("Index").and_then(Value::as_i64).unwrap_or(0) as usize;
                            if let Some(&pv) = be.param_list.get(idx) {
                                initial_dynamics.insert(h, pv);
                            }
                        }
                    }
                }
            }
        }
    }

    let is_dummy = matches!(
        be.event_sub_type.as_str(),
        "DummyCharacter" | "Elation" | "SelectAvatar" | "AssistEvent"
    );
    let raw_max_hp = if is_dummy {
        be.override_properties
            .get("BaseHP")
            .or_else(|| be.override_properties.get("MaxHP"))
            .copied()
            .unwrap_or(1000.0)
            .max(1.0)
    } else {
        1000.0
    };
    let raw_base_atk = if is_dummy {
        be.override_properties
            .get("BaseAttack")
            .or_else(|| be.override_properties.get("Attack"))
            .copied()
            .unwrap_or(100.0)
    } else {
        100.0
    };
    let (max_hp, base_atk) = if is_dummy && be.hard_level_scaling {
        (raw_max_hp * curve.hp_ratio, raw_base_atk * curve.atk_ratio)
    } else {
        (raw_max_hp, raw_base_atk)
    };
    let eff_level = if is_dummy {
        stage_level as i32
    } else if be.hard_level_scaling {
        curve.level as i32
    } else {
        80
    };
    let max_sp = be
        .override_properties
        .get("MaxSP")
        .copied()
        .or_else(|| cfg.get("MaxSP").and_then(Value::as_f64))
        .unwrap_or(0.0);
    // A listener-only assist has neither a turn skill nor a clock. Its OnAdd installs the trigger.
    let listener_only = be.event_sub_type == "AssistEvent"
        && cfg_path.is_empty()
        && be.effective_speed == 0.0
        && ability_list.iter().any(|name| {
            ability_index.get_ability(name).is_some_and(|ab| {
                ab["OnAdd"].as_array().is_some_and(|tasks| !tasks.is_empty())
            })
        });
    let have_action_delay = cfg
        .get("HaveActionDelay")
        .and_then(Value::as_bool)
        .unwrap_or(!listener_only);
    let base_speed = if be.effective_speed > 0.0 || listener_only {
        be.effective_speed
    } else {
        140.0
    };
    let elem = if is_dummy {
        let raw_dt = cfg
            .get("DamageType")
            .and_then(Value::as_str)
            .unwrap_or("");
        let norm = normalize_element(raw_dt);
        if norm.is_empty() {
            "Quantum".to_string()
        } else {
            norm.to_string()
        }
    } else {
        String::new()
    };

    Ok((
        BattleEventBlueprint {
            event_id: be.battle_event_id as i32,
            event_sub_type: be.event_sub_type.clone(),
            team: be.team.clone(),
            level: eff_level,
            base_speed,
            base_atk,
            max_hp,
            max_sp,
            element: elem,
            have_action_delay,
            is_player_controlled: cfg["IsPlayerControlled"].as_bool().unwrap_or(false),
            ability_list,
            passive_start_abilities,
            initial_dynamics,
            skills,
            skill_list,
            skill_tags,
            elation_skills,
            default_skill_key,
        },
        collect_ab_names,
    ))
}

fn monster_to_blueprint(
    tables: &mut ExcelTables,
    ability_index: &AbilityIndex,
    m: &CompiledMonsterSpec,
) -> Result<SummonMonsterBlueprint, String> {
    let (_char_cfg, passive_starts, init_dyns) =
        collect_monster_blueprint_extras(tables, m).map_err(|e| e.to_string())?;
    let ai_json = compile_monster_ai_json(tables, ability_index, m).map_err(|e| e.to_string())?;
    let is_boss = matches!(m.rank.as_str(), "Boss" | "BigBoss" | "LittleBoss");
    let custom_value_tag_hashes: FxHashSet<i32> = m
        .custom_value_tags
        .iter()
        .map(|s| dotnet_hash(s))
        .collect();
    let phase_max_hps: Vec<f64> = m.phases.iter().map(|p| p.max_hp).collect();
    let phase_max_toughnesses: Vec<f64> = m.phases.iter().map(|p| p.max_toughness).collect();

    Ok(SummonMonsterBlueprint {
        monster_id: m.monster_id as i32,
        monster_template_id: m.monster_template_id as i32,
        name: m.name.clone(),
        rank: m.rank.clone(),
        level: m.level as i32,
        max_hp: m.phases.first().map(|p| p.max_hp).unwrap_or(m.hp),
        base_atk: m.atk,
        base_def: m.def_,
        base_speed: m.speed,
        max_toughness: m
            .phases
            .first()
            .map(|p| p.max_toughness)
            .unwrap_or(m.toughness),
        initial_distance: m.initial_distance,
        initial_delay_ratio: m.initial_delay_ratio,
        is_boss,
        weaknesses: m.weaknesses.clone(),
        damage_res: m.damage_res.clone(),
        debuff_resist: m.debuff_resist.clone(),
        effect_res: m.status_resistance,
        effect_hit_rate: m.status_probability,
        ability_list: m.ability_list.clone(),
        passive_start_abilities: passive_starts,
        initial_dynamics: init_dyns,
        custom_value_tag_hashes,
        ai_spec_json: Some(ai_json),
        max_phase: m.max_phase.max(1) as i32,
        phase_max_hps,
        phase_max_toughnesses,
        stance_count: m.stance_count.max(1) as i32,
        summon_ids: m.summon_ids.iter().map(|&id| id as i32).collect(),
    })
}

fn push_unique_id(ids: &mut Vec<i64>, id: i64) {
    if id > 0 && !ids.contains(&id) {
        ids.push(id);
    }
}

fn fixed_id(value: &Value) -> i64 {
    unwrap_excel_i64(value.get("FixedValue").or(Some(value)), 0)
}

fn collect_event_ids(kind: &str, task: &Value, events: &mut Vec<i64>) {
    match kind {
        "RPG.GameCore.CreateBattleEvent" => push_unique_id(events, fixed_id(&task["EventID"])),
        "RPG.GameCore.PreloadBattleEventByID" => {
            if let Some(ids) = task.get("BattleEventID").and_then(Value::as_array) {
                for id in ids {
                    push_unique_id(events, unwrap_excel_i64(Some(id), 0));
                }
            }
        }
        _ => {}
    }
}

fn collect_spawn_ids(kind: &str, task: &Value, avatars: &mut Vec<i64>, events: &mut Vec<i64>) {
    if kind == "RPG.GameCore.AttachAvatarChange" {
        push_unique_id(avatars, fixed_id(&task["NewAvatarID"]));
    } else {
        collect_event_ids(kind, task, events);
    }
}

fn extract_dynamic_key_hash(dk: &Value) -> Option<i32> {
    dk.get("Hash")
        .and_then(Value::as_i64)
        .map(|x| x as i32)
        .or_else(|| {
            dk.get("Value")
                .or(Some(dk))
                .and_then(Value::as_str)
                .map(dotnet_hash)
        })
}

#[derive(Default)]
struct DynamicSigns {
    non_negative: FxHashSet<i32>,
    signed: FxHashSet<i32>,
}

impl DynamicSigns {
    fn collect(&mut self, kind: &str, task: &Value) {
        let signed = match kind {
            "RPG.GameCore.SetDynamicValueInRange" => {
                if let Some(min) = task.get("Min") {
                    if unwrap_excel_f64(min.get("FixedValue").or(Some(min)), -1.0) == 0.0 {
                        if let Some(hash) = task.get("DynamicKey").and_then(extract_dynamic_key_hash) {
                            self.non_negative.insert(hash);
                        }
                    }
                }
                return;
            }
            "RPG.GameCore.SetDynamicValueByChangeValue" | "RPG.GameCore.SetDynamicValueByBPChange" => true,
            "RPG.GameCore.SetDynamicValue" | "RPG.GameCore.ByCompareDynamicValue" => {
                let compare = kind == "RPG.GameCore.ByCompareDynamicValue";
                let Some(value) = task.get(if compare { "CompareValue" } else { "Value" }) else {
                    return;
                };
                if value.get("IsDynamic").and_then(Value::as_bool) == Some(true) {
                    // A zero-minus-dynamic expression intentionally stores a negative intermediate.
                    !compare && value.get("PostfixExpr")
                        .and_then(|expr| crate::vm::ir::parse_postfix_expr(expr).ok())
                        .is_some_and(|pe| matches!(pe.ops.as_slice(), [0, 0, 1, _, 3, 17])
                            && pe.fixed_values.first().copied() == Some(0.0))
                } else {
                    let n = unwrap_excel_f64(value.get("FixedValue").or(Some(value)), 0.0);
                    n < 0.0 || (compare && n <= 0.0 && task["CompareType"] == "Less")
                }
            }
            _ => return,
        };
        if signed {
            if let Some(hash) = task
                .get("DynamicKey")
                .or_else(|| task.get("Key"))
                .and_then(extract_dynamic_key_hash)
            {
                self.signed.insert(hash);
            }
        }
    }
}

fn build_avatar_change_blueprint(
    tables: &mut ExcelTables,
    new_avatar_id: i64,
) -> Result<Option<AvatarChangeBlueprint>, String> {
    // Prefer ActivityAvatarConfig.json + ActivityAvatarSkillConfig.json (matching rust_bridge.py L1814-1891).
    if let Some(row) = tables
        .try_read_excel_rows("ActivityAvatarConfig.json")
        .iter()
        .find(|r| unwrap_excel_i64(r.get("AvatarID"), 0) == new_avatar_id)
    {
        let jp = row
            .get("JsonPath")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let ac_skill_ids: Vec<i64> = row
            .get("SkillList")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|v| unwrap_excel_i64(Some(v), 0)).filter(|&x| x > 0).collect())
            .unwrap_or_default();
        let ac_char_cfg = if !jp.is_empty() && tables.has_rel_file(&jp) {
            tables.read_rel_json(&jp).ok().cloned().unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        let mut ac_skill_params: FxHashMap<String, Vec<f64>> = FxHashMap::default();
        let mut ac_skill_sp_cost: FxHashMap<String, i32> = FxHashMap::default();
        let mut ac_skill_id_map: FxHashMap<String, i32> = FxHashMap::default();
        for srow in tables.try_read_excel_rows("ActivityAvatarSkillConfig.json") {
            let sid = unwrap_excel_i64(srow.get("SkillID"), 0);
            if sid <= 0 {
                continue;
            }
            let matches_av = if !ac_skill_ids.is_empty() {
                ac_skill_ids.contains(&sid)
            } else {
                sid / 100 == new_avatar_id
            };
            if !matches_av {
                continue;
            }
            let tkey = srow
                .get("SkillTriggerKey")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if tkey.is_empty() || ac_skill_params.contains_key(&tkey) {
                continue;
            }
            let plist: Vec<f64> = srow
                .get("ParamList")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(|p| unwrap_excel_f64(Some(p), 0.0)).collect())
                .unwrap_or_default();
            ac_skill_params.insert(tkey.clone(), plist);
            ac_skill_id_map.insert(tkey.clone(), sid as i32);
            let bp_need = unwrap_excel_f64(srow.get("BPNeed"), 0.0);
            let bp_add = unwrap_excel_f64(srow.get("BPAdd"), 0.0);
            if bp_need > 0.0 {
                ac_skill_sp_cost.insert(tkey, bp_need.round() as i32);
            } else if bp_add > 0.0 {
                ac_skill_sp_cost.insert(tkey, -(bp_add.round() as i32));
            }
        }
        let mut ac_dyn_floats: FxHashMap<i32, f64> = FxHashMap::default();
        if let Some(floats) = ac_char_cfg
            .get("DynamicValues")
            .and_then(|d| d.get("Floats"))
            .and_then(Value::as_object)
        {
            for (h_str, entry) in floats {
                let Ok(h) = h_str.parse::<i32>() else {
                    continue;
                };
                let Some(ri) = entry.get("ReadInfo") else {
                    continue;
                };
                if ri.get("Type").and_then(Value::as_str) == Some("SkillParam") {
                    let tkey = ri.get("TriggerKey").and_then(Value::as_str).unwrap_or("");
                    let idx = ri.get("Index").and_then(Value::as_i64).unwrap_or(0) as usize;
                    if let Some(val) = ac_skill_params.get(tkey).and_then(|p| p.get(idx)) {
                        ac_dyn_floats.insert(h, *val);
                    }
                }
            }
        }
        let mut skill01_ab = String::new();
        let mut passive_ab = String::new();
        if let Some(slist) = ac_char_cfg.get("SkillList").and_then(Value::as_array) {
            for sk in slist {
                let sn = sk.get("Name").and_then(Value::as_str).unwrap_or("");
                let ea = sk.get("EntryAbility").and_then(Value::as_str).unwrap_or("");
                if ea.is_empty() {
                    continue;
                }
                if sn == "Skill01" && skill01_ab.is_empty() {
                    skill01_ab = ea.to_string();
                } else if matches!(sn, "SkillP01" | "PassiveSkill01") && passive_ab.is_empty() {
                    passive_ab = ea.to_string();
                }
            }
        }
        return Ok(Some(AvatarChangeBlueprint {
            avatar_id: new_avatar_id as i32,
            skill01_ability: skill01_ab,
            skill01_sp_cost: ac_skill_sp_cost.get("Skill01").copied().unwrap_or(0),
            skill01_id: ac_skill_id_map
                .get("Skill01")
                .copied()
                .unwrap_or((new_avatar_id * 100 + 1) as i32),
            passive_ability: passive_ab,
            initial_dynamics: ac_dyn_floats,
            skill_param_bindings: Vec::new(),
        }));
    }

    let Ok(spec) = load_character(
        tables,
        &AbilityIndex::default(),
        new_avatar_id,
        0,
        None,
        false,
        &[],
    ) else {
        return Ok(None);
    };
    let mut skill01_ab = String::new();
    let mut passive_ab = String::new();
    if let Some(slist) = spec.config.get("SkillList").and_then(Value::as_array) {
        for sk in slist {
            let nm = sk.get("Name").and_then(Value::as_str).unwrap_or("");
            let ea = sk.get("EntryAbility").and_then(Value::as_str).unwrap_or("");
            if nm == "Skill01" && !ea.is_empty() {
                skill01_ab = ea.to_string();
            } else if (nm.starts_with("Passive")
                || sk.get("SkillType").and_then(Value::as_str) == Some("Passive"))
                && !ea.is_empty()
                && passive_ab.is_empty()
            {
                passive_ab = ea.to_string();
            }
        }
    }
    if passive_ab.is_empty() {
        if let Some(alist) = spec.config.get("AbilityList").and_then(Value::as_array) {
            for a in alist {
                if let Some(s) = a.as_str() {
                    if s.contains("PassiveSkill") {
                        passive_ab = s.to_string();
                        break;
                    }
                }
            }
        }
    }
    let skill01_id = tables
        .get_avatar_config(new_avatar_id, false)
        .ok()
        .flatten()
        .and_then(|av| av.get("SkillList").and_then(Value::as_array).cloned())
        .and_then(|arr| arr.first().map(|v| unwrap_excel_i64(Some(v), 0)))
        .unwrap_or(0) as i32;

    Ok(Some(AvatarChangeBlueprint {
        avatar_id: new_avatar_id as i32,
        skill01_ability: skill01_ab,
        skill01_sp_cost: -1,
        skill01_id,
        passive_ability: passive_ab,
        initial_dynamics: spec.dynamic_floats,
        skill_param_bindings: Vec::new(),
    }))
}

fn bind_equipment_modifiers(
    sim: &mut TurnSimulator,
    tables: &mut ExcelTables,
    caster: &str,
    ability: &Value,
    equipment: Option<(i64, i64)>,
    relic: Option<(i64, i64)>,
) -> Result<(), String> {
    let Some(modifiers) = ability.get("Modifiers").and_then(Value::as_object) else {
        return Ok(());
    };
    for (name, modifier) in modifiers {
        if modifier.get("DynamicValues").is_none() {
            continue;
        }
        let values = hsr_data::resolve_ability_dynamic_floats(
            tables, modifier,
            equipment.map(|(id, _)| id), equipment.map_or(1, |(_, rank)| rank),
            relic.map(|(id, _)| id), relic.map_or(0, |(_, count)| count),
        ).map_err(|e| format!("{caster}/{name}: {e}"))?;
        if !values.is_empty() {
            let ability = ability["Name"].as_str().ok_or("unnamed equipment ability")?;
            sim.world.equipment_modifier_params.entry(name.clone()).or_default().push(
                crate::vm::world::EquipmentModifierParams {
                    caster: caster.into(), ability: ability.into(), values,
                },
            );
        }
    }
    Ok(())
}

fn needs_stage_elation(sim: &mut TurnSimulator) -> bool {
    if sim.world.stage_type == "FateRin"
        || !sim.world.bundle.abilities.contains_key("StageAbility_Elation")
    {
        return false;
    }
    if !sim
        .world
        .modifier_engine
        .get_owner_modifier_uids("__LEVEL__", Some("MLevel_Elation_Common"))
        .is_empty()
    {
        return false;
    }
    let has_elation_ally = sim.world.entities.iter().any(|e| {
        !e.is_enemy
            && !e.is_countdown
            && (e.path == "Elation" || e.avatar_base_type == "Elation")
    });
    let mut should_mount = has_elation_ally;
    if !should_mount {
        sim.world.sync_views();
        let mut lv_ctx = ExecutionContext::new("__LEVEL__", "");
        lv_ctx.modifier_owner_id = Some("__LEVEL__".to_string());
        for alias in ["Elation_AllEntities", "Elation_ExtraElationSkillEntities"] {
            let spec = serde_json::json!({"$type": "RPG.GameCore.TargetAlias", "Alias": alias});
            if !crate::vm::target_alias::resolve_target_type(&sim.world, Some(&spec), &lv_ctx)
                .is_empty()
            {
                should_mount = true;
                break;
            }
        }
    }
    should_mount
}

fn sync_full_hps(sim: &mut TurnSimulator, was_full: &FxHashSet<String>) {
    for ename in was_full {
        let max_hp = sim
            .world
            .calculate_entity_stat(ename, StatType::MaxHpPercent, false, None);
        if let Some(e) = sim.world.get_entity_mut(ename) {
            if max_hp > e.current_hp && max_hp.is_finite() {
                e.current_hp = max_hp;
            }
        }
    }
}

fn apply_team_leader_stage_abilities(
    sim: &mut TurnSimulator,
    leader_name: &str,
    leader_elem: &str,
    stage: &CompiledStageSpec,
    entry_toughness_override: Option<f64>,
    steps: &mut VecDeque<EntryStep>,
) {
    if sim
        .world
        .bundle
        .global_modifiers
        .contains_key("StageAbility_MazeCommon_EnterBattle_MarkTeamLeader")
        || sim
            .world
            .bundle
            .abilities
            .contains_key("StageAbility_MazeCommon_EnterBattle_MarkTeamLeader")
    {
        sim.world.modifier_engine.add_modifier(
            &sim.world.bundle,
            crate::vm::modifier_engine::AddModifierParams {
                owner_id: leader_name,
                caster_id: "__LEVEL__",
                mod_name: "StageAbility_MazeCommon_EnterBattle_MarkTeamLeader",
                ability_name: "StageAbility_MazeCommon_EnterBattle_CheckTeamLeader",
                ..Default::default()
            },
            |_| 0.0,
        );
    }

    let entry_toughness = entry_toughness_override.unwrap_or_else(|| {
        stage
            .stage_config_data
            .get("_EntryToughness")
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(20.0)
    });

    if !(entry_toughness > 0.0 || leader_elem == "NoWeakness") {
        return;
    }

    let elem_key = match leader_elem {
        "Lightning" => "Thunder",
        other => other,
    };
    let elem_ab = format!("StageAbility_MazeCommon_EnterBattle_{elem_key}");

    if sim.world.bundle.abilities.contains_key(&elem_ab) {
        let mut eb_caster = leader_name.to_string();
        if !matches!(leader_elem, "IgnoreWeakness" | "NoWeakness")
            && sim
                .world
                .get_entity(&eb_caster)
                .is_some_and(|e| !e.element.eq_ignore_ascii_case(leader_elem))
        {
            if let Some(cand) = sim.world.entities.iter().find(|e| {
                !e.is_enemy
                    && !e.is_countdown
                    && e.element.eq_ignore_ascii_case(leader_elem)
            }) {
                eb_caster = cand.name.clone();
            }
        }
        if leader_elem != "NoWeakness" {
            steps.push_front(EntryStep::LeaderToughness(eb_caster.clone(), elem_ab.clone(), entry_toughness));
        }
        steps.push_front(EntryStep::Vm(InitStep::ability(&eb_caster, &elem_ab, false)));
    }
}

/// Build a completely initialized `t=0` `TurnSimulator` directly from `TurnBasedGameData`
/// and `BattleSetupSpec` (zero Python dependency).
pub fn build_battle(
    loader: &mut GameDataLoader,
    spec: &BattleSetupSpec,
) -> Result<TurnSimulator, String> {
    build_battle_with_hook(loader, spec, None::<fn(&mut TurnSimulator)>)
}

/// Same as `build_battle`, but invokes `pre_enter_hook` on the `TurnSimulator` right
/// between Phase 4 (wave 0 enemies initialized) and Phase 5 (techniques & `OnEnterBattle`),
/// so oracles, replay plans, and diagnostics are active during `av=0.0` opening actions.
pub fn build_battle_with_hook<F>(
    loader: &mut GameDataLoader,
    spec: &BattleSetupSpec,
    pre_enter_hook: Option<F>,
) -> Result<TurnSimulator, String>
where
    F: FnOnce(&mut TurnSimulator),
{
    let (sim, opening) = prepare_battle(loader, spec, None)?;
    enter_battle(
        sim,
        &opening,
        spec,
        loader.ability_index.as_deref().unwrap(),
        None,
        pre_enter_hook,
    )
}

type MazeAbilities = Vec<(String, Vec<f64>)>;

struct GlobalBuffs {
    avatar_ids: FxHashSet<u32>,
    avatar_props: FxHashMap<u32, FxHashMap<String, f64>>,
    before_born: MazeAbilities,
    after_born: MazeAbilities,
}

struct Reinforcements {
    summons: Vec<(i32, SummonMonsterBlueprint)>,
    waves: Vec<WaveSpec>,
}

pub(crate) struct BattleOpening {
    pub stage: CompiledStageSpec,
    moc_countdown: Option<(i64, u32)>,
    compiled_members: Vec<CompiledMemberArtifacts>,
    wave0_spawned: Vec<(String, SummonMonsterBlueprint)>,
    invasion_buff_abilities: MazeAbilities,
    extra_maze_buffs: MazeAbilities,
    char_ability_casters: FxHashMap<String, String>,
    // Report binding failures at their original phase, after any earlier VM errors.
    global_buffs: Result<GlobalBuffs, String>,
    reinforcements: Result<Reinforcements, String>,
}

pub(crate) fn prepare_battle(
    loader: &mut GameDataLoader,
    spec: &BattleSetupSpec,
    axis: Option<crate::axis::AxisSetup<'_>>,
) -> Result<(TurnSimulator, BattleOpening), String> {
    loader.ensure_ability_index().map_err(|e| e.to_string())?;
    loader.tables.ensure_avatars().map_err(|e| e.to_string())?;
    loader.tables.ensure_skill_lookup().map_err(|e| e.to_string())?;
    loader.tables.ensure_servants().map_err(|e| e.to_string())?;
    loader
        .tables
        .ensure_servant_skills()
        .map_err(|e| e.to_string())?;
    loader.tables.ensure_ranks().map_err(|e| e.to_string())?;
    loader.tables.ensure_equipments().map_err(|e| e.to_string())?;
    loader.tables.ensure_relics().map_err(|e| e.to_string())?;
    loader
        .tables
        .ensure_stage_lookup()
        .map_err(|e| e.to_string())?;
    loader.tables.ensure_status_config_tables();
    loader.tables.ensure_elation_tables();
    loader.tables.ensure_character_id_groups();
    loader.tables.ensure_common_skill_pools();
    let _ = loader.tables.load_break_base_damage_table();

    let mut sim = TurnSimulator::new();
    sim.auto_ult = spec.auto_ult;
    sim.world.auto_ult = spec.auto_ult;
    sim.world.crit_mode = spec.crit_mode.unwrap_or(CritMode::Expected);
    sim.world.sp = SkillPointManager::new(spec.initial_sp, 5, axis.is_some());
    let moc_countdown = axis.as_ref().and_then(|input| input.moc_countdown);
    if axis.is_some() {
        sim.world.strict_unknown_tasks = true;
        sim.world.native_challenge = true;
        sim.world.record_break_damage = true;
        // MoC starts with the floor's remaining budget; Peak sets its own limit on entry.
        sim.world.challenge_turn_limit = moc_countdown.map(|(_, limit)| limit);
        sim.manual_pause_on_insert = true;
    }

    // Populate global modifier status & dispel metadata
    if let Some(st_map) = &loader.tables.status_type_by_mod {
        sim.world.bundle_mut().modifier_status_types = st_map.clone();
    }
    if let Some(cd_map) = &loader.tables.can_dispel_by_mod {
        sim.world.bundle_mut().modifier_can_dispel = cd_map.clone();
    }
    if let Some(groups) = &loader.tables.character_id_groups {
        for (gname, ids) in groups {
            sim.world.character_id_groups.insert(
                gname.clone(),
                ids.iter().map(|&id| id as i32).collect(),
            );
        }
    }
    if let Some(pools) = &loader.tables.common_skill_pools {
        for (pname, defs) in pools {
            let converted: Vec<CommonSkillDef> = defs
                .iter()
                .map(|d| CommonSkillDef {
                    skill_id: d.skill_id as i32,
                    skill_name: d.skill_name.clone(),
                    skill_type: d.skill_type.clone(),
                    entry_ability: d.entry_ability.clone(),
                    ability_list: d.ability_list.clone(),
                    target_type: d.target_type.clone(),
                    usable_conditions: d.usable_conditions.clone(),
                    is_silence: d.is_silence,
                })
                .collect();
            sim.world
                .common_skill_pools
                .insert(pname.clone(), converted);
        }
    }
    // Populate MazeBuff ability & param lookup tables
    let mut mb_abilities: FxHashMap<i64, Vec<(String, Vec<f64>)>> = FxHashMap::default();
    let mut mb_params: FxHashMap<i64, Vec<f64>> = FxHashMap::default();
    for (idx_map, map_opt) in [&loader.tables.maze_buffs, &loader.tables.avatar_maze_buffs]
        .iter()
        .enumerate()
    {
        if let Some(mb) = map_opt {
            for (&tid, row) in mb {
                let params: Vec<f64> = row
                    .get("ParamList")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().map(|p| unwrap_excel_f64(Some(p), 0.0)).collect())
                    .unwrap_or_default();
                if idx_map == 0 {
                    mb_params.entry(tid).or_insert_with(|| params.clone());
                }
                let ab_key = row
                    .get("InBattleBindingKey")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if ab_key.is_empty() {
                    continue;
                }
                mb_abilities
                    .entry(tid)
                    .or_default()
                    .push((ab_key.to_string(), params));
            }
        }
    }
    *sim.world.maze_buff_abilities = mb_abilities;
    *sim.world.maze_buff_params = mb_params;

    // Compile stage
    let (stage, axis, setup_only) = if let Some(input) = axis {
        (
            input.stage,
            Some((input.loadouts, input.avatars)),
            input.setup_only,
        )
    } else {
        let ab_idx = loader.ability_index.as_ref().unwrap();
        let stage = load_stage(&mut loader.tables, ab_idx, spec.stage_id).map_err(|e| e.to_string())?;
        (stage, None, None)
    };
    sim.world.bundle_mut().monster_random_pools.clone_from(&stage.monster_random_pools);
    sim.world.stage_type = stage.stage_type.clone();
    sim.world.stage_id = stage.stage_id as i32;
    sim.world.stage_level = stage.hard_level_curve.level.max(1) as i32;
    sim.world.has_cycle_aha_extra_turn = stage.has_cycle_aha_extra_turn;
    sim.world
        .hard_level_ratios
        .insert("HPRatio".to_string(), stage.hard_level_curve.hp_ratio);
    sim.world
        .hard_level_ratios
        .insert("AttackRatio".to_string(), stage.hard_level_curve.atk_ratio);
    sim.world
        .hard_level_ratios
        .insert("DefenceRatio".to_string(), stage.hard_level_curve.def_ratio);
    sim.world
        .hard_level_ratios
        .insert("SpeedRatio".to_string(), stage.hard_level_curve.speed_ratio);
    sim.world
        .hard_level_ratios
        .insert("StanceRatio".to_string(), stage.hard_level_curve.stance_ratio);

    let extra_maze_buffs = resolve_maze_buff_abilities(&mut loader.tables, &spec.extra_maze_buff_ids)
        .map_err(|e| e.to_string())?;
    let invasion_info = resolve_stage_invasion(&mut loader.tables, spec.stage_id);
    let invasion_buff_abilities = if let Some(ref inv) = invasion_info {
        *sim.world.invasion_monster_params = inv.monster_params.clone();
        sim.world.invasion_monster_rules = inv
            .monster_rules
            .iter()
            .map(|(&mid, pat)| (mid as i32, pat.clone()))
            .collect();
        if inv.maze_buff_id > 0 {
            resolve_maze_buff_abilities(&mut loader.tables, &[inv.maze_buff_id])
                .map_err(|e| e.to_string())?
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    // Compile all team members
    let mut compiled_members: Vec<CompiledMemberArtifacts> = Vec::with_capacity(spec.team.len());
    for member in &spec.team {
        let entity_name = if member.name.is_empty() {
            format!("UID_{}", member.avatar_id)
        } else {
            member.name.clone()
        };

        let (mut trained_str_map, tree_disabled) = parse_skill_tree_overrides(
            &mut loader.tables,
            member.avatar_id,
            &member.skill_tree,
            member.enhanced,
        )
        .map_err(|e| e.to_string())?;
        for (k, v) in &member.skill_levels {
            trained_str_map.insert(k.clone(), *v);
        }
        let mut all_disabled = member.disabled_traces.clone();
        for dt in tree_disabled {
            if !all_disabled.contains(&dt) {
                all_disabled.push(dt);
            }
        }

        let char_spec = {
            let ab_idx = loader.ability_index.as_ref().unwrap();
            hsr_data::character::load_character_with_ex_ranks(
                &mut loader.tables,
                ab_idx,
                member.avatar_id,
                member.eidolon,
                if trained_str_map.is_empty() {
                    None
                } else {
                    Some(&trained_str_map)
                },
                member.enhanced,
                &all_disabled,
                &member.ex_ranks,
            )
            .map_err(|e| e.to_string())?
        };

        let av_cfg = loader
            .tables
            .get_avatar_config(member.avatar_id, member.enhanced)
            .map_err(|e| e.to_string())?
            .unwrap_or(Value::Null);
        let avatar_base_type = av_cfg
            .get("AvatarBaseType")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        let (
            skill_set,
            skill_props,
            elation_skills,
            entity_skill_list,
            entity_skills_by_key,
            hold_turn_skills,
            damaging_control_skills,
            entity_skill_tags,
        ) = {
            let ab_idx = loader.ability_index.as_ref().unwrap();
            build_skill_set_and_props(&mut loader.tables, ab_idx, &char_spec, false)?
        };
        let passive_abilities = collect_passive_abilities(&char_spec);

        // Light Cone (skip if LC AvatarBaseType mismatches character's AvatarBaseType)
        let lc_ability = if let Some(lc_id) = member.light_cone_id {
            loader.tables.ensure_equipments().map_err(|e| e.to_string())?;
            let lc_type = loader
                .tables
                .equipments
                .as_ref()
                .and_then(|m| m.get(&lc_id))
                .and_then(|r| r.get("AvatarBaseType"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if !lc_type.is_empty() && !avatar_base_type.is_empty() && lc_type != avatar_base_type {
                None
            } else {
                let ab_idx = loader.ability_index.as_ref().unwrap();
                let rank = member.light_cone_superimposition;
                if let Some((name, ability, values)) = get_equipment_ability(
                    &mut loader.tables, ab_idx, lc_id, rank,
                ).map_err(|e| e.to_string())? {
                    bind_equipment_modifiers(&mut sim, &mut loader.tables, &entity_name, ability, Some((lc_id, rank)), None)?;
                    Some((name, values))
                } else {
                    None
                }
            }
        } else {
            None
        };

        // Relics
        let relic_pairs = normalize_relic_pairs(&member.relic_sets);
        let mut relic_abilities = Vec::new();
        for (sid, pcs) in relic_pairs {
            let ab_idx = loader.ability_index.as_ref().unwrap();
            if let Some((ab_n, ability, dyn_m)) =
                get_relic_ability(&mut loader.tables, ab_idx, sid, pcs)
                    .map_err(|e| e.to_string())?
            {
                bind_equipment_modifiers(&mut sim, &mut loader.tables, &entity_name, ability, None, Some((sid, pcs)))?;
                relic_abilities.push((ab_n, dyn_m));
            }
        }

        // Servant blueprint
        let mut servant_ability_stance_lists = FxHashMap::default();
        let mut servant_ability_stance_damage_types = FxHashMap::default();
        let mut servant_preload_abilities: Vec<String> = Vec::new();
        let servant_bp = if let Some(sv_id) = char_spec.servant_id {
            let sv_spec = load_servant(
                &mut loader.tables,
                sv_id,
                Some(member.avatar_id),
                member.eidolon,
                if trained_str_map.is_empty() {
                    None
                } else {
                    Some(&trained_str_map)
                },
            )
            .map_err(|e| e.to_string())?;
            let inh = get_servant_base_inheritance(&mut loader.tables, sv_id, member.eidolon)
                .map_err(|e| e.to_string())?;
            let (sv_ss, _sv_props, _sv_el, _sv_sl, _sv_sk_by_key, _sv_ht, _sv_dc, _sv_tags) = {
                let ab_idx = loader.ability_index.as_ref().unwrap();
                build_skill_set_and_props(&mut loader.tables, ab_idx, &sv_spec, true)?
            };
            let sv_passives = collect_passive_abilities(&sv_spec);
            let is_player_controlled = sv_spec
                .config
                .get("IsPlayerControlled")
                .or_else(|| sv_spec.config.get("PlayerControl"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut sv_skill_ids_by_key: FxHashMap<String, i32> = FxHashMap::default();
            if let Some(sv_sids) = loader
                .tables
                .servants
                .as_ref()
                .and_then(|m| m.get(&sv_id))
                .and_then(|r| r.get("SkillIDList"))
                .and_then(Value::as_array)
            {
                if let Some(sv_skill_rows) = loader.tables.servant_skills.as_ref() {
                    for sid_v in sv_sids {
                        let sid = unwrap_excel_i64(Some(sid_v), 0);
                        if sid <= 0 {
                            continue;
                        }
                        if let Some(row) = sv_skill_rows.get(&(sid, 1)) {
                            if let Some(tkey) = row.get("SkillTriggerKey").and_then(Value::as_str) {
                                if !tkey.is_empty() {
                                    sv_skill_ids_by_key.insert(tkey.to_string(), sid as i32);
                                }
                            }
                        }
                    }
                }
            }
            servant_ability_stance_lists = sv_spec.ability_stance_lists.clone();
            servant_ability_stance_damage_types = sv_spec.ability_stance_damage_types.clone();
            servant_preload_abilities = sv_spec.ability_names.clone();
            // Keep ServantBlueprint.ability_list strictly to sv_cfg["AbilityList"]
            // (matching rust_bridge.py L1726); all other skill/passive abilities are preloaded via seed_abilities.
            let sv_cfg_ab_list: Vec<String> = sv_spec
                .config
                .get("AbilityList")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            Some(ServantBlueprint {
                servant_id: sv_id as i32,
                name: loader.tables.get_servant_name(sv_id),
                hp_base: inh.hp_base,
                hp_inherit: inh.hp_inherit,
                speed_base: inh.speed_base,
                speed_inherit: inh.speed_inherit,
                ability_list: sv_cfg_ab_list,
                passive_start_abilities: sv_passives,
                initial_dynamics: sv_spec.dynamic_floats,
                basic_ability: sv_ss.basic_ability,
                skill_ability: sv_ss.skill_ability,
                skill_abilities_by_key: sv_ss.skill_abilities_by_key,
                skill_sp_bases: sv_ss.skill_sp_bases,
                skill_ids_by_key: sv_skill_ids_by_key,
                skill_target_infos: sv_ss.skill_target_infos,
                is_player_controlled,
            })
        } else {
            None
        };

        compiled_members.push(CompiledMemberArtifacts {
            entity_name,
            setup: member.clone(),
            char_spec,
            skill_set,
            passive_abilities,
            lc_ability,
            relic_abilities,
            servant_bp,
            servant_preload_abilities,
            servant_ability_stance_lists,
            servant_ability_stance_damage_types,
            skill_props,
            elation_skills,
            entity_skill_list,
            entity_skills_by_key,
            hold_turn_skills,
            damaging_control_skills,
            entity_skill_tags,
            avatar_base_type,
        });
    }

    // Compile stage and monster-referenced battle events
    let mut compiled_be_bps: Vec<BattleEventBlueprint> = Vec::new();
    let mut be_preload_abilities: Vec<String> = Vec::new();
    let mut seen_be_ids: FxHashSet<i64> = FxHashSet::default();
    let mut push_be = |be: &CompiledBattleEventSpec| -> Result<(), String> {
        if seen_be_ids.insert(be.battle_event_id) {
            let ab_idx = loader.ability_index.as_ref().unwrap();
            let (bp, collect_abs) = compile_battle_event_blueprint(
                &mut loader.tables,
                ab_idx,
                be,
                stage.level,
                &stage.hard_level_curve,
            )?;
            compiled_be_bps.push(bp);
            be_preload_abilities.extend(collect_abs);
        }
        Ok(())
    };
    for be in &stage.battle_events {
        push_be(be)?;
    }
    for w in &stage.waves {
        for mon in &w.monsters {
            for be in &mon.battle_events {
                push_be(be)?;
            }
        }
        for sm in w.summon_monsters.values() {
            for be in &sm.battle_events {
                push_be(be)?;
            }
        }
    }
    for sm in stage.summon_monsters.values() {
        for be in &sm.battle_events {
            push_be(be)?;
        }
    }

    // Collect seed ability names for transitive compilation
    let mut seed_abilities: Vec<String> = Vec::new();
    // The ordered closure already filters duplicates before processing a name.
    let mut push_seed = |s: &str| {
        if !s.is_empty() {
            seed_abilities.push(s.to_string());
        }
    };

    for m in &compiled_members {
        for ab in &m.char_spec.ability_names {
            push_seed(ab);
        }
        for ab in &m.passive_abilities {
            push_seed(ab);
        }
        if let Some((ref ab, _)) = m.lc_ability {
            push_seed(ab);
        }
        for (ab, _) in &m.relic_abilities {
            push_seed(ab);
        }
        if let Some(ref sbp) = m.servant_bp {
            for ab in &sbp.ability_list {
                push_seed(ab);
            }
            for ab in &sbp.passive_start_abilities {
                push_seed(ab);
            }
        }
        for ab in &m.servant_preload_abilities {
            push_seed(ab);
        }
    }
    for be in &compiled_be_bps {
        for ab in &be.ability_list {
            push_seed(ab);
        }
        for ab in &be.passive_start_abilities {
            push_seed(ab);
        }
    }
    for ab in &be_preload_abilities {
        push_seed(ab);
    }
    for w in &stage.waves {
        if let Some(ref wab) = w.wave_ability {
            push_seed(wab);
        }
        for mon in &w.monsters {
            for ab in &mon.ability_list {
                push_seed(ab);
            }
            if let Ok((cfg, passive_starts, _dyns)) =
                collect_monster_blueprint_extras(&mut loader.tables, mon)
            {
                for ab in &passive_starts {
                    push_seed(ab);
                }
                if let Some(slist) = cfg.get("SkillList").and_then(Value::as_array) {
                    for sk in slist {
                        if let Some(ea) = sk.get("EntryAbility").and_then(Value::as_str) {
                            push_seed(ea);
                        }
                    }
                }
            }
        }
        for sm in w.summon_monsters.values() {
            for ab in &sm.ability_list {
                push_seed(ab);
            }
            if let Ok((cfg, passive_starts, _dyns)) =
                collect_monster_blueprint_extras(&mut loader.tables, sm)
            {
                for ab in &passive_starts {
                    push_seed(ab);
                }
                if let Some(slist) = cfg.get("SkillList").and_then(Value::as_array) {
                    for sk in slist {
                        if let Some(ea) = sk.get("EntryAbility").and_then(Value::as_str) {
                            push_seed(ea);
                        }
                    }
                }
            }
        }
    }
    for sm in stage.summon_monsters.values() {
        for ab in &sm.ability_list {
            push_seed(ab);
        }
        if let Ok((cfg, passive_starts, _dyns)) =
            collect_monster_blueprint_extras(&mut loader.tables, sm)
        {
            for ab in &passive_starts {
                push_seed(ab);
            }
            if let Some(slist) = cfg.get("SkillList").and_then(Value::as_array) {
                for sk in slist {
                    if let Some(ea) = sk.get("EntryAbility").and_then(Value::as_str) {
                        push_seed(ea);
                    }
                }
            }
        }
    }
    for (ab, _) in &stage.stage_affix_abilities {
        push_seed(ab);
    }
    for (ab, _) in &extra_maze_buffs {
        push_seed(ab);
    }
    for (ab, _) in &invasion_buff_abilities {
        push_seed(ab);
    }
    for pool in sim.world.common_skill_pools.values() {
        for sk in pool {
            push_seed(&sk.entry_ability);
            for ab in &sk.ability_list {
                push_seed(ab);
            }
        }
    }
    for affixes in sim.world.maze_buff_abilities.values() {
        for (ab, _) in affixes {
            push_seed(ab);
        }
    }
    push_seed("StageAbility_BattleCommonRule");
    push_seed("StageAbility_Elation");
    push_seed("Elation_BaseSkill_Extra");
    push_seed("Monster_Common_PassiveSkill_StanceBreak_Action");
    push_seed("StageAbility_MazeCommon_EnterBattle_MarkTeamLeader");
    for elem in [
        "Physical",
        "Fire",
        "Ice",
        "Thunder",
        "Wind",
        "Quantum",
        "Imaginary",
        "IgnoreWeakness",
        "NoWeakness",
    ] {
        push_seed(&format!("StageAbility_MazeCommon_EnterBattle_{elem}"));
    }

    // Also include AvatarGlobalBuffConfig abilities & AvatarChange target abilities
    let global_buff_rows = if axis.is_some() {
        loader.tables.read_excel_rows("AvatarGlobalBuffConfig.json")
            .map_err(|e| format!("AvatarGlobalBuffConfig: {e}"))?
    } else {
        loader.tables.try_read_excel_rows("AvatarGlobalBuffConfig.json")
    }.to_vec();
    for grow in &global_buff_rows {
        let mb_id = unwrap_excel_i64(grow.get("MazeBuffID"), 0);
        if mb_id > 0 {
            if let Ok(abs) = resolve_maze_buff_abilities(&mut loader.tables, &[mb_id]) {
                for (ab, _) in abs {
                    push_seed(&ab);
                }
            }
        }
    }

    let ab_idx = loader.ability_index.as_ref().unwrap();
    let mut traversal = ab_idx.traversal();
    let mut signs = DynamicSigns::default();
    let mut avatar_change_ids = Vec::new();
    let mut extra_be_ids = Vec::new();
    // Global spawns are independent of the ability closure. Merge in the original order.
    let scan_globals = || {
        let mut avatars = Vec::new();
        let mut events = Vec::new();
        for modifier in ab_idx.global_modifiers.values() {
            visit_tasks(modifier, &mut |kind, task| {
                collect_spawn_ids(kind, task, &mut avatars, &mut events);
            });
        }
        (avatars, events)
    };
    let (global_avatars, global_events) = std::thread::scope(|scope| {
        let parallel = !cfg!(target_arch = "wasm32")
            && ab_idx.global_modifiers.len() >= 1024
            && std::thread::available_parallelism().is_ok_and(|n| n.get() > 1);
        let worker = if parallel {
            std::thread::Builder::new().spawn_scoped(scope, scan_globals).ok()
        } else {
            None
        };
        traversal.collect(seed_abilities.iter().map(String::as_str), |kind, task| {
            signs.collect(kind, task);
            collect_spawn_ids(kind, task, &mut avatar_change_ids, &mut extra_be_ids);
        });
        worker.map_or_else(scan_globals, |worker| worker.join().unwrap())
    });
    for id in global_avatars {
        push_unique_id(&mut avatar_change_ids, id);
    }
    for id in global_events {
        push_unique_id(&mut extra_be_ids, id);
    }
    for core_be_id in [70001i64, 70002i64] {
        push_unique_id(&mut extra_be_ids, core_be_id);
    }
    let mut be_queue: std::collections::VecDeque<i64> = extra_be_ids.into_iter().collect();
    while let Some(bid) = be_queue.pop_front() {
        if seen_be_ids.contains(&bid) {
            continue;
        }
        if loader
            .tables
            .battle_events
            .as_ref()
            .is_some_and(|m| m.contains_key(&bid))
        {
            if let Ok(be_spec) = hsr_data::stage::compile_battle_event(
                &mut loader.tables,
                bid,
                Some(&stage.hard_level_curve),
            ) {
                let ab_idx = loader.ability_index.as_ref().unwrap();
                let (bp, collect_abs) = compile_battle_event_blueprint(
                    &mut loader.tables,
                    ab_idx,
                    &be_spec,
                    stage.level,
                    &stage.hard_level_curve,
                )?;
                let mut nested_be_ids = Vec::new();
                for ab in bp
                    .ability_list
                    .iter()
                    .chain(bp.passive_start_abilities.iter())
                    .chain(collect_abs.iter())
                {
                    if !ab.is_empty() {
                        seed_abilities.push(ab.clone());
                    }
                    if let Some(ab_v) = ab_idx.get_ability(ab) {
                        visit_tasks(ab_v, &mut |kind, task| {
                            collect_event_ids(kind, task, &mut nested_be_ids);
                        });
                    }
                }
                for nbid in nested_be_ids {
                    if !seen_be_ids.contains(&nbid) {
                        be_queue.push_back(nbid);
                    }
                }
                seen_be_ids.insert(bid);
                compiled_be_bps.push(bp);
            }
        }
    }
    let mut avatar_change_bps = Vec::new();
    for nid in avatar_change_ids {
        if let Some(bp) = build_avatar_change_blueprint(&mut loader.tables, nid)? {
            if !bp.skill01_ability.is_empty() {
                if !seed_abilities.contains(&bp.skill01_ability) {
                    seed_abilities.push(bp.skill01_ability.clone());
                }
                let p2 = bp.skill01_ability.replace("_Phase01", "_Phase02");
                if p2 != bp.skill01_ability && !seed_abilities.contains(&p2) {
                    seed_abilities.push(p2);
                }
            }
            if !bp.passive_ability.is_empty() && !seed_abilities.contains(&bp.passive_ability) {
                seed_abilities.push(bp.passive_ability.clone());
            }
            avatar_change_bps.push(bp);
        }
    }

    // Extra seeds can change breadth-first order, but previously scanned edges remain valid.
    let (final_abs, non_neg_hashes, signed_dyn_hashes) = {
        let (names, _, _) = traversal.collect(seed_abilities.iter().map(String::as_str), |kind, task| {
            signs.collect(kind, task);
        });
        (names, signs.non_negative, signs.signed)
    };

    // A one-shot setup must finish all monster and reinforcement lookups before splitting.
    if setup_only.is_none() {
        sim.world
            .bundle_mut()
            .load_index(loader.ability_index.as_ref().unwrap(), &final_abs);
    }

    // Register BattleEvent & AvatarChange blueprints
    for bp in compiled_be_bps {
        sim.world.battle_event_blueprints.insert(bp.event_id, bp);
    }
    for bp in avatar_change_bps {
        sim.world.avatar_change_blueprints.insert(bp.avatar_id, bp);
    }

    // Build and add Team Entities
    for (idx, m) in compiled_members.iter().enumerate() {
        let stats = get_avatar_base_stats(
            &mut loader.tables,
            m.setup.avatar_id,
            m.setup.level,
            m.setup.promotion,
        )
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("AvatarID {} stats not found", m.setup.avatar_id))?;

        let eid = EntityId((idx + 1) as u32);
        let mut ent = Entity::new(
            eid,
            m.entity_name.clone(),
            stats.base_spd,
            stats.base_hp,
            false,
        );
        ent.avatar_id = m.setup.avatar_id as u32;
        ent.eidolon = m.setup.eidolon as u8;
        ent.level = m.setup.level as i32;
        ent.element = stats.element.clone();
        ent.path = stats.path.clone();
        ent.avatar_base_type = m.avatar_base_type.clone();
        ent.base_white_hp = stats.base_hp;
        ent.base_white_atk = stats.base_atk;
        ent.base_white_def = stats.base_def;
        ent.base_white_speed = stats.base_spd;
        ent.base_atk = stats.base_atk;
        ent.base_def = stats.base_def;
        ent.base_aggro = stats.base_aggro;
        ent.max_energy = stats.max_energy;
        ent.uses_special_sp = m.char_spec.uses_special_sp;
        ent.damaging_control_skills = m.damaging_control_skills.clone();
        ent.damaging_skill_keys = m.skill_set.damaging_skill_keys.clone();
        ent.dynamic_target_skill_keys = m.skill_set.dynamic_target_skill_keys.clone();
        ent.skill_tags = m.entity_skill_tags.clone();
        ent.policy = m.setup.policy.clone();
        ent.default_ally_target = m.setup.default_ally_target.clone();

        if let Some((loadouts, _)) = axis {
            loadouts[idx].apply(&mut ent)?;
        } else if let Some(ref panel) = m.setup.pre_battle_panel {
            apply_pre_battle_panel(&mut ent, panel);
        }

        // Initial energy
        let explicit_ep = m
            .setup
            .initial_energy
            .or_else(|| spec.initial_energies.get(&m.entity_name).copied())
            .or_else(|| {
                spec.initial_energies
                    .get(&m.setup.avatar_id.to_string())
                    .copied()
            });
        if let Some(ep) = explicit_ep {
            ent.energy = ep.clamp(0.0, ent.max_energy);
        } else if !ent.uses_special_sp {
            let ratio = axis.map_or(0.5, |(_, avatars)| avatars[idx].initial_energy_ratio);
            ent.energy = ratio * ent.max_energy;
        } else {
            ent.energy = 0.0;
        }

        // Override initial HP
        let explicit_hp = m
            .setup
            .initial_hp
            .or_else(|| spec.override_initial_hps.get(&m.entity_name).copied())
            .or_else(|| {
                spec.override_initial_hps
                    .get(&m.setup.avatar_id.to_string())
                    .copied()
            });
        if let Some(hp) = explicit_hp {
            ent.current_hp = hp.clamp(1.0, ent.base_max_hp.max(hp));
            ent.hp_explicitly_set = true;
        }

        sim.add_entity(ent, m.skill_set.clone());
        if axis.is_some() {
            for skill in m.char_spec.config["SkillList"].as_array().into_iter().flatten() {
                if let (Some(key), Some(use_type)) = (skill["Name"].as_str(), skill["UseType"].as_str()) {
                    if !key.is_empty() && !use_type.is_empty() {
                        sim.set_skill_use_type(&m.entity_name, key, use_type);
                    }
                }
            }
        }

        // Dynamic values & rank activation
        for (&dh, &dv) in &m.char_spec.dynamic_floats {
            sim.world
                .entity_dynamics
                .insert((m.entity_name.clone(), dh), dv);
        }
        for &kh in &non_neg_hashes {
            sim.world
                .non_negative_dynamics
                .insert((m.entity_name.clone(), kh));
        }
        if let Some(c_floats) = m
            .char_spec
            .config
            .get("DynamicValues")
            .and_then(|d| d.get("Floats"))
            .and_then(Value::as_object)
        {
            for (h_str, f_def) in c_floats {
                if f_def
                    .get("ReadInfo")
                    .and_then(|ri| ri.get("Type"))
                    .and_then(Value::as_str)
                    == Some("None")
                {
                    if let Ok(kh) = h_str.parse::<i32>() {
                        if !signed_dyn_hashes.contains(&kh) {
                            sim.world
                                .non_negative_dynamics
                                .insert((m.entity_name.clone(), kh));
                        }
                    }
                }
            }
        }
        if !m.char_spec.disabled_traces.is_empty() {
            sim.world
                .disabled_traces
                .insert(m.entity_name.clone(), m.char_spec.disabled_traces.clone());
        }
        for &rk in &m.char_spec.unlocked_ranks {
            sim.world
                .rank_activated
                .insert((m.entity_name.clone(), rk as i32));
            if (1..=6).contains(&rk) {
                if let Ok(hashes) = loader.tables.get_rank_trigger_hashes(rk) {
                    for rh in hashes {
                        sim.world
                            .rank_activated
                            .insert((m.entity_name.clone(), rh));
                    }
                }
                for rname in [format!("Rank0{rk}"), format!("Rank{rk}")] {
                    sim.world
                        .rank_activated
                        .insert((m.entity_name.clone(), crate::expr::dotnet_hash(&rname)));
                }
            }
        }
        for (sk_key, props) in &m.skill_props {
            sim.world
                .entity_skill_props
                .insert((m.entity_name.clone(), sk_key.clone()), props.clone());
        }
        {
            let mut by_tkey: FxHashMap<String, Vec<(i32, usize)>> = FxHashMap::default();
            if let Some(c_floats) = m
                .char_spec
                .config
                .get("DynamicValues")
                .and_then(|d| d.get("Floats"))
                .and_then(Value::as_object)
            {
                for (h_str, f_def) in c_floats {
                    let Ok(kh) = h_str.parse::<i32>() else {
                        continue;
                    };
                    let Some(ri) = f_def.get("ReadInfo") else {
                        continue;
                    };
                    if ri.get("Type").and_then(Value::as_str) == Some("SkillParam") {
                        let tkey = ri.get("TriggerKey").and_then(Value::as_str).unwrap_or("");
                        let idx = ri.get("Index").and_then(Value::as_i64).unwrap_or(0) as usize;
                        if !tkey.is_empty() {
                            by_tkey.entry(tkey.to_string()).or_default().push((kh, idx));
                        }
                    }
                }
            }
            if !by_tkey.is_empty() {
                if let Ok(Some(av)) = loader
                    .tables
                    .get_avatar_config(m.char_spec.unit_id, m.char_spec.enhanced)
                {
                    let skill_ids: Vec<i64> = av
                        .get("SkillList")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().map(|v| unwrap_excel_i64(Some(v), 0)).collect())
                        .unwrap_or_default();
                    if let Some(av_skills) = loader.tables.skill_rows(false) {
                        for sid in skill_ids {
                            let cur_lv = m.char_spec.skill_levels.get(&sid).copied().unwrap_or(1);
                            let max_lv = loader
                                .tables
                                .avatar_skill_max_lv
                                .as_ref()
                                .and_then(|mm| mm.get(&sid).copied())
                                .unwrap_or(cur_lv)
                                .max(cur_lv);
                            let tkey = av_skills
                                .get(&(sid, cur_lv))
                                .or_else(|| av_skills.get(&(sid, 1)))
                                .and_then(|r| r.get("SkillTriggerKey"))
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            if let Some(bindings) = by_tkey.get(&tkey) {
                                let mut entries: Vec<(i64, Vec<(i32, f64)>)> = Vec::new();
                                for lv in 1..=max_lv {
                                    if let Some(row) = av_skills.get(&(sid, lv)) {
                                        let plist = row
                                            .get("ParamList")
                                            .and_then(Value::as_array);
                                        let mut vals = Vec::new();
                                        for &(kh, idx) in bindings {
                                            if let Some(pv) = plist.and_then(|pl| pl.get(idx)) {
                                                vals.push((kh, unwrap_excel_f64(Some(pv), 0.0)));
                                            }
                                        }
                                        if !vals.is_empty() {
                                            entries.push((lv, vals));
                                        }
                                    }
                                }
                                if !entries.is_empty() {
                                    sim.world
                                        .avatar_skill_level_dynamics
                                        .insert((m.entity_name.clone(), tkey), (cur_lv, entries));
                                }
                            }
                        }
                    }
                }
            }
        }
        if !m.elation_skills.is_empty() {
            sim.world
                .entity_elation_skills
                .insert(m.entity_name.clone(), m.elation_skills.clone());
        }
        if !m.entity_skill_list.is_empty() {
            sim.world
                .entity_skill_lists
                .insert(m.entity_name.clone(), m.entity_skill_list.clone());
        }
        if !m.entity_skills_by_key.is_empty() {
            sim.world
                .entity_skills_by_key
                .insert(m.entity_name.clone(), m.entity_skills_by_key.clone());
        }
        if !m.hold_turn_skills.is_empty() {
            sim.world
                .entity_hold_turn_skills
                .insert(m.entity_name.clone(), m.hold_turn_skills.clone());
        }
        if let Some(ref sbp) = m.servant_bp {
            sim.world
                .servant_blueprints
                .insert(sbp.servant_id, sbp.clone());
            for (ab_n, stance_vals) in &m.servant_ability_stance_lists {
                for (i, &val) in stance_vals.iter().enumerate() {
                    if i < BUILTIN_STANCE_HASHES.len() {
                        sim.world.set_equip_dynamic(
                            sbp.name.clone(),
                            ab_n.clone(),
                            BUILTIN_STANCE_HASHES[i],
                            val,
                        );
                    }
                }
            }
            for (ab_n, sdt) in &m.servant_ability_stance_damage_types {
                sim.world
                    .ability_stance_damage_types
                    .insert(ab_n.clone(), sdt.clone());
            }
        }
        for (ab_n, stance_vals) in &m.char_spec.ability_stance_lists {
            for (i, &val) in stance_vals.iter().enumerate() {
                if i < BUILTIN_STANCE_HASHES.len() {
                    sim.world.set_equip_dynamic(
                        m.entity_name.clone(),
                        ab_n.clone(),
                        BUILTIN_STANCE_HASHES[i],
                        val,
                    );
                }
            }
        }
        for (ab_n, sdt) in &m.char_spec.ability_stance_damage_types {
            sim.world
                .ability_stance_damage_types
                .insert(ab_n.clone(), sdt.clone());
        }
    }

    // Spawn Wave 0 enemy entities BEFORE Phase 1 (matching Python TurnSimulator(entities=list(team) + list(wave0_enemies))),
    // so Phase 2/3 stage affixes, Wave 0 abilities (e.g. PF +400% MaxHP), and OnListenCharacterCreate see Wave 0 enemies.
    // Monster dynamic values & passive abilities are still initialized in Phase 4 (matching stage_director.py).
    let mut wave0_spawned: Vec<(String, SummonMonsterBlueprint)> = Vec::new();
    if let Some(w0) = stage.waves.first() {
        for (&sid, sm) in &w0.summon_monsters {
            let sbp = monster_to_blueprint(&mut loader.tables, loader.ability_index.as_ref().unwrap(), sm)?;
            sim.world.summon_blueprints.insert(sid as i32, sbp);
        }

        let is_inf = stage.stage_infinite_group_id.is_some();
        let mut wave0_bps = Vec::with_capacity(w0.monsters.len());
        for mon in &w0.monsters {
            wave0_bps.push(monster_to_blueprint(
                &mut loader.tables,
                loader.ability_index.as_ref().unwrap(),
                mon,
            )?);
        }

        if is_inf {
            sim.world.is_infinite_wave = true;
            sim.world.infinite_wave_pool = wave0_bps
                .iter()
                .map(|bp| (bp.clone(), w0.elite_group as i32))
                .collect();
            sim.world.infinite_wave_cursor = 0;
            let max_c = w0
                .max_monster_count
                .map(|v| v as usize)
                .filter(|&v| v > 0)
                .unwrap_or(wave0_bps.len());
            sim.world.infinite_wave_max_count = max_c;
            let max_f = w0
                .max_teammate_count
                .map(|v| v as usize)
                .filter(|&v| v > 0)
                .unwrap_or(5);
            sim.world.infinite_wave_max_field = max_f;

            let limit = sim.world.infinite_wave_pool.len().min(max_c);
            let mut fmt_cnt = 0usize;
            while sim.world.infinite_wave_cursor < limit && fmt_cnt < max_f {
                let (bp, _) = sim.world.infinite_wave_pool[sim.world.infinite_wave_cursor].clone();
                sim.world.infinite_wave_cursor += 1;
                let is_ctrl = bp
                    .ability_list
                    .iter()
                    .any(|a| a == "Monster_XP_MonsterGroup_00_PassiveSkillInitiate");
                let ename = sim.spawn_wave_enemy_from_blueprint(&bp, is_ctrl);
                if !is_ctrl {
                    if let Some(e) = sim.world.get_entity_mut(&ename) {
                        e.infinite_formation_slot = Some(fmt_cnt);
                    }
                    fmt_cnt += 1;
                }
                wave0_spawned.push((ename, bp));
            }
        } else {
            for bp in wave0_bps {
                let is_ctrl = bp
                    .ability_list
                    .iter()
                    .any(|a| a == "Monster_XP_MonsterGroup_00_PassiveSkillInitiate");
                let ename = sim.spawn_wave_enemy_from_blueprint(&bp, is_ctrl);
                wave0_spawned.push((ename, bp));
            }
        }
        sim.sync_newly_summoned_enemies();
    }

    let pending = setup_only.as_ref().map(|_| final_abs.as_slice());
    let global_buffs = compile_global_buffs(loader, spec, &sim, &global_buff_rows, pending);
    let reinforcements = compile_reinforcements(loader, &stage);
    if let Some(setup_only) = setup_only {
        let index = loader.ability_index.as_mut().unwrap();
        setup_only.abilities = split_setup_abilities(index, &final_abs);
        sim.world.bundle_mut().load_index(index, &final_abs);
    }
    let char_ability_casters: FxHashMap<String, String> = {
        let mut map = FxHashMap::default();
        if let Some(amb) = loader.tables.avatar_maze_buffs.as_ref() {
            for &bid in &spec.extra_maze_buff_ids {
                let Some(row) = amb.get(&bid) else {
                    continue;
                };
                if row.get("InBattleBindingType").and_then(Value::as_str)
                    != Some("CharacterAbility")
                {
                    continue;
                }
                let Some(bkey) = row
                    .get("InBattleBindingKey")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let base_aid = bid / 100;
                if let Some(member) = compiled_members.iter().find(|m| {
                    let aid = m.setup.avatar_id;
                    aid == base_aid
                        || ((8001..=8010).contains(&base_aid)
                            && ((base_aid % 2 == 1 && aid == base_aid + 1)
                                || (base_aid % 2 == 0 && aid == base_aid - 1)))
                }) {
                    map.insert(bkey.to_string(), member.entity_name.clone());
                }
            }
        }
        map
    };
    let opening = BattleOpening {
        char_ability_casters,
        stage,
        moc_countdown,
        compiled_members,
        wave0_spawned,
        invasion_buff_abilities,
        extra_maze_buffs,
        global_buffs,
        reinforcements,
    };
    Ok((sim, opening))
}

// Keep the exact lazy registration set, not just abilities exercised during entry.
// Globals, aliases and both source maps stay intact, even for names outside the bundle.
fn split_setup_abilities(
    index: &mut Arc<AbilityIndex>,
    registered: &[String],
) -> FxHashMap<String, Value> {
    let Some(data) = Arc::get_mut(index) else {
        return FxHashMap::default();
    };
    let mut setup_only = std::mem::take(&mut data.abilities);
    data.abilities.reserve(registered.len());
    for name in registered {
        if let Some((key, value)) = setup_only.remove_entry(name) {
            data.abilities.insert(key, value);
        }
    }
    setup_only
}

fn compile_global_buffs(
    loader: &mut GameDataLoader,
    spec: &BattleSetupSpec,
    sim: &TurnSimulator,
    global_buff_rows: &[Value],
    pending: Option<&[String]>,
) -> Result<GlobalBuffs, String> {
    let mut avatar_ids = FxHashSet::default();
    let mut avatar_props = FxHashMap::default();
    // AppendAvatarToBattle controls stat lookup, not whether an in-team stage ability is active.
    let team_aids: FxHashSet<i64> = spec.team.iter().map(|t| t.avatar_id).collect();
    let extra_mb_set: FxHashSet<i64> = spec
        .extra_maze_buff_ids
        .iter()
        .copied()
        .filter(|&id| id > 0)
        .collect();
    let mut wanted_global_mb_ids = Vec::new();
    let mut after_born = Vec::new();
    for grow in global_buff_rows {
        let aid = unwrap_excel_i64(grow.get("AvatarID"), 0);
        let mb_id = unwrap_excel_i64(grow.get("MazeBuffID"), 0);
        if aid <= 0 || mb_id <= 0 {
            continue;
        }
        let in_team = team_aids.contains(&aid);
        let in_extra = extra_mb_set.contains(&mb_id);
        let append = grow.get("AppendAvatarToBattle").and_then(Value::as_bool).unwrap_or(false);
        if append && (in_team || in_extra) {
            avatar_ids.insert(aid as u32);
            if let Ok(Some(av_stats)) = get_avatar_base_stats(&mut loader.tables, aid, 80, Some(6))
            {
                let mut props = FxHashMap::default();
                props.insert("BaseAttack".to_string(), av_stats.base_atk);
                props.insert("Attack".to_string(), av_stats.base_atk);
                props.insert("BaseHP".to_string(), av_stats.base_hp);
                props.insert("MaxHP".to_string(), av_stats.base_hp);
                props.insert("BaseDefence".to_string(), av_stats.base_def);
                props.insert("Defence".to_string(), av_stats.base_def);
                props.insert("BaseSpeed".to_string(), av_stats.base_spd);
                props.insert("Speed".to_string(), av_stats.base_spd);
                avatar_props.insert(aid as u32, props);
            }
        }
        if in_team && sim.world.native_challenge {
            let row = loader.tables.avatar_maze_buffs.as_ref().and_then(|m| m.get(&mb_id))
                .ok_or_else(|| format!("AvatarMazeBuff: {mb_id}"))?;
            let abilities = match row["InBattleBindingType"].as_str() {
                Some("StageAbilityBeforeCharacterBorn") => &mut wanted_global_mb_ids,
                Some("StageAbilityAfterCharacterBorn") => &mut after_born,
                _ => return Err(format!("AvatarMazeBuff {mb_id}: unsupported InBattleBindingType")),
            };
            let name = row["InBattleBindingKey"].as_str().unwrap_or_default();
            if !pending.map_or_else(
                || sim.world.bundle.abilities.contains_key(name),
                |names| names.iter().any(|key| key == name),
            ) {
                return Err(format!("AvatarMazeBuff {mb_id}: missing ability {name}"));
            }
            abilities.push(mb_id);
        } else if in_team && append && !wanted_global_mb_ids.contains(&mb_id) {
            wanted_global_mb_ids.push(mb_id);
        }
    }
    Ok(GlobalBuffs {
        avatar_ids,
        avatar_props,
        before_born: resolve_maze_buff_abilities(&mut loader.tables, &wanted_global_mb_ids)
            .map_err(|e| e.to_string())?,
        after_born: resolve_maze_buff_abilities(&mut loader.tables, &after_born)
            .map_err(|e| e.to_string())?,
    })
}

fn compile_reinforcements(
    loader: &mut GameDataLoader,
    stage: &CompiledStageSpec,
) -> Result<Reinforcements, String> {
    let mut summons = Vec::new();
    for (&sid, sm) in &stage.summon_monsters {
        let sbp = monster_to_blueprint(&mut loader.tables, loader.ability_index.as_ref().unwrap(), sm)?;
        summons.push((sid as i32, sbp));
    }

    let mut waves = Vec::new();
    let is_moc = stage.challenge_mode == "MoC" || stage.stage_type == "Challenge";
    for w in stage.waves.iter().skip(1) {
        let w_idx = w.wave_index as i32;
        let is_inf_w = w.infinite_wave_id.is_some();
        let max_c = w
            .max_monster_count
            .filter(|&v| v > 0)
            .map(|v| v as usize)
            .unwrap_or(w.monsters.len());
        let max_f = w.max_teammate_count.unwrap_or(5).max(1) as usize;
        let mut wave = WaveSpec {
            wave_index: w_idx,
            is_moc: is_moc && !is_inf_w,
            is_infinite_wave: is_inf_w,
            infinite_wave_max_count: max_c,
            infinite_wave_max_field: max_f,
            wave_ability: w.wave_ability.clone(),
            wave_ability_params: w.wave_ability_params.clone(),
            clear_previous_ability: w.clear_previous_ability,
            ..Default::default()
        };
        for mon in &w.monsters {
            let bp = monster_to_blueprint(
                &mut loader.tables,
                loader.ability_index.as_ref().unwrap(),
                mon,
            )?;
            wave.enemy_blueprints.push((bp, w.elite_group as i32));
        }
        for (&sid, sm) in &w.summon_monsters {
            let sbp = monster_to_blueprint(
                &mut loader.tables,
                loader.ability_index.as_ref().unwrap(),
                sm,
            )?;
            wave.summon_blueprints.push((sid as i32, sbp));
        }
        waves.push(wave);
    }
    Ok(Reinforcements { summons, waves })
}

pub(crate) fn enter_battle<F: FnOnce(&mut TurnSimulator)>(
    mut sim: TurnSimulator,
    opening: &BattleOpening,
    spec: &BattleSetupSpec,
    index: &AbilityIndex,
    setup_only: Option<&AbilityIndex>,
    pre_enter_hook: Option<F>,
) -> Result<TurnSimulator, String> {
    let entry = BattleEntry { opening, spec, index, setup_only };
    entry.run(&mut sim, &mut VecDeque::from([EntryStep::Prepare]), false)?;
    if let Some(hook) = pre_enter_hook {
        hook(&mut sim);
    }
    entry.run(&mut sim, &mut VecDeque::from([EntryStep::Techniques]), false)?;
    Ok(sim)
}

pub(crate) struct BattleEntry<'a> {
    pub opening: &'a BattleOpening,
    pub spec: &'a BattleSetupSpec,
    pub index: &'a AbilityIndex,
    pub setup_only: Option<&'a AbilityIndex>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct EntryContinuation {
    pub ability: Option<AbilityContinuation>,
    phase: VecDeque<EntryStep>,
}

impl Default for EntryContinuation {
    fn default() -> Self {
        Self {
            ability: None,
            phase: VecDeque::from([EntryStep::Prepare, EntryStep::Techniques]),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
enum EntryStep {
    Prepare,
    Leader,
    LeaderToughness(String, String, f64),
    Globals,
    ActiveWave(String),
    BattleEvent {
        index: usize,
        before_enter: bool,
    },
    EventAbility {
        index: usize,
        host: String,
        name: String,
    },
    Elation(bool),
    EnterElation,
    Create,
    WaveZero(FxHashSet<String>),
    Reinforce,
    Techniques,
    Technique(String),
    AfterTechnique(String),
    CheckProperties,
    AfterEnter,
    NewListeners(FxHashSet<u64>),
    NotifyCreate(Arc<[u64]>, String),
    SyncHp(String),
    Finish,
    Vm(InitStep),
    Missing(String),
}

pub(crate) fn run_entry(
    entry: &BattleEntry<'_>,
    sim: &mut TurnSimulator,
    tail: &mut EntryContinuation,
) -> Result<(), String> {
    tail.ability = entry.run(sim, &mut tail.phase, true)?;
    Ok(())
}

impl BattleEntry<'_> {
    // Entry can read raw event parameters outside the registered VM names.
    fn ability(&self, name: &str) -> Option<&Value> {
        self.index
            .get_ability(name)
            .or_else(|| self.setup_only?.get_ability(name))
    }

    fn is_countdown(&self, be: &CompiledBattleEventSpec) -> bool {
        be.battle_event_id > 0
            && be.effective_speed > 0.0
            && (matches!(be.event_sub_type.as_str(), "BattleVersusBarWarningEvent" | "AbyssTurnCountDownEvent")
                || self
                    .opening
                    .moc_countdown
                    .is_some_and(|(id, _)| id == be.battle_event_id))
    }

    fn finish_technique(&self, sim: &mut TurnSimulator, name: &str) -> Result<(), String> {
        if !self.spec.defer_opening_drain {
            sim.drain_scheduler()?;
        } else if sim.world.native_challenge && sim.world.scheduler.has_pending() {
            return Err(format!("{name}: pending action before OnEnterBattle"));
        }
        Ok(())
    }

    fn mount_leader(&self, sim: &mut TurnSimulator, steps: &mut VecDeque<EntryStep>) {
        let spec = self.spec;
        let compiled_members = &self.opening.compiled_members;
        let stage = &self.opening.stage;
        let strict = sim.world.native_challenge;
        let leader_opt = spec
            .team_leader
            .as_ref()
            .and_then(|tl| {
                compiled_members
                    .iter()
                    .find(|m| m.entity_name == *tl || m.setup.avatar_id.to_string() == *tl)
            })
            .or_else(|| if !strict { compiled_members.first() } else { None });
        if let Some(leader) = leader_opt {
            let leader_elem = spec
                .entry_element
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    sim.world
                        .get_entity(&leader.entity_name)
                        .map(|e| e.element.clone())
                        .unwrap_or_else(|| "Physical".to_string())
                });
            apply_team_leader_stage_abilities(
                sim,
                &leader.entity_name,
                &leader_elem,
                stage,
                spec.entry_toughness,
                steps,
            );
        }
    }

    fn countdown(&self, sim: &mut TurnSimulator, be: &CompiledBattleEventSpec) -> String {
        let be_name = format!("BattleEvent_{}", be.battle_event_id);
        if sim.world.get_entity(&be_name).is_none() {
            let eid = EntityId(sim.world.next_summon_eid);
            sim.world.next_summon_eid += 1;
            let mut ent = Entity::new(eid, be_name.clone(), be.effective_speed, 1000.0, false);
            if be.event_sub_type == "AbyssTurnCountDownEvent" {
                ent.distance_remaining = 15000.0;
            }
            ent.avatar_id = be.battle_event_id as u32;
            ent.level = 0;
            ent.base_atk = 100.0;
            ent.current_hp = 1000.0;
            ent.master_name = Some("__LEVEL__".to_string());
            ent.is_unselectable = true;
            ent.is_countdown = true;
            ent.is_battle_event = true;
            ent.battle_event_sub_type = be.event_sub_type.clone();
            let mut be_ss = ActorSkillSet::default();
            be_ss.basic_sp_delta = 1;
            be_ss.skill_sp_delta = -1;
            sim.add_entity(ent, be_ss);
        }
        if let Some(bp) = sim
            .world
            .battle_event_blueprints
            .get(&(be.battle_event_id as i32))
            .cloned()
        {
            for (&h, &v) in &bp.initial_dynamics {
                sim.world.entity_dynamics.insert((be_name.clone(), h), v);
            }
        }
        let be_list = sim
            .world
            .named_targets_map
            .entry("BattleEventEntityList".to_string())
            .or_default();
        if !be_list.contains(&be_name) {
            be_list.push(be_name.clone());
        }
        be_name
    }

    fn event_params(&self, sim: &mut TurnSimulator, host: &str, name: &str, be: &CompiledBattleEventSpec) {
        let insert = format!("{name}_Insert");
        for ability in [name, &insert] {
            let Some(floats) = self
                .ability(ability)
                .and_then(|doc| doc.get("DynamicValues"))
                .and_then(|d| d.get("Floats"))
                .and_then(Value::as_object)
            else {
                continue;
            };
            for (key, dynamic) in floats {
                let Ok(hash) = key.parse::<i32>() else { continue };
                let Some(info) = dynamic.get("ReadInfo") else {
                    continue;
                };
                if info.get("Type").and_then(Value::as_str) != Some("BattleEvent") {
                    continue;
                }
                let idx = info.get("Index").and_then(Value::as_i64).unwrap_or(0) as usize;
                if let Some(&value) = be.param_list.get(idx) {
                    if host != "__LEVEL__" {
                        sim.world.entity_dynamics.insert((host.into(), hash), value);
                    }
                    sim.world
                        .set_equip_dynamic(host.into(), ability.into(), hash, value);
                }
            }
        }
    }

    // Pop before invoking the VM. Its own continuation owns the active action; this queue
    // contains only host work that has not started yet, including the rest of each loop.
    fn run(
        &self,
        sim: &mut TurnSimulator,
        steps: &mut VecDeque<EntryStep>,
        resumable: bool,
    ) -> Result<Option<AbilityContinuation>, String> {
        use EntryStep::*;
        let opening = self.opening;
        let stage = &opening.stage;
        let strict = sim.world.native_challenge;
        while let Some(step) = steps.pop_front() {
            let mut next = VecDeque::new();
            match step {
                Vm(action) => {
                    if let Some(paused) = sim.world.initialize(VecDeque::from([action]), resumable)? {
                        return Ok(Some(paused));
                    }
                }
                Missing(message) => return Err(message),
                Prepare => {
                    for member in &opening.compiled_members {
                        let actor = &member.entity_name;
                        for (name, dynamics) in member.lc_ability.iter().chain(&member.relic_abilities) {
                            next.push_back(Vm(InitStep::Ability {
                                actor: actor.clone(),
                                name: name.clone(),
                                on_add: false,
                                dynamics: dynamics.clone(),
                            }));
                        }
                        for name in &member.passive_abilities {
                            if strict && !sim.world.bundle.abilities.contains_key(name) {
                                next.push_back(Missing(format!("{actor}: missing passive ability {name}")));
                            } else {
                                next.push_back(Vm(InitStep::ability(actor, name, false)));
                            }
                        }
                    }
                    next.push_back(Leader);
                    next.push_back(Vm(InitStep::maze("StageAbility_BattleCommonRule", &[])));
                    let mut seen = FxHashSet::default();
                    for (name, params) in &stage.stage_affix_abilities {
                        seen.insert(name);
                        next.push_back(Vm(InitStep::maze(name, params)));
                    }
                    for (name, params) in &opening.invasion_buff_abilities {
                        if seen.insert(name) {
                            next.push_back(Vm(InitStep::maze(name, params)));
                        }
                    }
                    next.push_back(Globals);
                }
                Leader => self.mount_leader(sim, steps),
                LeaderToughness(actor, name, toughness) => {
                    for uid in sim.world.modifier_engine.get_owner_modifier_uids(&actor, None) {
                        if let Some(m) = sim
                            .world
                            .modifier_engine
                            .get_modifier_mut(uid)
                            .filter(|m| m.name.starts_with(&name))
                        {
                            m.dynamic_values.insert(-1699110901, 0.0);
                            m.dynamic_values.insert(1486738352, toughness);
                            m.dynamic_values.insert(-1763421411, toughness);
                        }
                    }
                }
                Globals => {
                    let globals = opening.global_buffs.as_ref().map_err(Clone::clone)?;
                    sim.world.appended_global_avatar_ids.extend(&globals.avatar_ids);
                    sim.world
                        .appended_global_avatar_props
                        .extend(globals.avatar_props.clone());
                    for (name, params) in &globals.before_born {
                        next.push_back(Vm(InitStep::maze(name, params)));
                    }
                    for (name, params) in &opening.extra_maze_buffs {
                        if let Some(caster) = opening.char_ability_casters.get(name) {
                            next.push_back(Vm(InitStep::ability(caster, name, true)));
                            continue;
                        }
                        next.push_back(Vm(InitStep::maze(name, params)));
                    }
                    if let Some(wave) = stage.waves.first() {
                        if let Some(name) = &wave.wave_ability {
                            next.push_back(Vm(InitStep::maze(name, &wave.wave_ability_params)));
                            next.push_back(ActiveWave(name.clone()));
                        }
                    }
                    next.extend((0..stage.battle_events.len()).map(|index| BattleEvent {
                        index,
                        before_enter: true,
                    }));
                    next.extend([Elation(false), Create]);
                }
                ActiveWave(name) => sim.set_active_wave_ability(Some(name)),
                BattleEvent { index, before_enter } => {
                    let be = stage
                        .battle_events
                        .get(index)
                        .ok_or("invalid opening battle event")?;
                    if !before_enter && be.event_sub_type == "AssistEvent"
                        && be.team == "TeamLight" && be.battle_event_id > 0
                    {
                        if let Some(bp) = sim
                            .world
                            .battle_event_blueprints
                            .get(&(be.battle_event_id as i32))
                            .cloned()
                            .filter(|bp| {
                                !bp.have_action_delay
                                    && bp.max_sp > 0.0
                                    && bp.skills.values().any(|s| s.skill_type == "Ultra")
                            })
                        {
                            let be_name = format!("BattleEvent_{}", be.battle_event_id);
                            if sim.world.get_entity(&be_name).is_none() {
                                let eid = EntityId(sim.world.next_summon_eid);
                                sim.world.next_summon_eid += 1;
                                let mut ent = Entity::new(
                                    eid,
                                    be_name.clone(),
                                    bp.base_speed.max(1.0),
                                    bp.max_hp,
                                    false,
                                );
                                ent.avatar_id = be.battle_event_id as u32;
                                ent.level = bp.level;
                                ent.base_atk = bp.base_atk;
                                ent.max_energy = bp.max_sp;
                                ent.energy = 0.0;
                                ent.element = bp.element.clone();
                                ent.have_action_delay = bp.have_action_delay;
                                ent.distance_remaining = if bp.have_action_delay { 10000.0 } else { 1e12 };
                                ent.is_battle_event = true;
                                ent.is_countdown = false;
                                ent.is_unselectable = true;
                                ent.battle_event_sub_type = bp.event_sub_type.clone();
                                ent.master_name = Some("__LEVEL__".to_string());
                                let mut be_ss = ActorSkillSet::default();
                                for (k, meta) in &bp.skills {
                                    be_ss
                                        .skill_abilities_by_key
                                        .insert(k.clone(), meta.entry_ability.clone());
                                    if meta.sp_need > 0.0 {
                                        be_ss.skill_sp_needs.insert(k.clone(), meta.sp_need);
                                    }
                                    if k == "Skill03" || meta.skill_type == "Ultra" {
                                        be_ss.ult_ability = meta.entry_ability.clone();
                                    }
                                }
                                sim.add_entity(ent, be_ss);
                            }
                            for (&h, &v) in &bp.initial_dynamics {
                                sim.world.entity_dynamics.insert((be_name.clone(), h), v);
                            }
                            if !bp.skills.is_empty() {
                                sim.world
                                    .battle_event_skills
                                    .insert(be_name.clone(), bp.skills.clone());
                                sim.world
                                    .battle_event_default_skill
                                    .insert(be_name.clone(), bp.default_skill_key.clone());
                            }
                            let be_list = sim
                                .world
                                .named_targets_map
                                .entry("BattleEventEntityList".to_string())
                                .or_default();
                            if !be_list.contains(&be_name) {
                                be_list.push(be_name.clone());
                            }
                            sim.world.sync_views();
                            let mut triggered = FxHashSet::default();
                            for (name, on_add) in bp.passive_start_abilities.iter().map(|n| (n, false))
                                .chain(bp.ability_list.iter().map(|n| (n, !n.contains("PassiveSkillInitiate"))))
                            {
                                if !name.is_empty() && triggered.insert(name) {
                                    next.push_back(Vm(InitStep::ability(&be_name, name, on_add)));
                                }
                            }
                            next.push_back(Vm(InitStep::Sync));
                        }
                        for action in next.into_iter().rev() {
                            steps.push_front(action);
                        }
                        continue;
                    }
                    if !matches!(be.team.as_str(), "" | "TeamNeutral")
                        || matches!(be.event_sub_type.as_str(), "AssistEvent" | "DummyCharacter")
                    {
                        continue;
                    }
                    if strict && before_enter {
                        for name in &be.ability_list {
                            if !name.is_empty() && !sim.world.bundle.abilities.contains_key(name) {
                                return Err(format!(
                                    "BattleEvent {}: missing ability {name}",
                                    be.battle_event_id
                                ));
                            }
                        }
                    }
                    let countdown = self.is_countdown(be);
                    if before_enter && countdown {
                        continue;
                    }
                    let host = if countdown {
                        self.countdown(sim, be)
                    } else {
                        "__LEVEL__".into()
                    };
                    for name in &be.ability_list {
                        if before_enter == (!countdown && name.contains("SummonMonsterInfinite")) {
                            next.push_back(EventAbility {
                                index,
                                host: host.clone(),
                                name: name.clone(),
                            });
                        }
                    }
                }
                EventAbility { index, host, name } => {
                    let be = stage
                        .battle_events
                        .get(index)
                        .ok_or("invalid opening ability owner")?;
                    self.event_params(sim, &host, &name, be);
                    next.push_back(Vm(InitStep::ability(&host, &name, true)));
                }
                Elation(after_enter) => {
                    if needs_stage_elation(sim) {
                        next.push_back(Vm(InitStep::maze("StageAbility_Elation", &[])));
                        if after_enter {
                            next.push_back(EnterElation);
                        }
                    }
                }
                EnterElation => {
                    let uids = sim
                        .world
                        .modifier_engine
                        .get_owner_modifier_uids("__LEVEL__", Some("MLevel_Elation_Common"));
                    if !uids.is_empty() {
                        next.push_back(Vm(InitStep::Notify {
                            uids: uids.into(),
                            event: "OnEnterBattle".into(),
                            ability: "StageAbility_Elation".into(),
                            param: None,
                        }));
                    }
                }
                Create => {
                    let mut full = FxHashSet::default();
                    for e in sim.world.entities.iter().filter(|e| !e.is_countdown) {
                        if !e.hp_explicitly_set {
                            full.insert(e.name.clone());
                        }
                        next.push_back(Vm(InitStep::Create(e.name.clone(), false)));
                    }
                    for (name, params) in &opening.global_buffs.as_ref().map_err(Clone::clone)?.after_born {
                        next.push_back(Vm(InitStep::maze(name, params)));
                    }
                    next.push_back(WaveZero(full));
                }
                WaveZero(full) => {
                    sync_full_hps(sim, &full);
                    let mut monsters = VecDeque::new();
                    for (name, bp) in &opening.wave0_spawned {
                        InitStep::monster_abilities(&mut monsters, name, bp);
                    }
                    steps.push_front(Reinforce);
                    if let Some(paused) = sim.world.initialize(monsters, resumable)? {
                        return Ok(Some(paused));
                    }
                }
                Reinforce => {
                    sim.sync_newly_summoned_enemies();
                    let reinforcements = opening.reinforcements.as_ref().map_err(Clone::clone)?;
                    for (id, bp) in &reinforcements.summons {
                        if !sim.world.summon_blueprints.contains_key(id) {
                            sim.world.summon_blueprints.insert(*id, bp.clone());
                        }
                    }
                    for wave in &reinforcements.waves {
                        sim.add_wave(wave.clone());
                    }
                }
                Techniques => {
                    next.extend(self.spec.technique_users.iter().cloned().map(Technique));
                    for m in &opening.compiled_members {
                        if let Some(list) = m
                            .char_spec
                            .config
                            .get("LineupPrepareAbilityList")
                            .and_then(Value::as_array)
                        {
                            for name in list
                                .iter()
                                .filter_map(Value::as_str)
                                .filter(|name| !name.is_empty())
                            {
                                if strict && !sim.world.bundle.abilities.contains_key(name) {
                                    next.push_back(Missing(format!(
                                        "missing LineupPrepareAbilityList: {name}"
                                    )));
                                } else {
                                    next.push_back(Vm(InitStep::ability(&m.entity_name, name, false)));
                                }
                            }
                        }
                    }
                    next.push_back(CheckProperties);
                    for m in &opening.compiled_members {
                        next.push_back(Vm(InitStep::event(
                            "OnListenAvatarBaseTypeChange",
                            &m.entity_name,
                            Some(&m.entity_name),
                        )));
                    }
                    next.push_back(Vm(InitStep::event("OnEnterBattle", "__LEVEL__", None)));
                    next.push_back(AfterEnter);
                }
                Technique(user) => {
                    let actor = opening
                        .compiled_members
                        .iter()
                        .find(|m| m.entity_name == user || m.setup.avatar_id.to_string() == user);
                    let Some(actor) = actor.map(|member| &member.entity_name) else {
                        if strict {
                            return Err(format!("unknown technique user: {user}"));
                        }
                        continue;
                    };
                    let name = sim
                        .skill_sets
                        .get(actor)
                        .map(|s| s.technique_ability.clone())
                        .unwrap_or_default();
                    if name.is_empty() || !sim.world.bundle.abilities.contains_key(&name) {
                        if strict {
                            return Err(format!("{actor}: missing SkillMaze ability {name}"));
                        }
                        continue;
                    }
                    let mut ctx = ExecutionContext::new(actor, &name);
                    ctx.skill_target_ids = vec![actor.clone()];
                    ctx.ability_target_ids = vec![actor.clone()];
                    ctx.current_skill_type = "Maze".into();
                    steps.push_front(AfterTechnique(name.clone()));
                    if resumable {
                        if let Some(paused) = sim.world.execute_resumable_ability(&name, ctx, "OnStart")? {
                            return Ok(Some(paused));
                        }
                    } else {
                        sim.world.execute_ability(&name, ctx, "OnStart")?;
                    }
                }
                AfterTechnique(name) => self.finish_technique(sim, &name)?,
                CheckProperties => sim.world.check_property_changes(None)?,
                AfterEnter => {
                    sim.world.check_property_changes(None)?;
                    let before = sim.world.modifier_engine.all_active_uids().into_iter().collect();
                    next.extend((0..stage.battle_events.len()).map(|index| BattleEvent {
                        index,
                        before_enter: false,
                    }));
                    next.extend([NewListeners(before), Elation(true), Finish]);
                }
                NewListeners(before) => {
                    let uids: Arc<[u64]> = sim
                        .world
                        .modifier_engine
                        .all_active_uids()
                        .into_iter()
                        .filter(|uid| !before.contains(uid))
                        .collect();
                    if !uids.is_empty() {
                        for e in sim.world.entities.iter().filter(|e| !e.is_countdown) {
                            next.push_back(NotifyCreate(uids.clone(), e.name.clone()));
                        }
                        next.push_back(Vm(InitStep::Notify {
                            uids,
                            event: "OnEnterBattle".into(),
                            ability: String::new(),
                            param: None,
                        }));
                    }
                }
                NotifyCreate(uids, actor) => {
                    let max = sim
                        .world
                        .calculate_entity_stat(&actor, StatType::MaxHpPercent, false, None);
                    let was_full = sim
                        .world
                        .get_entity(&actor)
                        .is_some_and(|e| (e.current_hp - max).abs() <= 1.0);
                    next.push_back(Vm(InitStep::Notify {
                        uids,
                        event: "OnListenCharacterCreate".into(),
                        ability: String::new(),
                        param: Some(actor.clone()),
                    }));
                    if was_full {
                        next.push_back(SyncHp(actor));
                    }
                }
                SyncHp(actor) => sync_full_hps(sim, &FxHashSet::from_iter([actor])),
                Finish => finish_entry(self, sim)?,
            }
            for action in next.into_iter().rev() {
                steps.push_front(action);
            }
        }
        Ok(None)
    }
}

fn finish_entry(entry: &BattleEntry<'_>, sim: &mut TurnSimulator) -> Result<(), String> {
    // Phase 7: drain_opening_actions + ready BattleEvents (skipped when defer_opening_drain=true, matching Python)
    if !entry.spec.defer_opening_drain {
        sim.drain_scheduler()?;
        let ready_bes: Vec<String> = sim
            .world
            .entities
            .iter()
            .filter(|e| e.is_countdown && !e.is_dummy && e.distance_remaining <= 1e-6)
            .map(|e| e.name.clone())
            .collect();
        for bname in ready_bes {
            let mut p1_ctx = ExecutionContext::new(&bname, "");
            p1_ctx.param_entity_id = Some(bname.clone());
            sim.world
                .dispatch_event("OnPhase1", Some(&bname), &mut p1_ctx)?;
            sim.drain_scheduler()?;
            if let Some(e) = sim.world.get_entity_mut(&bname) {
                e.distance_remaining = 10000.0;
            }
        }
    }

    sim.battle_started = true;
    sim.world.sync_views();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn split_setup_abilities_requires_exclusive_ownership_and_keeps_lazy_sources() {
        let mut loader = GameDataLoader::new_memory();
        loader.load_web_chunk(&serde_json::json!({
            "abilities": {
                "outside": {"Modifiers": {"outside_inner": {}}},
                "later": {"OnStart": [{"$type": "UnknownTask"}]}
            },
            "global_modifiers": {"global": {"StatusType": "Buff"}},
            "global_templates": {"template": [{"Id": 42}]},
            "global_target_aliases": {"alias": {"Alias": "Caster"}}
        })).unwrap();
        let mut index = loader.ability_index.take().unwrap();
        let names = ["later".to_owned()];
        let strong = index.clone();
        assert!(split_setup_abilities(&mut index, &names).is_empty());
        assert_eq!(strong.abilities.len(), 2);
        drop(strong);
        let weak = Arc::downgrade(&index);
        assert!(split_setup_abilities(&mut index, &names).is_empty());
        assert_eq!(weak.upgrade().unwrap().abilities.len(), 2);
        drop(weak);
        let setup_only = split_setup_abilities(&mut index, &names);
        assert!(setup_only.contains_key("outside"));
        assert_eq!(index.abilities.len(), 1);
        assert_eq!(index.ability_modifier_sources["outside_inner"].0, "outside");
        let mut bundle = crate::vm::ir::CompiledAbilityBundle::new();
        bundle.load_index(&index, &names);
        drop((loader, setup_only, index));
        assert!(!bundle.abilities.contains_key("outside"));
        assert_eq!(bundle.abilities["later"].on_start[0]["$type"], "UnknownTask");
        assert_eq!(bundle.global_modifiers["global"].status_type, "Buff");
        assert_eq!(bundle.global_templates["template"][0]["Id"], 42);
        assert_eq!(bundle.global_target_aliases["alias"]["Alias"], "Caster");
    }

    fn find_game_data_root() -> Option<PathBuf> {
        let candidates = [
            PathBuf::from("data/TurnBasedGameData"),
            PathBuf::from("../data/TurnBasedGameData"),
            PathBuf::from("../../data/TurnBasedGameData"),
        ];
        candidates.into_iter().find(|p| p.join("ExcelOutput").is_dir())
    }

    #[test]
    fn test_native_build_battle_stage_and_team() {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let Some(root) = find_game_data_root() else {
                    return;
                };
                let mut loader = GameDataLoader::new(&root);
                let spec = BattleSetupSpec {
                    stage_id: 30019011,
                    team: vec![
                        TeamMemberSetup {
                            avatar_id: 1005, // Kafka
                            level: 80,
                            eidolon: 0,
                            light_cone_id: Some(23006),
                            light_cone_superimposition: 1,
                            relic_sets: vec![(109, 4), (302, 2)],
                            policy: "E".to_string(),
                            ..Default::default()
                        },
                        TeamMemberSetup {
                            avatar_id: 1307, // Black Swan
                            level: 80,
                            eidolon: 0,
                            policy: "E".to_string(),
                            ..Default::default()
                        },
                    ],
                    technique_users: vec!["UID_1005".to_string()],
                    initial_sp: 3,
                    auto_ult: true,
                    crit_mode: Some(CritMode::Expected),
                    ..Default::default()
                };

                let mut sim = build_battle(&mut loader, &spec).expect("build_battle should succeed");
                assert!(sim.battle_started);
                assert!(sim.world.get_entity("UID_1005").is_some());
                assert!(sim.world.get_entity("UID_1307").is_some());
                assert!(sim.world.entities.iter().any(|e| e.is_enemy));

                let summary = sim
                    .run_until_av(150.0, 30)
                    .expect("native battle simulation should run cleanly");
                assert!(summary.total_turns >= 2);
                assert!(summary.total_damage > 0.0);
            })
            .expect("spawn test thread")
            .join()
            .expect("test thread panicked");
    }

    #[test]
    fn test_scan_signed_dynamic_hashes_distinguishes_signed_from_counters() {
        let doc = serde_json::json!([
            {
                "$type": "RPG.GameCore.SetDynamicValueByChangeValue",
                "DynamicKey": "Signed_HPDelta"
            },
            {
                "$type": "RPG.GameCore.SetDynamicValueByBPChange",
                "DynamicKey": { "Value": "Signed_BPDelta" }
            },
            {
                "$type": "RPG.GameCore.SetDynamicValue",
                "DynamicKey": { "Value": "Signed_Literal" },
                "Value": { "IsDynamic": false, "FixedValue": { "Value": -1 } }
            },
            {
                "$type": "RPG.GameCore.ByCompareDynamicValue",
                "DynamicKey": { "Value": "Signed_LessZero" },
                "CompareType": "Less",
                "CompareValue": { "IsDynamic": false, "FixedValue": { "Value": 0 } }
            },
            {
                "$type": "RPG.GameCore.ByCompareDynamicValue",
                "DynamicKey": { "Value": "Signed_CmpNeg" },
                "CompareType": "GreaterEqual",
                "CompareValue": { "IsDynamic": false, "FixedValue": { "Value": -1 } }
            },
            {
                "$type": "RPG.GameCore.ByCompareDynamicValue",
                "DynamicKey": { "Value": "Counter_Eq" },
                "CompareType": "Equal",
                "CompareValue": { "IsDynamic": false, "FixedValue": { "Value": 0 } }
            },
            {
                "$type": "RPG.GameCore.ByCompareDynamicValue",
                "DynamicKey": { "Value": "Counter_Gt" },
                "CompareType": "Greater",
                "CompareValue": { "IsDynamic": false, "FixedValue": { "Value": 0 } }
            },
            {
                "$type": "RPG.GameCore.ByCompareDynamicValue",
                "DynamicKey": { "Value": "Counter_Le" },
                "CompareType": "LessEqual",
                "CompareValue": { "IsDynamic": false, "FixedValue": { "Value": 0 } }
            },
            {
                "$type": "RPG.GameCore.SetDynamicValue",
                "DynamicKey": { "Value": "Rank02_CD" },
                "Value": {
                    "IsDynamic": true,
                    "PostfixExpr": {
                        "OpCodes": "AQAAAAMR",
                        "FixedValues": [{ "Value": 1 }],
                        "DynamicHashes": [-1640725592]
                    }
                }
            }
        ]);

        let mut signs = DynamicSigns::default();
        visit_tasks(&doc, &mut |kind, task| signs.collect(kind, task));
        let signed = signs.signed;

        for name in [
            "Signed_HPDelta",
            "Signed_BPDelta",
            "Signed_Literal",
            "Signed_LessZero",
            "Signed_CmpNeg",
        ] {
            assert!(
                signed.contains(&dotnet_hash(name)),
                "expected {name} to be flagged as signed"
            );
        }
        for name in ["Counter_Eq", "Counter_Gt", "Counter_Le", "Rank02_CD"] {
            assert!(
                !signed.contains(&dotnet_hash(name)),
                "expected {name} NOT to be flagged as signed"
            );
        }

        // Verify SetDynamicValue clamps < 0 to 0.0 when in non_negative_dynamics,
        // and preserves negative values when excluded.
        use crate::vm::target_alias::TargetWorld;
        let mut world = crate::vm::executor::BattleWorld::new();
        world.add_entity(Entity::new(EntityId(1), "Hero", 120.0, 1000.0, false));
        let h_counter = dotnet_hash("Rank02_CD");
        let h_signed = dotnet_hash("Signed_HPDelta");
        world
            .non_negative_dynamics
            .insert(("Hero".to_string(), h_counter));

        let mut ctx = ExecutionContext::new("Hero", "Test_DynClamp");
        for key in ["Rank02_CD", "Signed_HPDelta"] {
            world
                .execute_task(
                    &serde_json::json!({
                        "$type": "RPG.GameCore.SetDynamicValue",
                        "DynamicKey": { "Value": key },
                        "Value": { "IsDynamic": false, "FixedValue": { "Value": -1 } }
                    }),
                    &mut ctx,
                )
                .unwrap();
        }
        assert_eq!(world.entity_dynamic_value("Hero", h_counter), 0.0);
        assert_eq!(world.entity_dynamic_value("Hero", h_signed), -1.0);
    }

    #[test]
    fn apply_pre_battle_panel_preserves_all_seven_elem_boosts() {
        let mut ent = Entity::new(EntityId(1), "Hero", 100.0, 1000.0, false);
        ent.element = "Lightning".to_string();
        let mut raw = FxHashMap::default();
        raw.insert("AllDamageTypeAddedRatio".to_string(), 0.24);
        raw.insert("ThunderAddedRatio".to_string(), 0.3888);
        raw.insert("WindAddedRatio".to_string(), 0.10);
        raw.insert("QuantumAddedRatio".to_string(), 0.12);
        apply_pre_battle_panel(&mut ent, &PreBattlePanelStats::from_map(raw));

        assert!((ent.base_dmg_boost - 0.24).abs() < 1e-12);
        assert!((ent.base_elem_dmg_boost - 0.3888).abs() < 1e-12);
        assert!((ent.base_elem_dmg_boost_for("Lightning") - 0.3888).abs() < 1e-12);
        assert!((ent.base_elem_dmg_boost_for("Wind") - 0.10).abs() < 1e-12);
        assert!((ent.base_elem_dmg_boost_for("Quantum") - 0.12).abs() < 1e-12);
        assert_eq!(ent.base_elem_dmg_boost_for("Fire"), 0.0);
    }
}
