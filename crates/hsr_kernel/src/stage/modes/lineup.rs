//! Challenge records identify owned characters by BaseAvatarID and equipment by caller-provided instances.
use super::{ModeJudge, NodeProgress, PeakJudge, PeakScore};
use crate::axis::Avatar;
use hsr_data::{stage::PeakTier, GameDataLoader};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Default)]
pub(super) struct Lineup {
    pub avatar_ids: Vec<i64>,
    pub relic_count: Option<usize>,
    pub cones: Vec<String>,
    pub relics: Vec<String>,
    gap: Option<String>,
}

fn death_id(actor: &str) -> Option<i64> {
    let id = actor.strip_prefix("UID_")?.parse::<i64>().ok()?;
    (id > 0 && actor == format!("UID_{id}")).then_some(id)
}

pub(super) fn deaths_match(avatars: &[i64], deaths: &[String]) -> bool {
    deaths
        .iter()
        .all(|actor| death_id(actor).is_some_and(|id| avatars.is_empty() || avatars.contains(&id)))
}

// The 4.8 path table groups both Trailblazer genders and paths, and both March 7th paths.
// A story/skill group or a similar name does not make two separately owned characters interchangeable.
fn base_ids(loader: &mut GameDataLoader) -> Result<BTreeMap<i64, i64>, String> {
    let tables = &mut loader.tables;
    tables.ensure_avatars().map_err(|e| e.to_string())?;
    let mut ids = tables
        .avatars
        .as_ref()
        .ok_or("missing AvatarConfig")?
        .keys()
        .map(|&id| (id, id))
        .collect::<BTreeMap<_, _>>();
    let mut seen = BTreeSet::new();
    for path in tables
        .read_excel_rows("MultiplePathAvatarConfig.json")
        .map_err(|e| e.to_string())?
    {
        let id = path["AvatarID"].as_i64().ok_or("missing path AvatarID")?;
        let base = path["BaseAvatarID"]
            .as_i64()
            .ok_or("missing BaseAvatarID")?;
        if !ids.contains_key(&base) || !seen.insert(id) || ids.insert(id, base).is_none() {
            return Err(format!("invalid MultiplePathAvatarConfig {id}/{base}"));
        }
    }
    if seen.is_empty() || ids.values().any(|id| ids.get(id) != Some(id)) {
        return Err("incomplete MultiplePathAvatarConfig".into());
    }
    Ok(ids)
}

#[derive(Default)]
struct Occupied<'a> {
    avatars: BTreeSet<i64>,
    cones: BTreeSet<&'a str>,
    relics: BTreeSet<&'a str>,
    missing_avatars: bool,
    missing_equipment: bool,
}

impl<'a> Occupied<'a> {
    fn add_knight(
        &mut self,
        ids: &BTreeMap<i64, i64>,
        prior: &'a PeakScore,
    ) -> Result<BTreeSet<i64>, String> {
        self.add(
            ids,
            &prior.avatar_ids,
            &prior.avatar_deaths,
            &prior.light_cone_instance_ids,
            &prior.relic_instance_ids,
            prior.relic_count,
        )
    }

    fn add(
        &mut self,
        ids: &BTreeMap<i64, i64>,
        avatars: &[i64],
        deaths: &[String],
        cones: &'a [String],
        relics: &'a [String],
        relic_count: Option<usize>,
    ) -> Result<BTreeSet<i64>, String> {
        let slots = if avatars.is_empty() { 4 } else { avatars.len() };
        if slots > 4
            || cones.len() > slots
            || relic_count.unwrap_or(relics.len()) > 6 * slots
            || relic_count.is_some_and(|n| n < relics.len())
        {
            return Err("invalid challenge lineup or equipment counts".into());
        }
        // A legacy death proves participation, not the complete roster. Revives do not occupy extra slots.
        let mut known = BTreeSet::new();
        if avatars.is_empty() {
            for actor in deaths {
                known.insert(death_id(actor).ok_or("invalid challenge death ID")?);
                if known.len() > slots {
                    return Err("too many avatars in challenge death history".into());
                }
            }
        }
        let mut team = BTreeSet::new();
        for id in avatars.iter().chain(&known) {
            let base = *ids
                .get(id)
                .ok_or_else(|| format!("unknown challenge AvatarID {id}"))?;
            if !self.avatars.insert(base) {
                return Err(format!(
                    "duplicate avatar {id} (BaseAvatarID {base}) in challenge lineup"
                ));
            }
            team.insert(base);
        }
        self.missing_avatars |= avatars.is_empty();
        self.missing_equipment |=
            avatars.is_empty() || cones.len() != avatars.len() || relic_count != Some(relics.len());
        for (kind, items, used) in [
            ("light cone", cones, &mut self.cones),
            ("relic", relics, &mut self.relics),
        ] {
            for id in items {
                if id.is_empty() || id.trim() != id || !used.insert(id) {
                    return Err(format!("invalid or duplicate {kind} instance ID"));
                }
            }
        }
        Ok(team)
    }
}

impl ModeJudge {
    /// Reject contradictions before setup; missing roster evidence suppresses only aggregate results.
    pub fn validate_lineup(
        &mut self,
        loader: &mut GameDataLoader,
        current: &[Avatar],
        active_knights: &[PeakScore],
    ) -> Result<(), String> {
        if !(1..=4).contains(&current.len()) {
            return Err("invalid challenge lineup size".into());
        }
        let ids = base_ids(loader)?;
        let mut lineup = Lineup {
            avatar_ids: current.iter().map(|a| a.id).collect(),
            relic_count: Some(current.iter().map(|a| a.relics.len()).sum()),
            cones: current
                .iter()
                .filter_map(|a| a.light_cone_instance_id.clone())
                .collect(),
            relics: current
                .iter()
                .flat_map(|a| &a.relics)
                .filter_map(|r| r.instance_id.clone())
                .collect(),
            gap: None,
        };
        let mut used = Occupied::default();
        let current_team = used.add(
            &ids,
            &lineup.avatar_ids,
            &[],
            &lineup.cones,
            &lineup.relics,
            lineup.relic_count,
        )?;
        let mut gaps = vec![];
        match self {
            Self::Challenge(judge) => {
                if !active_knights.is_empty() {
                    return Err("activeKnights outside arbitration".into());
                }
                for prior in &judge.history {
                    let deaths = match &prior.progress {
                        NodeProgress::MemoryOfChaos {
                            avatar_deaths,
                            incapacitated,
                            ..
                        } => {
                            if incapacitated.len() >= 4 {
                                return Err(
                                    "winning MoC history cannot have four downed characters".into(),
                                );
                            }
                            avatar_deaths.as_slice()
                        }
                        NodeProgress::ApocalypticShadow(_) => &[],
                    };
                    used.add(
                        &ids,
                        &prior.avatar_ids,
                        deaths,
                        &prior.light_cone_instance_ids,
                        &prior.relic_instance_ids,
                        prior.relic_count,
                    )?;
                }
                if judge.history.len() + 1 != judge.rules.stage_ids.len() {
                    gaps.push("missing challenge nodes");
                }
            }
            Self::Peak(judge) => {
                let stars = judge.active_knight_stars(active_knights)?;
                // The king is not a fourth knight. A knight retry may re-equip its original team.
                let mut saved = Occupied::default();
                for prior in active_knights {
                    let team = saved.add_knight(&ids, prior)?;
                    if judge.rules.tier == PeakTier::Knight {
                        if prior.level_id == judge.rules.level_id {
                            if !team.is_subset(&current_team)
                                || (!prior.avatar_ids.is_empty() && team != current_team)
                            {
                                return Err("knight lineup changed: reset the prior record".into());
                            }
                        } else {
                            used.add_knight(&ids, prior)?;
                        }
                    }
                }
                used.missing_avatars |= saved.missing_avatars;
                used.missing_equipment |= saved.missing_equipment;
                if active_knights.len() != judge.rules.knight_ids.len() {
                    gaps.push("missing active knights");
                } else if stars.is_none() && !saved.missing_avatars {
                    gaps.push("missing knight target evidence");
                }
                judge.active_stars = stars;
            }
        }
        if used.missing_avatars {
            gaps.push("missing avatar_ids");
        }
        if used.missing_equipment {
            gaps.push("equipment occupancy unverified");
        }
        if !gaps.is_empty() {
            lineup.gap = Some(gaps.join("; "));
        }
        match self {
            Self::Peak(judge) => judge.lineup = lineup,
            Self::Challenge(judge) => judge.lineup = lineup,
        }
        Ok(())
    }

    /// Compare complete, simultaneous records within one period. A partial reset cannot erase a best.
    pub fn best_knight_stars(
        loader: &mut GameDataLoader,
        snapshots: &[Vec<PeakScore>],
    ) -> Result<Option<u32>, String> {
        let Some(first) = snapshots.iter().flatten().next() else {
            return Ok(None);
        };
        let judge = PeakJudge::load(loader, first.stage_id, None)?;
        let ids = base_ids(loader)?;
        let mut best = None;
        let mut unknown = false;
        for snapshot in snapshots {
            let mut used = Occupied::default();
            for prior in snapshot {
                used.add_knight(&ids, prior)?;
            }
            if let Some(stars) = judge.active_knight_stars(snapshot)? {
                best = best.max(Some(stars));
            } else if snapshot.len() == judge.rules.knight_ids.len() {
                unknown = true;
            }
        }
        Ok(if unknown { None } else { best })
    }

    pub fn active_knight_stars(&self) -> Option<u32> {
        match self {
            Self::Peak(judge) => judge.active_stars,
            Self::Challenge(_) => None,
        }
    }

    pub fn history_gap(&self) -> Option<&str> {
        let lineup = match self {
            Self::Peak(judge) => &judge.lineup,
            Self::Challenge(judge) => &judge.lineup,
        };
        if lineup.avatar_ids.is_empty() {
            return Some("challenge lineup not validated");
        }
        lineup.gap.as_deref()
    }
}
