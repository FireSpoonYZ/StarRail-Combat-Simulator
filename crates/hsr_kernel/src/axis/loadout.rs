//! Resolve individual rolls before any battle passives are attached.
use crate::{builder::TeamMemberSetup, entity::Entity};
use hsr_data::{AbilityIndex, ExcelTables};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Avatar {
    pub id: i64,
    pub level: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub promotion: Option<i64>,
    pub rank: i64,
    #[serde(
        default,
        deserialize_with = "skill_tree",
        skip_serializing_if = "Option::is_none"
    )]
    pub skill_tree: Option<BTreeMap<i64, i64>>,
    pub light_cone_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub light_cone_instance_id: Option<String>,
    pub light_cone_level: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub light_cone_promotion: Option<i64>,
    pub light_cone_rank: i64,
    pub initial_energy_ratio: f64,
    pub apply_trace_stat_bonuses: bool,
    pub relics: Vec<Relic>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Relic {
    pub id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    pub level: i64,
    pub main_affix_id: i64,
    pub subs: Vec<Roll>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Roll {
    pub affix_id: i64,
    pub count: i64,
    pub steps: i64,
}

// Reject duplicate selections instead of letting map insertion silently replace training levels.
fn skill_tree<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<BTreeMap<i64, i64>>, D::Error> {
    struct Points;
    impl<'de> serde::de::Visitor<'de> for Points {
        type Value = BTreeMap<i64, i64>;

        fn expecting(&self, out: &mut std::fmt::Formatter) -> std::fmt::Result {
            out.write_str("a map of unique skill tree PointID to level")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            let mut selected = BTreeMap::new();
            while let Some((id, level)) = map.next_entry()? {
                if selected.insert(id, level).is_some() {
                    return Err(serde::de::Error::custom(format!(
                        "duplicate skillTree PointID {id}"
                    )));
                }
            }
            Ok(selected)
        }
    }
    d.deserialize_map(Points).map(Some)
}

fn number(row: &Value, key: &str) -> Result<f64, String> {
    row[key]["Value"]
        .as_f64()
        .or_else(|| row[key].as_f64())
        .ok_or_else(|| format!("missing number {key}: {row}"))
}

fn field<'a>(row: &'a Value, key: &str) -> Result<&'a str, String> {
    row[key]
        .as_str()
        .ok_or_else(|| format!("missing {key}: {row}"))
}

fn find<'a>(
    tables: &'a mut ExcelTables,
    file: &str,
    keys: &[(&str, i64)],
) -> Result<&'a Value, String> {
    tables
        .read_excel_rows(file)
        .map_err(|e| format!("{file}: {e}"))?
        .iter()
        .find(|r| keys.iter().all(|&(key, v)| r[key] == v))
        .ok_or_else(|| format!("{file}: missing {keys:?}"))
}

fn integer(row: &Value, key: &str) -> Result<i64, String> {
    row[key]
        .as_i64()
        .ok_or_else(|| format!("missing integer {key}: {row}"))
}

fn promotion<'a>(
    source: &str,
    id: i64,
    config: &Value,
    rows: Option<&'a FxHashMap<(i64, i64), Value>>,
    level: i64,
    requested: Option<i64>,
) -> Result<(i64, &'a Value), String> {
    let mut lower = 1;
    let mut resolved = None;
    for p in 0..=integer(config, "MaxPromotion")? {
        let row = rows
            .and_then(|rows| rows.get(&(id, p)))
            .ok_or_else(|| format!("{source}: missing {id} promotion {p}"))?;
        let upper = integer(row, "MaxLevel")?;
        // The cap belongs to both the unpromoted and the newly promoted item.
        if (lower..=upper).contains(&level) && requested.is_none_or(|v| v == p) {
            if let Some((previous, _)) = resolved {
                return Err(format!(
                    "{source}: {id} level {level} requires explicit promotion ({previous} or {p})"
                ));
            }
            resolved = Some((p, row));
        }
        lower = upper;
    }
    resolved
        .ok_or_else(|| format!("{source}: {id} invalid level {level} or promotion {requested:?}"))
}

#[derive(Debug, Default)]
pub(crate) struct Loadout {
    properties: BTreeMap<String, f64>,
    pub(super) light_cone_skill_active: bool,
}

impl Loadout {
    fn add(&mut self, key: &str, value: f64) {
        *self.properties.entry(key.into()).or_default() += value;
    }

    fn properties(&mut self, list: &Value) -> Result<(), String> {
        for p in list.as_array().ok_or("missing property list")? {
            if p.get("PropertyType").is_some() {
                self.add(field(p, "PropertyType")?, number(p, "Value")?);
            } else {
                self.add(field(p, "FODBMMCKAEN")?, number(p, "MNDFOPKBHKP")?);
            }
        }
        Ok(())
    }

    pub(crate) fn apply(&self, e: &mut Entity) -> Result<(), String> {
        let v = |k: &str| self.properties.get(k).copied().unwrap_or_default();
        e.base_white_hp += v("BaseHP");
        e.base_white_atk += v("BaseAttack");
        e.base_white_def += v("BaseDefence");
        e.base_white_speed += v("BaseSpeed");
        e.base_max_hp = e.base_white_hp * (1.0 + v("HPAddedRatio")) + v("HPDelta");
        e.current_hp = e.base_max_hp;
        e.base_atk = e.base_white_atk * (1.0 + v("AttackAddedRatio")) + v("AttackDelta");
        e.base_def = e.base_white_def * (1.0 + v("DefenceAddedRatio")) + v("DefenceDelta");
        e.base_speed = e.base_white_speed * (1.0 + v("SpeedAddedRatio")) + v("SpeedDelta");
        e.base_effect_res = v("StatusResistanceBase");
        for (k, &amount) in &self.properties {
            match k.as_str() {
                "BaseHP"
                | "BaseAttack"
                | "BaseDefence"
                | "BaseSpeed"
                | "HPAddedRatio"
                | "AttackAddedRatio"
                | "DefenceAddedRatio"
                | "SpeedAddedRatio"
                | "HPDelta"
                | "AttackDelta"
                | "DefenceDelta"
                | "SpeedDelta"
                | "StatusResistanceBase" => (),
                "CriticalChanceBase" => e.base_crit_rate += amount,
                "CriticalDamageBase" => e.base_crit_dmg += amount,
                "HealRatioBase" => e.base_outgoing_healing += amount,
                "StatusProbabilityBase" => e.base_effect_hit_rate += amount,
                "ElationDamageAddedRatioBase" => e.base_elation += amount,
                "BreakDamageAddedRatioBase" => e.base_break_effect += amount,
                "SPRatioBase" => e.base_err += amount,
                "AllDamageTypeAddedRatio" => e.base_dmg_boost += amount,
                _ => {
                    if let Some(elem) = crate::entity::element_dmg_boost_prop_to_element(k) {
                        e.add_base_elem_dmg_boost(elem, amount);
                    } else {
                        return Err(format!("{}: unsupported property {k}", e.name));
                    }
                }
            }
        }
        Ok(())
    }

    fn relic(
        &mut self,
        tables: &mut ExcelTables,
        piece: &Relic,
        slots: &mut BTreeSet<String>,
    ) -> Result<i64, String> {
        let cfg = find(tables, "RelicConfig.json", &[("ID", piece.id)])?;
        let slot = field(cfg, "Type")?;
        if !slots.insert(slot.to_owned())
            || !(0..=integer(cfg, "MaxLevel")?).contains(&piece.level)
            || piece.subs.len() > 4
        {
            return Err(format!("invalid/duplicate relic {slot}: {piece:?}"));
        }
        let set = integer(cfg, "SetID")?;
        let main = integer(cfg, "MainAffixGroup")?;
        let sub = integer(cfg, "SubAffixGroup")?;
        let row = find(
            tables,
            "RelicMainAffixConfig.json",
            &[("GroupID", main), ("AffixID", piece.main_affix_id)],
        )?;
        let property = field(row, "Property")?;
        self.add(
            property,
            number(row, "BaseValue")? + number(row, "LevelAdd")? * piece.level as f64,
        );
        let mut seen = BTreeSet::from([property.to_owned()]);
        let mut total = 0;
        for roll in &piece.subs {
            let row = find(
                tables,
                "RelicSubAffixConfig.json",
                &[("GroupID", sub), ("AffixID", roll.affix_id)],
            )?;
            let property = field(row, "Property")?;
            if !seen.insert(property.to_owned())
                || !(1..=1 + piece.level / 3).contains(&roll.count)
                || !(0..=roll.count * integer(row, "StepNum")?).contains(&roll.steps)
            {
                return Err(format!("invalid or duplicate affix {}: {roll:?}", piece.id));
            }
            total += roll.count;
            self.add(
                property,
                number(row, "BaseValue")? * roll.count as f64
                    + number(row, "StepValue")? * roll.steps as f64,
            );
        }
        if total > 4 + piece.level / 3
            || (sub == 5
                && (total < 3 + piece.level / 3 || piece.subs.len() < total.min(4) as usize))
        {
            return Err(format!("relic {}: invalid roll count {total}", piece.id));
        }
        Ok(set)
    }
}

impl Avatar {
    fn resolve_tree(
        &self,
        tables: &ExcelTables,
        idx: &AbilityIndex,
        promotion: i64,
        max: bool,
        loadout: &mut Loadout,
    ) -> Result<FxHashMap<i64, i64>, String> {
        let id = self.id;
        if max && (self.skill_tree.is_some() || !self.apply_trace_stat_bonuses) {
            return Err(format!(
                "avatar {id}: maxAvailable conflicts with skillTree or applyTraceStatBonuses=false"
            ));
        }
        let points = tables
            .avatar_tree_points
            .as_ref()
            .and_then(|t| t.get(&(id, 0)))
            .ok_or_else(|| format!("AvatarSkillTreeConfig: missing points for {id}"))?;
        let trees = tables
            .avatar_trees
            .as_ref()
            .and_then(|t| t.get(&(id, 0)))
            .ok_or_else(|| format!("AvatarSkillTreeConfig: missing levels for {id}"))?;
        if let Some(tree) = &self.skill_tree {
            if let Some(pid) = tree.keys().find(|pid| !points.contains_key(pid)) {
                return Err(format!("avatar {id}: unknown skillTree PointID {pid}"));
            }
        }

        let mut selected = FxHashMap::default();
        // PrePoint can itself be a stat node or a major trace. PointID order is not topological.
        while selected.len() < points.len() {
            let before = selected.len();
            for (&pid, point) in points {
                if selected.contains_key(&pid) {
                    continue;
                }
                let pre = point["PrePoint"]
                    .as_array()
                    .ok_or_else(|| format!("missing PrePoint for {pid}"))?;
                let Some(unlocked) = pre.iter().try_fold(true, |ready, p| {
                    selected.get(&p.as_i64()?).map(|&level| ready && level > 0)
                }) else {
                    continue;
                };
                let key = field(point, "PointTriggerKey")?;
                let rows = trees
                    .get(key)
                    .ok_or_else(|| format!("missing levels for {pid}/{key}"))?;
                if rows.len() as i64 != integer(point, "MaxLevel")? {
                    return Err(format!(
                        "AvatarSkillTreeConfig: incomplete levels for {pid}"
                    ));
                }
                let mut cap = 0;
                for row in rows {
                    if row["PointID"] != pid
                        || row["Level"] != cap + 1
                        || row["LevelUpSkillID"] != point["LevelUpSkillID"]
                        || row["PrePoint"] != point["PrePoint"]
                    {
                        return Err(format!(
                            "AvatarSkillTreeConfig: inconsistent level for {pid}"
                        ));
                    }
                    if (row.get("AvatarPromotionLimit").is_some()
                        && integer(row, "AvatarPromotionLimit")? > promotion)
                        || (row.get("AvatarLevelLimit").is_some()
                            && integer(row, "AvatarLevelLimit")? > self.level)
                    {
                        break;
                    }
                    cap += 1;
                }
                let stat = !point["StatusAddList"]
                    .as_array()
                    .ok_or("missing StatusAddList")?
                    .is_empty();
                if !unlocked || (stat && !self.apply_trace_stat_bonuses) {
                    cap = 0;
                }
                let minimum = i64::from(point["DefaultUnlock"] == true);
                let level = match &self.skill_tree {
                    Some(tree) => tree.get(&pid).copied().unwrap_or(minimum),
                    None if max => cap,
                    None => cap.min(1),
                };
                if !(minimum..=cap).contains(&level) {
                    return Err(format!(
                        "avatar {id}: skillTree PointID {pid} level {level} outside {minimum}..={cap} \
                         (level {}, promotion {promotion}, PrePoint {}, applyTraceStatBonuses={})",
                        self.level, point["PrePoint"], self.apply_trace_stat_bonuses
                    ));
                }
                selected.insert(pid, level);
            }
            if selected.len() == before {
                return Err(format!(
                    "AvatarSkillTreeConfig: missing or cyclic PrePoint for {id}"
                ));
            }
        }
        for (&pid, point) in points {
            if selected[&pid] == 0 {
                continue;
            }
            let skills = point["LevelUpSkillID"]
                .as_array()
                .ok_or("missing LevelUpSkillID")?;
            if (point["DefaultUnlock"] == true && skills.is_empty())
                || skills
                    .iter()
                    .any(|sid| !sid.as_i64().is_some_and(|id| id > 0))
            {
                return Err(format!(
                    "AvatarSkillTreeConfig: invalid LevelUpSkillID for {pid}"
                ));
            }
            loadout.properties(&point["StatusAddList"])?;
            let ability = field(point, "AbilityName")?;
            if !ability.is_empty() {
                require_ability(idx, ability)?;
            }
        }
        Ok(selected)
    }

    pub(super) fn compile(
        &self,
        tables: &mut ExcelTables,
        idx: &AbilityIndex,
        max: bool,
    ) -> Result<(TeamMemberSetup, Loadout), String> {
        let id = self.id;
        let lc = self.light_cone_id;
        let av = tables
            .get_avatar_config(id, false)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("AvatarConfig {id}"))?;
        tables
            .ensure_avatar_promotions()
            .map_err(|e| e.to_string())?;
        tables.ensure_avatar_trees().map_err(|e| e.to_string())?;
        tables.ensure_ranks().map_err(|e| e.to_string())?;
        tables.ensure_equipments().map_err(|e| e.to_string())?;
        let cone = tables
            .equipments
            .as_ref()
            .and_then(|m| m.get(&lc))
            .ok_or_else(|| format!("EquipmentConfig {lc}"))?;
        if !(0..=integer(&av, "MaxRank")?).contains(&self.rank)
            || !(1..=integer(cone, "MaxRank")?).contains(&self.light_cone_rank)
            || !(0.0..=1.0).contains(&self.initial_energy_ratio)
        {
            return Err(format!(
                "invalid rank or energy ratio: avatar {id}, light cone {lc}"
            ));
        }
        let (avatar_promotion, avatar_row) = promotion(
            "AvatarPromotionConfig",
            id,
            &av,
            tables.avatar_promotions.as_ref(),
            self.level,
            self.promotion,
        )?;
        // get_avatar_base_stats defaults missing terms to zero outside strict builds.
        for key in [
            "HPBase",
            "HPAdd",
            "AttackBase",
            "AttackAdd",
            "DefenceBase",
            "DefenceAdd",
            "SpeedBase",
        ] {
            number(avatar_row, key)?;
        }
        let (cone_promotion, row) = promotion(
            "EquipmentPromotionConfig",
            lc,
            cone,
            tables.equipment_promotions.as_ref(),
            self.light_cone_level,
            self.light_cone_promotion,
        )?;
        let mut loadout = Loadout::default();
        let mut member = TeamMemberSetup {
            avatar_id: id,
            name: format!("UID_{id}"),
            level: self.level,
            promotion: Some(avatar_promotion),
            eidolon: self.rank,
            light_cone_id: Some(lc),
            light_cone_level: self.light_cone_level,
            light_cone_promotion: Some(cone_promotion),
            light_cone_superimposition: self.light_cone_rank,
            skill_tree: self.resolve_tree(tables, idx, avatar_promotion, max, &mut loadout)?,
            ..Default::default()
        };
        for k in ["BaseHP", "BaseAttack", "BaseDefence"] {
            loadout.add(
                k,
                number(row, k)?
                    + number(row, &format!("{k}Add"))? * (self.light_cone_level - 1) as f64,
            );
        }
        loadout.light_cone_skill_active =
            field(cone, "AvatarBaseType")? == field(&av, "AvatarBaseType")?;
        if loadout.light_cone_skill_active {
            let key = (integer(cone, "SkillID")?, self.light_cone_rank);
            let skill = tables
                .equipment_skills
                .as_ref()
                .and_then(|s| s.get(&key))
                .ok_or_else(|| format!("EquipmentSkillConfig {key:?}"))?;
            loadout.properties(&skill["AbilityProperty"])?;
            require_ability(idx, field(skill, "AbilityName")?)?;
        }
        // Preserve the kernel's rank/entry upgrades. Untrained, independent skills start at one.
        let (mut trained, _) =
            hsr_data::parse_skill_tree_overrides(tables, id, &member.skill_tree, false)
                .map_err(|e| e.to_string())?;
        for sid in av["SkillList"].as_array().ok_or("missing SkillList")? {
            let sid = sid.as_i64().ok_or("invalid SkillList ID")?.to_string();
            let level = trained.remove(&sid).unwrap_or(1);
            if member.skill_levels.insert(sid, level).is_some() {
                return Err(format!(
                    "avatar {id}: duplicate AvatarConfig.SkillList entry"
                ));
            }
        }
        if let Some(sid) = trained.keys().next() {
            return Err(format!(
                "avatar {id}: LevelUpSkillID {sid} not bound to AvatarConfig.SkillList"
            ));
        }
        for rank in 1..=self.rank {
            let row = av["RankIDList"]
                .as_array()
                .ok_or("missing RankIDList")?
                .iter()
                .filter_map(|rid| tables.ranks.as_ref()?.get(&rid.as_i64()?))
                .find(|row| row["Rank"] == rank)
                .ok_or_else(|| format!("AvatarRankConfig: {id} missing rank {rank}"))?;
            for ability in row["RankAbility"].as_array().ok_or("missing RankAbility")? {
                require_ability(idx, ability.as_str().ok_or("invalid RankAbility")?)?;
            }
            for (sid, delta) in row["SkillAddLevelList"]
                .as_object()
                .ok_or("missing SkillAddLevelList")?
            {
                if !member.skill_levels.contains_key(sid) || !delta.as_i64().is_some_and(|d| d > 0)
                {
                    return Err(format!(
                        "AvatarRankConfig: {id} rank {rank} invalid SkillAddLevelList {sid} + {delta}"
                    ));
                }
            }
        }
        let mut slots = BTreeSet::new();
        let mut sets = BTreeMap::new();
        for piece in &self.relics {
            let set = loadout.relic(tables, piece, &mut slots)?;
            *sets.entry(set).or_insert(0) += 1;
        }
        for (set, count) in sets {
            for n in [2, 4].into_iter().filter(|&n| n <= count) {
                let row = find(
                    tables,
                    "RelicSetSkillConfig.json",
                    &[("SetID", set), ("RequireNum", n)],
                )?;
                loadout.properties(&row["PropertyList"])?;
                let ability = field(row, "AbilityName")?;
                if !ability.is_empty() {
                    require_ability(idx, ability)?;
                }
                member.relic_sets.push((set, n));
            }
        }
        Ok((member, loadout))
    }
}

pub(super) fn require_ability(idx: &AbilityIndex, name: &str) -> Result<(), String> {
    idx.get_ability(name)
        .map(|_| ())
        .ok_or_else(|| format!("ConfigAbility: missing {name}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::{EntityId, STATIC_ELEM_DMG_PROPS};

    #[test]
    fn loadout_apply_preserves_seven_static_elem_boosts_and_fails_closed() {
        // Non-Wind (Lightning) avatar wearing Eagle 2pc (WindAddedRatio) + Lightning orb + universal DMG.
        let mut e = Entity::new(EntityId(1), "UID_1204", 100.0, 1000.0, false);
        e.element = "Lightning".to_string();
        let mut loadout = Loadout::default();
        loadout.add("ThunderAddedRatio", 0.3888);
        loadout.add("WindAddedRatio", 0.10);
        loadout.add("FireAddedRatio", 0.144);
        loadout.add("AllDamageTypeAddedRatio", 0.24);
        loadout.apply(&mut e).unwrap();

        assert!((e.base_dmg_boost - 0.24).abs() < 1e-12);
        assert!((e.base_elem_dmg_boost - 0.3888).abs() < 1e-12);
        assert!((e.base_elem_dmg_boost_for("Lightning") - 0.3888).abs() < 1e-12);
        assert!((e.base_elem_dmg_boost_for("Thunder") - 0.3888).abs() < 1e-12);
        assert!((e.base_elem_dmg_boost_for("Wind") - 0.10).abs() < 1e-12);
        assert!((e.base_elem_dmg_boost_for("Fire") - 0.144).abs() < 1e-12);
        assert_eq!(e.base_elem_dmg_boost_for("Quantum"), 0.0);

        // Same-element Wind avatar must not double-count WindAddedRatio.
        let mut wind = Entity::new(EntityId(2), "UID_1002", 100.0, 1000.0, false);
        wind.element = "Wind".to_string();
        let mut wind_loadout = Loadout::default();
        wind_loadout.add("WindAddedRatio", 0.10);
        wind_loadout.add("WindAddedRatio", 0.3888);
        wind_loadout.apply(&mut wind).unwrap();
        assert!((wind.base_elem_dmg_boost - 0.4888).abs() < 1e-12);
        assert!((wind.base_elem_dmg_boost_for("Wind") - 0.4888).abs() < 1e-12);
        assert_eq!(wind.base_elem_dmg_boost_for("Fire"), 0.0);

        // All seven official static elemental properties are retained distinctly.
        let mut all = Entity::new(EntityId(3), "UID_1506", 100.0, 1000.0, false);
        all.element = "Quantum".to_string();
        let mut all_loadout = Loadout::default();
        for (i, (prop, _)) in STATIC_ELEM_DMG_PROPS.iter().enumerate() {
            all_loadout.add(prop, (i + 1) as f64 * 0.05);
        }
        all_loadout.apply(&mut all).unwrap();
        assert!((all.base_elem_dmg_boost - 0.30).abs() < 1e-12);
        for (i, (_, elem)) in STATIC_ELEM_DMG_PROPS.iter().enumerate() {
            assert!(
                (all.base_elem_dmg_boost_for(elem) - (i + 1) as f64 * 0.05).abs() < 1e-12,
                "{elem}"
            );
        }

        // Unknown properties (including unmapped *AddedRatio spellings) stay fail-closed.
        for bad in ["LightningAddedRatio", "VoidAddedRatio", "BogusProperty"] {
            let mut target = Entity::new(EntityId(4), "UID_bad", 100.0, 1000.0, false);
            target.element = "Lightning".to_string();
            let mut bad_loadout = Loadout::default();
            bad_loadout.add(bad, 0.10);
            let err = bad_loadout.apply(&mut target).unwrap_err();
            assert!(
                err.contains(&format!("unsupported property {bad}")),
                "{err}"
            );
        }
    }
}
