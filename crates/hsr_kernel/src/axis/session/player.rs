//! Decision-only projection. Never serialize a diagnostic snapshot to a player client.
use super::{Anchor, Command, Session};
use crate::priority_table::ActionKind;
use crate::simulator::strict::Window;
use crate::stage::modes::ModeProgress;
use serde::Serialize;

/// Display coordinates only. The trusted host keeps the full source-bound Anchor for submission.
#[derive(Debug, PartialEq, Serialize)]
pub struct PlayerAnchor<'s> {
    pub wave: i32,
    pub turn: i64,
    pub actor: &'s str,
    pub spawn: usize,
    pub action: u64,
    pub window: Window,
    pub occurrence: u64,
}

impl<'s> From<&'s Anchor> for PlayerAnchor<'s> {
    fn from(anchor: &'s Anchor) -> Self {
        Self {
            wave: anchor.wave,
            turn: anchor.turn,
            actor: &anchor.actor,
            spawn: anchor.spawn,
            action: anchor.action,
            window: anchor.window,
            occurrence: anchor.occurrence,
        }
    }
}

#[derive(Debug, PartialEq, Serialize)]
pub struct PlayerStep<'s> {
    pub anchor: PlayerAnchor<'s>,
    pub command: &'s Command,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct PlayerView<'s> {
    pub stage_id: i64,
    pub anchor: PlayerAnchor<'s>,
    pub legal: &'s [Command],
    pub confirmation: Option<&'s Command>,
    pub prefix: Vec<PlayerStep<'s>>,
    pub av: f64,
    pub mode_progress: Option<ModeProgress>,
    pub countdown_remaining_av: Option<f64>,
    pub elation_remaining_av: Option<f64>,
    pub bp: i32,
    pub max_bp: i32,
    pub elation_points: f64,
    pub in_elation_time: bool,
    pub units: Vec<PlayerUnit<'s>>,
}

impl PlayerView<'_> {
    /// One target list per legal Cast. An all-target button is one list, not several choices.
    pub fn target_options(&self, actor: &str, kind: ActionKind, skill_key: &str) -> Vec<&[String]> {
        self.legal
            .iter()
            .filter_map(|command| match command {
                Command::Cast {
                    actor: a,
                    kind: k,
                    skill_key: key,
                    targets,
                } if a == actor && *k == kind && key == skill_key => Some(targets.as_slice()),
                _ => None,
            })
            .collect()
    }
}

#[derive(Debug, PartialEq, Serialize)]
pub struct PlayerUnit<'s> {
    pub name: &'s str,
    pub is_enemy: bool,
    pub hp: f64,
    pub max_hp: f64,
    pub shield: f64,
    pub energy: Option<f64>,
    pub max_energy: Option<f64>,
    pub boost_points: Option<f64>,
    pub toughness: Option<f64>,
    pub max_toughness: Option<f64>,
    pub phase: Option<i32>,
    pub remaining_av: Option<f64>,
    pub markers: Vec<PlayerMarker>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct PlayerMarker {
    pub status_id: u32,
    pub layer: i32,
    pub life_time: Option<f64>,
}

// Audited 4.8.0 StatusIDs only. In particular 250350103/104 have the same Unknown icon;
// neither their identities nor an anonymous placeholder belongs in the player view.
fn public_status(name: &str) -> Option<u32> {
    Some(match name {
        // AvatarStatusConfig
        "MAvatar_Sparxie_00_EnergyPoint" => 10015018,
        "MAvatar_Pearl_00_Skill04_Buff" => 10015031,
        "MAvatar_Pearl_00_Skill03_Target" => 10015032,
        "MAvatar_SilverWolf999_00_Ultra" => 10015061,
        "MAvatar_SilverWolf999_00_Ultra_Aura" => 10015063,
        "MAvatar_Nihilux_10_Skill03_Buff_AhaArrival" => 10015111,
        "MAvatar_Nihilux_10_SkillAeon_DirtyHP_Property_ForShow" => 10015119,
        // MonsterStatusConfig
        "MMonster_W5_Gluttony_00_Part1_Game" => 250350101,
        "MMonster_W5_Gluttony_00_Part1_Game_Target" => 250350102,
        "MMonster_W5_Gluttony_00_Part2_Game" => 250350107,
        "MMonster_W5_Gluttony_00_Part2_Game_Target_Status" => 250350108,
        // StatusConfig
        "MCommon_CTRL_Taunt" => 30020010,
        "MCommon_CTRL_Crazy" => 30020029,
        "MEquip_23055_Fragile" => 40230552,
        "Modifier_ChallengePeakBattle_EnhancedAbility_0021_02" => 66000084,
        "Modifier_ChallengePeakBattle_BaseAbility_Plugins_0032_02" => 66000108,
        _ => return None,
    })
}

impl Session<'_> {
    /// Only a frozen player decision has a public observation. Errors, RNG and queues are diagnostic.
    pub fn player_view(&self) -> Option<PlayerView<'_>> {
        let d = self.decision()?;
        let w = &self.sim.world;
        let mut units = Vec::new();
        let mut countdown_remaining_av = None;
        let mut elation_remaining_av = None;
        for e in &w.entities {
            if e.is_dummy || e.is_stage_controller || e.removed_from_battle || e.is_departed {
                continue;
            }
            if e.is_battle_event || e.is_countdown {
                if e.is_action_bar_frozen() {
                    continue;
                }
                if Some(e.name.as_str()) == self.judge.countdown_actor() {
                    countdown_remaining_av = self.unit(e).remaining_av;
                } else if e.battle_event_sub_type == "Elation" {
                    elation_remaining_av = self.unit(e).remaining_av;
                }
                continue;
            }
            if e.not_in_formation
                || (e.is_enemy
                    && (e.unselectable_by_teams.contains("TeamLight")
                        || (!e.is_living_selectable_enemy() && !d.legal.iter().chain(&d.confirmation)
                            .any(|c| matches!(c, Command::Cast { targets, .. } if targets.contains(&e.name))))))
            {
                continue;
            }
            let unit = self.unit(e);
            let engine = &w.modifier_engine;
            let mut markers = engine
                .owner_modifier_uids_slice(&e.name, None)
                .iter()
                .filter_map(|&uid| {
                    let m = engine.get_modifier(uid)?;
                    let status_id = public_status(&m.name)?;
                    w.bundle.modifier_status_types.get(&m.name)?;
                    Some(PlayerMarker {
                        status_id,
                        layer: m.layer,
                        life_time: m.life_time,
                    })
                })
                .collect::<Vec<_>>();
            // Insertion order and UID allocation can depend on concealed modifiers.
            markers.sort_by_key(|m| (m.status_id, m.layer, m.life_time.map(f64::to_bits)));
            units.push(PlayerUnit {
                name: &e.name,
                is_enemy: e.is_enemy,
                hp: e.current_hp,
                max_hp: unit.max_hp,
                shield: e.shield,
                energy: (!e.is_enemy).then_some(e.energy),
                max_energy: (!e.is_enemy).then_some(e.max_energy),
                boost_points: w
                    .entity_boost_points
                    .get(&e.name)
                    .copied()
                    .filter(|_| !e.is_enemy),
                toughness: e.is_enemy.then_some(e.current_toughness),
                max_toughness: e.is_enemy.then_some(e.max_toughness),
                phase: e.is_enemy.then_some(e.monster_phase),
                remaining_av: unit.remaining_av.filter(|_| !e.is_action_bar_frozen()),
                markers,
            });
        }
        units.sort_by_key(|u| u.name);
        Some(PlayerView {
            stage_id: self.config.stage_id,
            anchor: (&d.anchor).into(),
            legal: &d.legal,
            confirmation: d.confirmation.as_ref(),
            prefix: self
                .prefix
                .iter()
                .map(|step| PlayerStep {
                    anchor: (&step.anchor).into(),
                    command: &step.command,
                })
                .collect(),
            av: w.current_av,
            mode_progress: self.judge.progress(&self.sim).ok(),
            countdown_remaining_av,
            elation_remaining_av,
            bp: w.sp.current_sp,
            max_bp: w.sp.max_sp,
            elation_points: w.elation_points,
            in_elation_time: w.in_elation_time,
            units,
        })
    }
}
