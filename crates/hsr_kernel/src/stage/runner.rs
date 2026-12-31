//! Turn & skill frame execution runner for `TurnSimulator`.

use crate::simulator::{ActorSkillSet, BattleSummary, TurnEventRecord, TurnSimulator};
use crate::priority_table::ActionKind;
use crate::status::StatType;
use super::director::WaveTail;
use super::enemy_ai::EnemySkillTail;
use crate::vm::target_alias::ExecutionContext;
use crate::vm::executor::AbilityContinuation;
use crate::simulator::strict::scheduled::{ElationTail, InsertTail};
use rustc_hash::FxHashMap;
use std::sync::Arc;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct SkillFrame {
    ctx: ExecutionContext,
    prev_skill_name: String,
    prev_skill_actor: String,
    prev_turn_skill_targets: Vec<String>,
    energy: SkillEnergy,
    is_silence: bool,
    opening: Option<Box<SkillOpening>>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct SkillOpening {
    next: usize,
    in_hold: bool,
    ability: ExecutionContext,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct UltimateTail {
    pub(crate) actor: String,
    pub(crate) one_more_steps: usize,
    ability: String,
    targets: Vec<String>,
    dmg_before: usize,
    resumable: bool,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct SkillEnergy {
    prev_sp_base: Option<f64>,
    prev_sp_ratio_granted: bool,
    prev_sp_explicit: bool,
    sp_base_opt: Option<f64>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct ControlAction {
    pub(crate) actor: String,
    ability_name: String,
    skill_type_str: String,
    action_kind_str: String,
    // The mapping is frozen at skill start, including across chance and confirmation forks.
    ss: Arc<ActorSkillSet>,
    is_enemy: bool,
    is_memosprite: bool,
    is_battle_event: bool,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct ControlTail {
    pub(crate) action: ControlAction,
    pub(crate) one_more_steps: usize,
    logged_targets: Vec<String>,
    first_target: Option<String>,
    dmg_before: usize,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct SuspendedSkill {
    pub(crate) ability: Option<AbilityContinuation>,
    // Only the ability advances between draws; the enclosing action resumes once.
    tail: Arc<ActionTail>,
    pub(super) wave: Option<WaveTail>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
enum ActionTail {
    PaidControl {
        action: ControlAction,
        skill_key: String,
        targets: Option<Vec<String>>,
    },
    Control(SkillFrame, ControlTail),
    Ultimate(SkillFrame, UltimateTail),
    TurnOpening { enemy: bool, after_phase1: Option<bool> },
    TurnPhase2 { actor: String, phase2_started: bool },
    WaveMonster(WaveTail),
    Enemy(SkillFrame, EnemySkillTail),
    Elation(SkillFrame, ElationTail),
    Insert(InsertTail),
    InsertLog { actor: String, ability: String, skill_type: String, dmg_before: usize },
}

impl TurnSimulator {
    /// A confirmed control skill has the same payment, mapping and action tail in a
    /// natural turn and a manual insert. Only their outer lifecycles differ.
    pub(crate) fn execute_strict_primary(
        &mut self, actor: &str, kind: ActionKind, targets: Vec<String>,
    ) -> Result<bool, String> {
        if !self.world.scheduler.continuous_action_hold() {
            self.world.continuous_skill_uses = 0;
            self.world.continuous_skill_count_baseline = self.world.continuous_skill_caps
                .contains_key(actor).then(|| self.world.skill_count_layers(actor));
        }
        if kind == ActionKind::Skill {
            self.world.continuous_skill_uses += 1;
        }
        let executed = self.execute_insert_single_action(actor, kind, Some(targets), false)?;
        if executed && !self.strict.control_paused() {
            self.complete_primary_action(actor)?;
        }
        Ok(executed)
    }

    pub(crate) fn execute_insert_single_action(
        &mut self,
        actor_id: &str,
        eff_kind: ActionKind,
        explicit_targets: Option<Vec<String>>,
        is_enemy: bool,
    ) -> Result<bool, String> {
        let (is_memosprite, is_player_controlled, is_battle_event) = self
            .world
            .get_entity(actor_id)
            .map(|e| (e.is_memosprite, e.is_player_controlled, e.is_battle_event))
            .unwrap_or((false, false, false));
        if eff_kind == ActionKind::Ultimate && !is_battle_event {
            return self.execute_ultimate_now(actor_id, explicit_targets);
        }
        self.action_seq += 1;
        self.av_batch_seq += 1;
        let ss = self
            .skill_sets
            .get(actor_id)
            .cloned()
            .or_else(|| {
                if !is_memosprite {
                    return None;
                }
                let avatar_id = self
                    .world
                    .get_entity(actor_id)
                    .map(|e| e.avatar_id as i32)
                    .unwrap_or(0);
                self.world
                    .servant_blueprints
                    .get(&avatar_id)
                    .or_else(|| {
                        self.world
                            .servant_blueprints
                            .values()
                            .find(|bp| bp.name == actor_id)
                    })
                    .map(|bp| ActorSkillSet {
                        basic_ability: bp.basic_ability.clone(),
                        skill_ability: bp.skill_ability.clone(),
                        skill_abilities_by_key: bp.skill_abilities_by_key.clone(),
                        skill_sp_bases: bp.skill_sp_bases.clone(),
                        ..ActorSkillSet::default()
                    })
            })
            .unwrap_or_default();
        let use_skill = eff_kind == ActionKind::Skill;
        let mut be_attack_type_override: Option<String> = None;
        let (action_kind_str, ability_name, skill_type_str, cur_sk_key) = if is_battle_event {
            let (ab, stype, sk_key, atk_ov, _prefer_minion) =
                self.resolve_battle_event_skill(actor_id, Some(eff_kind));
            be_attack_type_override = atk_ov;
            ("BattleEvent".to_string(), ab, stype, sk_key)
        } else if is_memosprite
            || eff_kind == ActionKind::MemospriteSkill
        {
            let has_skill02 = !ss.skill_ability.is_empty()
                || ss.skill_abilities_by_key.contains_key("Skill02")
                || self
                    .world
                    .control_skill_mapping
                    .contains_key(&(actor_id.to_string(), "ControlSkill02".to_string()));
            let (sk_key, ab) = if is_player_controlled && use_skill && has_skill02 {
                let sk_key = self
                    .world
                    .control_skill_mapping
                    .get(&(actor_id.to_string(), "ControlSkill02".to_string()))
                    .cloned()
                    .unwrap_or_else(|| "Skill02".to_string());
                let ab = ss
                    .skill_abilities_by_key
                    .get(&sk_key)
                    .filter(|a| !a.is_empty())
                    .cloned()
                    .unwrap_or_else(|| {
                        if !ss.skill_ability.is_empty() {
                            ss.skill_ability.clone()
                        } else {
                            ss.basic_ability.clone()
                        }
                    });
                (sk_key, ab)
            } else {
                let mapped = self
                    .world
                    .control_skill_mapping
                    .get(&(actor_id.to_string(), "ControlSkill01".to_string()))
                    .or_else(|| self.world.turn_control_skill_snapshot.get(actor_id))
                    .cloned();
                let ab = mapped
                    .as_deref()
                    .and_then(|k| ss.skill_abilities_by_key.get(k))
                    .filter(|a| !a.is_empty())
                    .cloned()
                    .unwrap_or_else(|| {
                        if !ss.basic_ability.is_empty() {
                            ss.basic_ability.clone()
                        } else {
                            ss.skill_ability.clone()
                        }
                    });
                let sk_key = mapped
                    .or_else(|| {
                        ss.skill_abilities_by_key
                            .iter()
                            .find(|(_, v)| *v == &ab)
                            .map(|(k, _)| k.clone())
                    })
                    .unwrap_or_else(|| "Skill01".to_string());
                (sk_key, ab)
            };
            ("Servant".to_string(), ab, "Servant".to_string(), sk_key)
        } else if use_skill {
            let mapped = self
                .world
                .control_skill_mapping
                .get(&(actor_id.to_string(), "ControlSkill02".to_string()))
                .cloned();
            let ab = mapped
                .as_deref()
                .and_then(|k| ss.skill_abilities_by_key.get(k))
                .filter(|a| !a.is_empty())
                .cloned()
                .unwrap_or_else(|| ss.skill_ability.clone());
            let sk_key = mapped.unwrap_or_else(|| "Skill02".to_string());
            ("Skill".to_string(), ab, "BPSkill".to_string(), sk_key)
        } else {
            let cancel_mapped = if self.has_disabled_skill_type(actor_id, "Normal") {
                self.world
                    .control_skill_mapping
                    .get(&(actor_id.to_string(), "ControlSkill04".to_string()))
                    .cloned()
            } else {
                None
            };
            if let Some(sk_key) = cancel_mapped {
                let ab = ss
                    .skill_abilities_by_key
                    .get(&sk_key)
                    .filter(|a| !a.is_empty())
                    .cloned()
                    .unwrap_or_default();
                ("Skill".to_string(), ab, "BPSkill".to_string(), sk_key)
            } else {
                let mapped = self
                    .world
                    .control_skill_mapping
                    .get(&(actor_id.to_string(), "ControlSkill01".to_string()))
                    .or_else(|| self.world.turn_control_skill_snapshot.get(actor_id))
                    .cloned();
                let ab = mapped
                    .as_deref()
                    .and_then(|k| ss.skill_abilities_by_key.get(k))
                    .filter(|a| !a.is_empty())
                    .cloned()
                    .unwrap_or_else(|| ss.basic_ability.clone());
                let sk_key = mapped.unwrap_or_else(|| "Skill01".to_string());
                ("Basic".to_string(), ab, "Normal".to_string(), sk_key)
            }
        };
        let resumable = self.strict.active && self.decision().is_some() && !is_enemy;
        let action = ControlAction {
            actor: actor_id.to_string(), ability_name, skill_type_str, action_kind_str,
            ss: Arc::new(ss), is_enemy, is_memosprite, is_battle_event,
        };
        let cancel = !use_skill && action.action_kind_str == "Skill";
        if !is_battle_event && !is_memosprite && eff_kind != ActionKind::MemospriteSkill && !cancel {
            let base = if use_skill { action.ss.skill_sp_delta } else { action.ss.basic_sp_delta };
            let delta = self.resolve_sp_delta(actor_id, &cur_sk_key, base);
            if let Some(ability) = self.change_control_bp(actor_id, &action.action_kind_str, delta, resumable)? {
                self.suspend_action(ability, ActionTail::PaidControl {
                    action, skill_key: cur_sk_key, targets: explicit_targets,
                });
                return Ok(true);
            }
        }
        self.start_paid_control(action, cur_sk_key, explicit_targets, be_attack_type_override, resumable)
    }

    fn change_control_bp(
        &mut self, actor: &str, reason: &str, delta: i32, resumable: bool,
    ) -> Result<Option<AbilityContinuation>, String> {
        let actual = if delta > 0 {
            self.world.sp.generate(delta, actor, reason, self.world.current_av)
        } else if delta == 0 {
            return Ok(None);
        } else if let Some((bp, boost)) = self.world.pay_sp_with_boost(actor, -delta, reason) {
            if let Some(receipt) = self.strict.receipt.as_mut() {
                receipt.bp_spent = bp;
                receipt.boost_spent = boost;
            }
            delta
        } else if self.strict.active {
            return Err(format!("{actor}/{reason}: failed to pay {} BP", -delta));
        } else {
            return Ok(None);
        };
        if resumable {
            self.world.dispatch_resumable_bp_change(actor, actual, delta)
        } else {
            let result = self.world.dispatch_listen_bp_change(actor, actual, delta);
            if self.strict.active {
                result?;
            }
            Ok(None)
        }
    }

    fn update_fake_skill_hold(&mut self, actor: &str, key: &str) {
        let scheduler = &mut self.world.scheduler;
        if self.world.entity_hold_turn_skills.get(actor).is_some_and(|keys| keys.contains(key)) {
            if !scheduler.continuous_action_hold() {
                scheduler.acquire_continuous_action_hold();
            }
            scheduler.fake_skill_pending_ultra = self.skill_sets.get(actor)
                .is_some_and(|skills| skills.pending_ultra_skills.contains(key));
        } else if scheduler.continuous_action_hold() {
            scheduler.release_continuous_action_hold();
        }
    }

    fn start_paid_control(
        &mut self, action: ControlAction, cur_sk_key: String, explicit_targets: Option<Vec<String>>,
        be_attack_type_override: Option<String>, resumable: bool,
    ) -> Result<bool, String> {
        let actor_id = action.actor.as_str();
        let ControlAction { ref ability_name, ref skill_type_str, is_enemy, .. } = action;
        if !action.is_battle_event {
            self.consume_non_persistent_skill_overrides(actor_id, &cur_sk_key);
        }
        if matches!(skill_type_str.as_str(), "BPSkill" | "Normal") {
            self.update_fake_skill_hold(actor_id, &cur_sk_key);
        }
        let targets = match explicit_targets {
            Some(mut exp) if exp.len() == 1 && !self.strict.active => {
                let default_tgts = self.resolve_skill_targets(
                    actor_id,
                    &cur_sk_key,
                    ability_name,
                    is_enemy,
                    false,
                );
                if default_tgts.len() > 1 {
                    let primary = exp.remove(0);
                    let mut expanded = vec![primary.clone()];
                    for t in default_tgts {
                        if t != primary {
                            expanded.push(t);
                        }
                    }
                    expanded
                } else {
                    exp
                }
            }
            Some(exp) => exp,
            None => self.resolve_skill_targets(actor_id, &cur_sk_key, ability_name, is_enemy, false),
        };
        let first_target = targets.first().cloned();
        let logged_targets = if self.world.score_only {
            Vec::new()
        } else {
            targets.clone()
        };
        let dmg_before = self.world.damage_log.len();
        if self.world.track_action_tags {
            self.world.action_template_tags.clear();
        }
        let eff_attack_type = be_attack_type_override.as_deref().unwrap_or(skill_type_str);
        let paused = self.execute_skill_frame_with_ctx(
            actor_id,
            ability_name,
            &cur_sk_key,
            targets,
            skill_type_str,
            eff_attack_type,
            false,
            None,
            None,
            resumable,
        )?;
        let tail = ControlTail { action, one_more_steps: 0, logged_targets, first_target, dmg_before };
        if let Some((ability, frame)) = paused {
            self.suspend_action(ability, ActionTail::Control(frame, tail));
            return Ok(true);
        }
        self.finish_control_action(tail)
    }

    fn followup_targets(
        &mut self, actor: &str, key: &str, ability: &str, enemy: bool, explicit: Option<Vec<String>>,
    ) -> Result<Vec<String>, String> {
        if !enemy && self.skill_sets.get(actor).and_then(|ss| ss.skill_target_infos.get(key))
            .is_some_and(|i| matches!(i["TargetType"].as_str(), Some("EnemySelect" | "DarkSelect" | "AllEnemy")))
        {
            self.world.sync_views();
            let options = self.player_targets(actor, key, ability)?;
            if let Some(targets) = explicit.filter(|ids| options.contains(ids)) {
                return Ok(targets);
            }
            return self.choose_enemy_targets(actor, options, false)
                .ok_or_else(|| format!("{actor}/{key}: no eligible follow-up target"));
        }
        Ok(explicit.unwrap_or_else(|| self.resolve_skill_targets(actor, key, ability, enemy, false)))
    }

    fn finish_control_action(&mut self, mut tail: ControlTail) -> Result<bool, String> {
        let actor_id = tail.action.actor.clone();
        let ControlAction { is_enemy, is_memosprite, is_battle_event, .. } = tail.action;
        while self
            .world
            .pending_use_skill_one_more
            .get(&actor_id)
            .is_some_and(|q| !q.is_empty())
        {
            let alive = self
                .world
                .get_entity(&actor_id)
                .is_some_and(|e| e.current_hp > 0.0 || e.is_infinite_hp);
            if self.strict.active && alive && tail.one_more_steps >= 16 {
                return Err(format!("{actor_id}: UseSkillOneMore chain limit"));
            }
            if !alive || tail.one_more_steps >= 16 {
                if let Some(q) = self.world.pending_use_skill_one_more.get_mut(&actor_id) {
                    q.clear();
                }
                break;
            }
            if is_battle_event && self.event_choice_pending(&actor_id)? {
                break;
            }
            if self.strict.active && !is_battle_event && !is_enemy && self.requires_confirmation(&actor_id)? {
                self.strict.confirm = Some(Box::new(tail));
                return Ok(true);
            }
            tail.one_more_steps += 1;
            let (ctrl_type, child_idx, _) = self
                .world
                .pending_use_skill_one_more
                .get_mut(&actor_id)
                .map(|q| q.remove(0))
                .unwrap_or_else(|| ("ControlSkill01".to_string(), None, false));
            let mut sub_dec_tgts: Option<Vec<String>> = None;
            let mut sub_decided_by_plan = false;
            let (sub_sk_key, sub_ab, sub_sk_type_owned, sub_atk_type_owned) = if is_battle_event {
                let mut chosen_kind: Option<ActionKind> = match ctrl_type.as_str() {
                    "ControlSkill02" => Some(ActionKind::Skill),
                    "ControlSkill03" => Some(ActionKind::Ultimate),
                    _ => Some(ActionKind::Basic),
                };
                if !self.battle_event_action_plan.is_empty() {
                    if let Some((dec_kind, dec_tgts)) = self.pop_replay_battle_event_decision(&actor_id) {
                        chosen_kind = Some(dec_kind);
                        sub_dec_tgts = dec_tgts;
                        sub_decided_by_plan = true;
                    } else {
                        if let Some(q) = self.world.pending_use_skill_one_more.get_mut(&actor_id) {
                            q.clear();
                        }
                        break;
                    }
                }
                let (ab, stype, sk_key, atk_ov, _prefer_minion) =
                    self.resolve_battle_event_skill(&actor_id, chosen_kind);
                let atk_t = atk_ov.unwrap_or_else(|| stype.clone());
                (sk_key, ab, stype, atk_t)
            } else {
                let ss = &tail.action.ss;
                let (def_key, sub_sk_type) = match ctrl_type.as_str() {
                    "ControlSkill02" => ("Skill02", if is_memosprite { "Servant" } else { "BPSkill" }),
                    "ControlSkill03" => ("Skill03", if is_memosprite { "Servant" } else { "Ultra" }),
                    _ => ("Skill01", if is_memosprite { "Servant" } else { "Normal" }),
                };
                let base_sk_key = self
                    .world
                    .control_skill_mapping
                    .get(&(actor_id.clone(), ctrl_type.clone()))
                    .cloned()
                    .unwrap_or_else(|| def_key.to_string());
                let sub_sk_key = if let Some(ci) = child_idx {
                    ss.skill_child_lists
                        .get(&base_sk_key)
                        .and_then(|list| list.get(ci))
                        .cloned()
                        .unwrap_or(base_sk_key)
                } else {
                    base_sk_key
                };
                let sub_ab = ss
                    .skill_abilities_by_key
                    .get(&sub_sk_key)
                    .filter(|a| !a.is_empty())
                    .cloned()
                    .unwrap_or_else(|| match ctrl_type.as_str() {
                        "ControlSkill02" => ss.skill_ability.clone(),
                        "ControlSkill03" => ss.ult_ability.clone(),
                        _ => ss.basic_ability.clone(),
                    });
                (sub_sk_key, sub_ab, sub_sk_type.to_string(), sub_sk_type.to_string())
            };
            if sub_ab.is_empty() {
                continue;
            }
            if self.replay_plan.is_some() && !sub_decided_by_plan {
                self.replay_on_auto_chained_skill(&actor_id, 0);
            }
            let sub_targets = self.followup_targets(
                &actor_id, &sub_sk_key, &sub_ab, is_enemy, sub_dec_tgts,
            )?;
            let resumable = self.strict.active && !is_enemy;
            if let Some((ability, frame)) = self.execute_skill_frame_with_ctx(
                &actor_id,
                &sub_ab,
                &sub_sk_key,
                sub_targets,
                &sub_sk_type_owned,
                &sub_atk_type_owned,
                false,
                None,
                None,
                resumable,
            )? {
                self.suspend_action(ability, ActionTail::Control(frame, tail));
                return Ok(true);
            }
        }
        let ControlTail {
            action: ControlAction { actor, ability_name, skill_type_str, action_kind_str, .. },
            logged_targets, first_target, dmg_before, one_more_steps,
        } = tail;
        let actor_id = actor.as_str();
        self.finish_chain(actor_id, &ability_name, &skill_type_str, &logged_targets, one_more_steps)?;
        if self.world.score_only {
            self.record_turn_score(actor_id, &action_kind_str, first_target.as_deref());
        } else {
            let dmg_dealt: f64 = self
                .world
                .damage_log
                .iter_from(dmg_before)
                .map(|rec| rec.breakdown.final_damage)
                .sum();
            self.turn_log.push(TurnEventRecord {
                turn_id: self.world.current_turn_id,
                action_seq: self.action_seq,
                wave: self.world.current_wave,
                av: self.world.current_av,
                cycle: self.current_cycle(),
                actor_name: actor_id.to_string(),
                action_kind: action_kind_str,
                ability_name,
                sp_after: self.world.sp.current_sp,
                damage_dealt: dmg_dealt,
                targets: logged_targets,
                action_tags: if self.world.track_action_tags {
                    std::mem::take(&mut self.world.action_template_tags)
                } else {
                    Vec::new()
                },
                dmg_log_start: dmg_before,
                dmg_log_end: self.world.damage_log.len(),
            });
        }
        Ok(true)
    }

    /// Run a unified skill ability frame (1-to-1 with `lifecycle.py::run_ability_frame`).
    pub(crate) fn execute_skill_frame(
        &mut self,
        actor_name: &str,
        ability_name: &str,
        skill_key: &str,
        targets: Vec<String>,
        skill_type: &str,
        attack_type: &str,
        emit_ultra_prepare: bool,
    ) -> Result<(), String> {
        self.execute_skill_frame_with_ctx(
            actor_name,
            ability_name,
            skill_key,
            targets,
            skill_type,
            attack_type,
            emit_ultra_prepare,
            None,
            None,
            false,
        ).map(|_| ())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn execute_skill_frame_with_ctx(
        &mut self,
        actor_name: &str,
        ability_name: &str,
        skill_key: &str,
        targets: Vec<String>,
        skill_type: &str,
        attack_type: &str,
        emit_ultra_prepare: bool,
        local_dynamics: Option<FxHashMap<i32, f64>>,
        custom_strings: Option<FxHashMap<String, String>>,
        resumable: bool,
    ) -> Result<Option<(AbilityContinuation, SkillFrame)>, String> {
        if targets.is_empty() && self.skill_sets.get(actor_name)
            .and_then(|ss| ss.skill_target_infos.get(skill_key))
            .is_some_and(|info| matches!(info["TargetType"].as_str(), Some("EnemySelect" | "DarkSelect" | "AllEnemy")))
        {
            return Err(format!("{actor_name}/{skill_key}: no eligible enemy target"));
        }
        let prev_skill_name = std::mem::replace(
            &mut self.world.current_skill_name,
            if !skill_key.is_empty() {
                skill_key.to_string()
            } else {
                ability_name.to_string()
            },
        );
        let prev_skill_actor =
            std::mem::replace(&mut self.world.current_skill_actor, actor_name.to_string());
        let sp_base_opt = if !skill_key.is_empty() {
            self.skill_sets
                .get(actor_name)
                .and_then(|s| s.skill_sp_bases.get(skill_key).copied())
        } else {
            None
        };
        let energy = self.begin_skill_energy(sp_base_opt);
        let targets = self.normalize_explicit_skill_targets(actor_name, skill_key, targets);
        let prev_turn_skill_targets =
            std::mem::replace(&mut self.world.current_turn_skill_targets, targets.clone());
        let is_silence = self
            .skill_sets
            .get(actor_name)
            .is_some_and(|ss| {
                (!skill_key.is_empty() && ss.silent_skill_keys.contains(skill_key))
                    || (!ability_name.is_empty() && ss.silent_skill_keys.contains(ability_name))
            })
            || self
                .world
                .common_skills
                .get(&(actor_name.to_string(), skill_key.to_string()))
                .is_some_and(|d| d.is_silence);
        let already_in_hold = self.world.scheduler.continuous_action_hold();
        self.world.scheduler.action_frame_depth += 1;
        let mut frame_ctx =
            ExecutionContext::new(actor_name.to_string(), ability_name.to_string());
        frame_ctx.skill_target_ids = targets.clone();
        frame_ctx.ability_target_ids = targets.clone();
        frame_ctx.current_skill_type = skill_type.to_string();
        frame_ctx.current_attack_type = attack_type.to_string();
        frame_ctx.param_entity_id = Some(actor_name.to_string());

        let mut ab_ctx = ExecutionContext::new(actor_name, ability_name);
        ab_ctx.skill_target_ids = targets.clone();
        ab_ctx.ability_target_ids = targets;
        ab_ctx.current_skill_type = skill_type.to_owned();
        ab_ctx.current_attack_type = attack_type.to_owned();
        ab_ctx.local_dynamics = local_dynamics.unwrap_or_default();
        ab_ctx.custom_strings = custom_strings.unwrap_or_default();
        let mut frame = SkillFrame {
            ctx: frame_ctx, prev_skill_name, prev_skill_actor, prev_turn_skill_targets,
            energy, is_silence, opening: None,
        };
        let opening = SkillOpening {
            next: if is_silence { 7 } else if emit_ultra_prepare { 0 } else { 2 },
            in_hold: already_in_hold,
            ability: ab_ctx,
        };
        let res = self.run_skill_opening(&mut frame, opening, resumable);
        if let Ok(Some(ability)) = res {
            return Ok(Some((ability, frame)));
        }
        self.finish_skill_frame(actor_name, ability_name, frame, res.map(|_| ()))?;
        Ok(None)
    }

    fn run_skill_opening(
        &mut self, frame: &mut SkillFrame, mut opening: SkillOpening, resumable: bool,
    ) -> Result<Option<AbilityContinuation>, String> {
        let actor = &opening.ability.caster_id;
        let events = [
            ("OnUltraSkillPrepare", Some(actor.as_str())),
            ("OnListenUltraSkillPrepare", None),
            ("OnBeforeAction", Some(actor.as_str())),
            ("OnBeforeSkillCost", Some(actor.as_str())),
            ("OnBeforeSkillUse", Some(actor.as_str())),
            ("CheckParamFlagCallBack", None),
            ("OnListenBeforeSkillUse", None),
        ];
        let end = if opening.in_hold { 5 } else { events.len() };
        while opening.next < end {
            let (event, owner) = events[opening.next];
            opening.next += 1;
            if event == "CheckParamFlagCallBack" {
                self.world.dispatch_param_flag_callback("CallBackBefore_OnListenBeforeSkillUse", &frame.ctx)?;
            } else if resumable {
                if let Some(paused) = self.world.dispatch_resumable_event(event, owner, &mut frame.ctx)? {
                    frame.opening = Some(Box::new(opening));
                    return Ok(Some(paused));
                }
            } else {
                self.world.dispatch_event(event, owner, &mut frame.ctx)?;
            }
        }
        let ability = &frame.ctx.ability_name;
        if ability.is_empty() { return Ok(None); }
        if let Some(receipt) = self.strict.receipt.as_mut().filter(|r| r.ability.is_none()) {
            receipt.ability = Some(ability.clone());
            receipt.executed_targets = Some(opening.ability.skill_target_ids.clone());
        }
        if resumable {
            self.world.execute_resumable_ability(ability, opening.ability, "OnStart")
        } else {
            self.world.execute_ability(ability, opening.ability, "OnStart")?;
            Ok(None)
        }
    }

    fn finish_skill_events(&mut self, actor_name: &str, frame_ctx: &mut ExecutionContext) -> Result<(), String> {
        self.world
            .dispatch_event("OnAfterSkillUse", Some(actor_name), frame_ctx)?;
        self.world
            .dispatch_event("OnActionEnd", Some(actor_name), frame_ctx)?;
        self.world
            .dispatch_event("OnListenAfterSkillUse", None, frame_ctx)?;
        self.world
            .dispatch_event("OnListenActionEnd", None, frame_ctx)?;
        let mut settle_ctx = ExecutionContext::new(actor_name.to_string(), frame_ctx.ability_name.clone());
        settle_ctx.param_entity_id = Some(actor_name.to_string());
        settle_ctx.param_flags.push("CallBack_SettleSkillOrInsertAbility".to_string());
        self.world
            .dispatch_event("CheckParamFlagCallBack", None, &mut settle_ctx)?;
        self.world
            .dispatch_event("OnAfterAction", Some(actor_name), frame_ctx)?;
        self.world
            .dispatch_event("OnListenAfterAction", None, frame_ctx)?;
        Ok(())
    }

    fn finish_chain(
        &mut self, actor: &str, ability: &str, skill_type: &str, targets: &[String], steps: usize,
    ) -> Result<(), String> {
        let completed = steps > 0 && self.world.scheduler.continuous_action_hold()
            && self.world.pending_use_skill_one_more.get(actor).is_none_or(Vec::is_empty);
        if completed {
            self.world.scheduler.release_continuous_action_hold();
        }
        if self.world.merged_attack_scope_active && !self.world.scheduler.continuous_action_hold() {
            self.world.merged_attack_scope_active = false;
            self.world.settle_attack_boundary()?;
        }
        if completed {
            let mut ctx = ExecutionContext::new(actor, ability);
            ctx.param_entity_id = Some(actor.to_owned());
            ctx.current_skill_type = skill_type.to_owned();
            ctx.current_attack_type = skill_type.to_owned();
            ctx.skill_target_ids = targets.to_vec();
            ctx.ability_target_ids = targets.to_vec();
            self.finish_skill_events(actor, &mut ctx)?;
        }
        Ok(())
    }

    fn finish_skill_frame(
        &mut self, actor_name: &str, ability_name: &str, frame: SkillFrame, result: Result<(), String>,
    ) -> Result<(), String> {
        let SkillFrame {
            ctx: mut frame_ctx, prev_skill_name, prev_skill_actor, prev_turn_skill_targets,
            energy, is_silence, opening: _,
        } = frame;
        let res = (|| -> Result<(), String> {
            result?;
            if !ability_name.is_empty() {
                self.sync_newly_summoned_enemies();
                self.sync_newly_summoned_servants();
            }
            let in_hold = self.world.scheduler.continuous_action_hold();
            if !is_silence && !in_hold {
                self.finish_skill_events(actor_name, &mut frame_ctx)?;
            }
            self.sync_newly_summoned_enemies();
            self.sync_newly_summoned_servants();
            Ok(())
        })();
        self.world.scheduler.action_frame_depth =
            (self.world.scheduler.action_frame_depth - 1).max(0);
        self.world.current_turn_skill_targets = prev_turn_skill_targets;
        self.world.current_skill_name = prev_skill_name;
        self.world.current_skill_actor = prev_skill_actor;
        self.finish_skill_energy(actor_name, energy, res)
    }

    pub(crate) fn begin_skill_energy(&mut self, sp_base_opt: Option<f64>) -> SkillEnergy {
        let prev_sp_base = self.world.active_skill_sp_base;
        let prev_sp_ratio_granted = self.world.skill_sp_ratio_granted;
        let prev_sp_explicit = self.world.skill_sp_explicit_modify_granted;
        if let Some(sb) = sp_base_opt {
            self.world.active_skill_sp_base = Some(sb);
            self.world.skill_sp_ratio_granted = false;
            self.world.skill_sp_explicit_modify_granted = false;
        }
        SkillEnergy { prev_sp_base, prev_sp_ratio_granted, prev_sp_explicit, sp_base_opt }
    }

    pub(crate) fn finish_skill_energy(
        &mut self, actor_name: &str, energy: SkillEnergy, res: Result<(), String>,
    ) -> Result<(), String> {
        let SkillEnergy { prev_sp_base, prev_sp_ratio_granted, prev_sp_explicit, sp_base_opt } = energy;
        let mut sp_granted = false;
        if sp_base_opt.is_some() {
            sp_granted = self.world.skill_sp_ratio_granted;
            self.world.active_skill_sp_base = prev_sp_base;
            self.world.skill_sp_ratio_granted = prev_sp_ratio_granted;
            self.world.skill_sp_explicit_modify_granted = prev_sp_explicit;
        }
        if res.is_ok() {
            if let Some(sb) = sp_base_opt {
                if sb > 0.0 && !sp_granted && actor_name != "__LEVEL__" {
                    let ep_tid = self
                        .world
                        .get_entity(actor_name)
                        .and_then(|e| {
                            if e.is_memosprite {
                                e.master_name.clone()
                            } else {
                                None
                            }
                        })
                        .unwrap_or_else(|| actor_name.to_string());
                    let can_gain = self
                        .world
                        .get_entity(&ep_tid)
                        .is_some_and(|e| !e.uses_special_sp);
                    if can_gain {
                        let err = self
                            .world
                            .calculate_entity_stat(&ep_tid, StatType::Err, false, None);
                        let gain = sb * err;
                        let mut actual_gain = 0.0;
                        if let Some(e) = self.world.get_entity_mut(&ep_tid) {
                            let prev = e.energy;
                            e.energy = (e.energy + gain).clamp(0.0, e.max_energy);
                            actual_gain = e.energy - prev;
                        }
                        self.world
                            .notify_clamped_property_change(&ep_tid, "CurrentSP", gain)?;
                        if self
                            .world
                            .modifier_engine
                            .has_event_listeners("OnSPChange", Some(&ep_tid))
                        {
                            let mut sp_ctx =
                                ExecutionContext::new(actor_name.to_string(), String::new());
                            sp_ctx.param_entity_id = Some(ep_tid.clone());
                            sp_ctx.change_value = actual_gain;
                            sp_ctx.change_value2 = gain;
                            sp_ctx.change_raw_delta = gain;
                            sp_ctx.change_clamped_add = (gain - actual_gain).max(0.0);
                            self.world
                                .dispatch_event("OnSPChange", Some(&ep_tid), &mut sp_ctx)?;
                        }
                    }
                }
            }
        }
        res
    }

    pub(crate) fn execute_ultimate_now(
        &mut self,
        actor_name: &str,
        target_ids: Option<Vec<String>>,
    ) -> Result<bool, String> {
        if !self.can_cast_ultimate(actor_name) {
            return Ok(false);
        }
        self.execute_validated_ultimate(actor_name, target_ids)
    }

    pub(crate) fn execute_validated_ultimate(
        &mut self,
        actor_name: &str,
        target_ids: Option<Vec<String>>,
    ) -> Result<bool, String> {
        let ult_ab = self
            .skill_sets
            .get(actor_name)
            .map(|s| {
                self.world
                    .control_skill_mapping
                    .get(&(actor_name.to_string(), "ControlSkill03".to_string()))
                    .and_then(|k| s.skill_abilities_by_key.get(k))
                    .filter(|a| !a.is_empty())
                    .cloned()
                    .unwrap_or_else(|| s.ult_ability.clone())
            })
            .unwrap_or_default();
        let ult_ab = if ult_ab.is_empty() {
            let ult_sk_key = self
                .world
                .control_skill_mapping
                .get(&(actor_name.to_string(), "ControlSkill03".to_string()))
                .map(|s| s.as_str())
                .unwrap_or("Skill03");
            self.world
                .battle_event_skills
                .get(actor_name)
                .and_then(|m| {
                    m.get(ult_sk_key)
                        .or_else(|| m.get("Skill03"))
                        .or_else(|| m.values().find(|sm| sm.skill_type == "Ultra"))
                })
                .map(|sm| sm.entry_ability.clone())
                .unwrap_or_default()
        } else {
            ult_ab
        };
        if ult_ab.is_empty() {
            return Ok(false);
        }
        let ult_cost = self.ultimate_energy_cost(actor_name);
        let mut sp_changed = false;
        if let Some(e) = self.world.get_entity_mut(actor_name) {
            let max_ep = e.max_energy;
            let old_ep = e.energy;
            if ult_cost > 0.0 && ult_cost < max_ep - 1e-6 {
                e.energy = (old_ep - ult_cost).max(0.0);
            } else {
                e.energy = 0.0;
            }
            if let Some(receipt) = self.strict.receipt.as_mut() {
                receipt.energy_spent = old_ep - e.energy;
            }
            sp_changed = (e.energy - old_ep).abs() > 1e-9;
        }
        if sp_changed {
            self.world.check_property_changes(Some(actor_name))?;
        }
        self.action_seq += 1;
        self.av_batch_seq += 1;
        let ult_sk_key = self
            .world
            .control_skill_mapping
            .get(&(actor_name.to_string(), "ControlSkill03".to_string()))
            .cloned()
            .unwrap_or_else(|| "Skill03".to_string());
        let targets = target_ids.unwrap_or_else(|| {
            self.resolve_skill_targets(actor_name, &ult_sk_key, &ult_ab, false, false)
        });
        let tail = UltimateTail {
            actor: actor_name.into(),
            ability: ult_ab,
            targets: targets.clone(),
            dmg_before: self.world.damage_log.len(),
            one_more_steps: 0,
            resumable: self.strict.active && self.decision().is_some(),
        };
        if self.world.track_action_tags {
            self.world.action_template_tags.clear();
        }
        if let Some((ability, frame)) = self.execute_skill_frame_with_ctx(
            actor_name, &tail.ability, &ult_sk_key, targets, "Ultra", "Ultra", true,
            None, None, tail.resumable,
        )? {
            self.suspend_action(ability, ActionTail::Ultimate(frame, tail));
            return Ok(true);
        }
        self.finish_ultimate_action(actor_name, tail)
    }

    fn finish_ultimate_action(&mut self, actor_name: &str, mut tail: UltimateTail) -> Result<bool, String> {
        while self
            .world
            .pending_use_skill_one_more
            .get(actor_name)
            .is_some_and(|q| !q.is_empty())
        {
            let alive = self
                .world
                .get_entity(actor_name)
                .is_some_and(|e| e.current_hp > 0.0 || e.is_infinite_hp);
            if tail.resumable && alive {
                if tail.one_more_steps >= 16 {
                    return Err(format!("{actor_name}: ultimate chain limit"));
                }
                if !self.ultimate_buttons(actor_name)?.is_empty() {
                    self.strict.ultimate = Some(Box::new(tail));
                    return Ok(true);
                }
            }
            if !alive || tail.one_more_steps >= 16 {
                if let Some(q) = self.world.pending_use_skill_one_more.get_mut(actor_name) {
                    q.clear();
                }
                break;
            }
            tail.one_more_steps += 1;
            let (ctrl_type, child_idx, _) = self
                .world
                .pending_use_skill_one_more
                .get_mut(actor_name)
                .map(|q| q.remove(0))
                .unwrap_or_else(|| ("ControlSkill03".to_string(), None, false));
            let def_key = match ctrl_type.as_str() {
                "ControlSkill02" => "Skill02",
                "ControlSkill03" => "Skill03",
                _ => "Skill01",
            };
            let sub_sk_type = "Ultra";
            let base_sk_key = self
                .world
                .control_skill_mapping
                .get(&(actor_name.to_string(), ctrl_type.clone()))
                .cloned()
                .unwrap_or_else(|| def_key.to_string());
            let sub_sk_key = if let Some(ci) = child_idx {
                let ss = self.skill_sets.get(actor_name);
                let replay_child = self.replay_plan.as_ref().and_then(|plan| {
                    let front = plan.ult_queue.front()?;
                    if front.actor == actor_name
                        && (front.av - self.world.current_av).abs() <= 0.25
                        && front.skill_id > 0
                    {
                        let list = ss?.skill_child_lists.get(&base_sk_key)?;
                        let ids = &ss?.skill_ids_by_key;
                        list.iter()
                            .find(|ck| ids.get(ck.as_str()).copied() == Some(front.skill_id))
                            .cloned()
                    } else {
                        None
                    }
                });
                replay_child
                    .or_else(|| {
                        ss.and_then(|s| s.skill_child_lists.get(&base_sk_key))
                            .and_then(|list| list.get(ci))
                            .cloned()
                    })
                    .unwrap_or(base_sk_key)
            } else {
                base_sk_key
            };
            let sub_ab = self
                .skill_sets
                .get(actor_name)
                .and_then(|ss| {
                    ss.skill_abilities_by_key
                        .get(&sub_sk_key)
                        .filter(|a| !a.is_empty())
                        .cloned()
                        .or_else(|| match ctrl_type.as_str() {
                            "ControlSkill02" => Some(ss.skill_ability.clone()),
                            "ControlSkill03" => Some(ss.ult_ability.clone()),
                            _ => Some(ss.basic_ability.clone()),
                        })
                })
                .unwrap_or_default();
            if sub_ab.is_empty() {
                continue;
            }
            let replay_sub_targets = self.replay_plan.as_ref().and_then(|plan| {
                let front = plan.ult_queue.front()?;
                if front.actor == actor_name && (front.av - self.world.current_av).abs() <= 0.25 {
                    front.target_ids.clone()
                } else {
                    None
                }
            });
            if self.replay_plan.is_some() {
                self.replay_on_auto_chained_skill(actor_name, 0);
            }
            let sub_targets = self.followup_targets(
                actor_name, &sub_sk_key, &sub_ab, false, replay_sub_targets,
            )?;
            if let Some((ability, frame)) = self.execute_skill_frame_with_ctx(
                actor_name, &sub_ab, &sub_sk_key, sub_targets, sub_sk_type, sub_sk_type,
                false, None, None, tail.resumable,
            )? {
                self.suspend_action(ability, ActionTail::Ultimate(frame, tail));
                return Ok(true);
            }
        }
        let UltimateTail { ability: ult_ab, targets: locked_ult_targets, dmg_before, one_more_steps, .. } = tail;
        self.finish_chain(actor_name, &ult_ab, "Ultra", &locked_ult_targets, one_more_steps)?;
        if self.world.score_only {
            self.record_turn_score(actor_name, "Ultimate", locked_ult_targets.first().map(String::as_str));
        } else {
            let dmg_dealt: f64 = self
                .world
                .damage_log
                .iter_from(dmg_before)
                .map(|r| r.breakdown.final_damage)
                .sum();
            self.turn_log.push(TurnEventRecord {
                turn_id: self.world.current_turn_id,
                action_seq: self.action_seq,
                wave: self.world.current_wave,
                av: self.world.current_av,
                cycle: self.current_cycle(),
                actor_name: actor_name.to_string(),
                action_kind: "Ultimate".to_string(),
                ability_name: ult_ab,
                sp_after: self.world.sp.current_sp,
                damage_dealt: dmg_dealt,
                targets: locked_ult_targets,
                action_tags: if self.world.track_action_tags {
                    std::mem::take(&mut self.world.action_template_tags)
                } else {
                    Vec::new()
                },
                dmg_log_start: dmg_before,
                dmg_log_end: self.world.damage_log.len(),
            });
        }
        Ok(true)
    }

    pub fn cast_ultimate(
        &mut self,
        actor_name: &str,
        target_ids: Option<Vec<String>>,
    ) -> Result<bool, String> {
        if !self.request_ultimate(actor_name, target_ids) {
            return Ok(false);
        }
        self.drain_scheduler()?;
        Ok(true)
    }

    /// Execute a registered `ConfigCommonSkillPool` skill (1-to-1 with `runtime.py::cast_common_skill`).
    pub fn cast_common_skill(&mut self, actor_id: &str, skill_id: i32) -> Result<bool, String> {
        let alive = self
            .world
            .get_entity(actor_id)
            .is_some_and(|e| e.current_hp > 0.0 || e.is_infinite_hp);
        if !alive {
            return Ok(false);
        }
        let Some((sk_name, def)) = self.world.find_common_skill(actor_id, skill_id) else {
            return Ok(false);
        };
        if def.entry_ability.is_empty() {
            return Ok(false);
        }
        if !self.world.is_common_skill_usable(actor_id, &def) {
            return Ok(false);
        }
        let t_type = if def.target_type.is_empty() {
            "AllTeamMember"
        } else {
            def.target_type.as_str()
        };
        let eff_tgts: Vec<String> = match t_type {
            "AllTeamMember" => self
                .world
                .entities
                .iter()
                .filter(|e| {
                    !e.is_enemy
                        && !e.is_countdown
                        && !e.is_battle_event
                        && !e.is_unselectable
                        && e.current_hp > 0.0
                })
                .map(|e| e.name.clone())
                .collect(),
            "AllEnemy" => self
                .world
                .entities
                .iter()
                .filter(|e| {
                    e.is_enemy
                        && !e.is_countdown
                        && !e.is_unselectable
                        && e.current_hp > 0.0
                })
                .map(|e| e.name.clone())
                .collect(),
            _ => vec![actor_id.to_string()],
        };
        self.world.scheduler.action_frame_depth += 1;
        self.action_seq += 1;
        self.av_batch_seq += 1;
        let res = self.execute_skill_frame(
            actor_id,
            &def.entry_ability,
            &sk_name,
            eff_tgts,
            "Unknown",
            "Unknown",
            false,
        );
        self.world.scheduler.action_frame_depth = (self.world.scheduler.action_frame_depth - 1).max(0);
        res?;
        if self.world.scheduler.action_frame_depth == 0 {
            self.drain_scheduler()?;
        }
        Ok(true)
    }

    /// Execute the current turn's primary action, drain extra actions/ultimates, end turn, and check waves.
    pub fn execute_current_turn(
        &mut self,
        action_override: Option<ActionKind>,
        target_ids: Option<Vec<String>>,
    ) -> Result<Option<String>, String> {
        for _ in 0..16 {
            if self.world.current_turn_entity.is_some() {
                break;
            }
            if !self.has_living_side(true) || !self.has_living_side(false) {
                return Ok(None);
            }
            if self.advance_to_next_turn()?.is_none() {
                if self.alive_names().is_empty()
                    || !self.has_living_side(true)
                    || !self.has_living_side(false)
                {
                    return Ok(None);
                }
                // Self-destructing countdown / memosprite / battle-event cleared its own turn on TurnBegin;
                // continue advancing to the next living unit.
                continue;
            }
        }
        let Some(actor_name) = self.world.current_turn_entity.clone() else {
            return Ok(None);
        };

        let (is_enemy, is_memosprite, is_dummy, is_battle_event, is_countdown, is_dead, policy, policy_idx) = match self.world.get_entity(&actor_name) {
            Some(e) => (
                e.is_enemy,
                e.is_memosprite,
                e.is_dummy,
                e.is_battle_event,
                e.is_countdown,
                e.current_hp <= 0.0 && !e.is_infinite_hp,
                e.policy.clone(),
                e.policy_index,
            ),
            None => return Ok(None),
        };
        let disabled = self
            .world
            .modifier_engine
            .has_behavior_flag(&actor_name, "DisableAction", None);

        let no_living_enemies_for_ally = !is_enemy && !self.has_living_side(true);
        let skip_current_turn = self
            .world
            .get_entity_mut(&actor_name)
            .map(|e| std::mem::take(&mut e.skip_current_turn))
            .unwrap_or(false);

        let has_charm_flag = !is_enemy
            && !is_dummy
            && !is_battle_event
            && !is_countdown
            && self
                .world
                .modifier_engine
                .has_behavior_flag(&actor_name, "Charm", None);
        let target_is_ally = target_ids.as_ref().is_some_and(|ts| {
            !ts.is_empty()
                && ts
                    .iter()
                    .all(|t| self.world.get_entity(t).is_some_and(|e| !e.is_enemy))
        });
        let run_charm_action = has_charm_flag
            && if self.replay_plan.is_some() {
                matches!(action_override, Some(ActionKind::Basic) | None) && target_is_ally
            } else {
                true
            };

        if !skip_current_turn && !is_dead && !disabled && !no_living_enemies_for_ally {
            if is_enemy && self.enemy_ai_states.contains_key(&actor_name) {
                self.execute_enemy_ai_turn(&actor_name)?;
                if self.strict.active
                    && (self.strict.skill.is_some()
                        || self.strict.enemy_target.is_some()
                        || self.enemy_sub_action_pending(&actor_name))
                {
                    return Ok(Some(actor_name));
                }
            } else if run_charm_action {
                fn count_damage_json(v: &serde_json::Value) -> usize {
                    use serde_json::Value;
                    match v {
                        Value::Array(arr) => arr.iter().map(count_damage_json).sum(),
                        Value::Object(m) => {
                            let t = m.get("$type").and_then(Value::as_str).unwrap_or("");
                            if t == "RPG.GameCore.DamageByAttackProperty" {
                                1
                            } else if t == "RPG.GameCore.LoopExecuteTaskListWithInterval"
                                || t == "RPG.GameCore.LoopExecuteTaskList"
                            {
                                let loops = m
                                    .get("MaxLoopCount")
                                    .and_then(|c| c.get("FixedValue").or(Some(c)))
                                    .and_then(|fv| fv.get("Value").or(Some(fv)))
                                    .and_then(Value::as_f64)
                                    .unwrap_or(1.0)
                                    .max(1.0) as usize;
                                let inner = m.get("TaskList").map(count_damage_json).unwrap_or(0);
                                loops.saturating_mul(inner)
                            } else if t == "RPG.GameCore.PredicateTaskList" {
                                let succ = m
                                    .get("SuccessTaskList")
                                    .map(count_damage_json)
                                    .unwrap_or(0);
                                let fail = m
                                    .get("FailedTaskList")
                                    .map(count_damage_json)
                                    .unwrap_or(0);
                                succ.max(fail)
                            } else if t == "RPG.GameCore.Retarget"
                                || t == "RPG.GameCore.RetargetList"
                            {
                                let inner = m.get("TaskList").map(count_damage_json).unwrap_or(0);
                                let fail = m
                                    .get("FailedTaskList")
                                    .map(count_damage_json)
                                    .unwrap_or(0);
                                inner.max(fail)
                            } else {
                                let mut total = 0;
                                for (k, val) in m {
                                    if matches!(
                                        k.as_str(),
                                        "TaskList" | "SuccessTaskList" | "FailedTaskList"
                                    ) {
                                        total += count_damage_json(val);
                                    }
                                }
                                total
                            }
                        }
                        _ => 0,
                    }
                }
                self.world.in_charm_action = true;
                self.world.charm_target_override =
                    target_ids.as_ref().and_then(|v| v.first().cloned());
                self.world.pending_charm_skill = None;
                let mut charm_ev_ctx = ExecutionContext::new(&actor_name, "");
                self.world
                    .dispatch_event("OnCharmAction", Some(&actor_name), &mut charm_ev_ctx)?;
                let pending_charm = self.world.pending_charm_skill.take();
                let charm_res = (|| -> Result<(), String> {
                    if let Some((charmed_actor, charm_targets)) = pending_charm {
                        let basic_sk_key = self
                            .world
                            .control_skill_mapping
                            .get(&(charmed_actor.clone(), "ControlSkill01".to_string()))
                            .or_else(|| self.world.turn_control_skill_snapshot.get(&charmed_actor))
                            .cloned()
                            .unwrap_or_else(|| "Skill01".to_string());
                        let basic_ab = self
                            .skill_sets
                            .get(&charmed_actor)
                            .and_then(|ss| {
                                ss.skill_abilities_by_key
                                    .get(&basic_sk_key)
                                    .filter(|a| !a.is_empty())
                                    .cloned()
                                    .or_else(|| {
                                        (!ss.basic_ability.is_empty())
                                            .then(|| ss.basic_ability.clone())
                                    })
                            })
                            .unwrap_or_default();
                        let hit_count = if !basic_ab.is_empty() {
                            self.world
                                .bundle
                                .abilities
                                .get(&basic_ab)
                                .map(|ab| {
                                    // Count hits targeting the primary AbilityTargetEntity
                                    // (adjacent/blast Retarget hits are separate targets).
                                    let mut cnt = 0usize;
                                    for raw in ab.on_start.iter() {
                                        if raw
                                            .get("$type")
                                            .and_then(serde_json::Value::as_str)
                                            == Some("RPG.GameCore.Retarget")
                                        {
                                            continue;
                                        }
                                        let is_adj = raw
                                            .get("TargetType")
                                            .and_then(|tt| tt.get("Alias"))
                                            .and_then(serde_json::Value::as_str)
                                            .is_some_and(|a| a.contains("Adjoin"));
                                        if is_adj {
                                            continue;
                                        }
                                        cnt += count_damage_json(raw);
                                    }
                                    cnt
                                })
                                .unwrap_or(1)
                        } else {
                            1
                        };
                        self.world.charm_skill_max_hit_count = hit_count.max(1) as f64;
                        self.world.charm_active_target = charm_targets.first().cloned();
                        if !basic_ab.is_empty() {
                            self.execute_skill_frame(
                                &charmed_actor,
                                &basic_ab,
                                &basic_sk_key,
                                charm_targets,
                                "Basic",
                                "Normal",
                                false,
                            )?;
                        }
                        let mut fin_ctx = ExecutionContext::new(&charmed_actor, &basic_ab);
                        fin_ctx.param_entity2_id = Some(charmed_actor.clone());
                        self.world.dispatch_event(
                            "OnListenCharmDamagePerformFinish",
                            None,
                            &mut fin_ctx,
                        )?;
                        let mut ae_ctx = ExecutionContext::new(&charmed_actor, &basic_ab);
                        self.world
                            .dispatch_event("OnActionEnd", Some(&charmed_actor), &mut ae_ctx)?;
                    }
                    Ok(())
                })();
                self.world.in_charm_action = false;
                self.world.charm_target_override = None;
                self.world.charm_active_target = None;
                self.world.charm_skill_max_hit_count = 1.0;
                charm_res?;
                if !self.strict.active {
                    self.drain_scheduler()?;
                }
            } else {
            self.action_seq += 1;
            self.av_batch_seq += 1;

            let mut dummy_prefer_minion = false;
            let mut attack_type_override: Option<String> = None;
            let mut servant_sk_key_override: Option<String> = None;
            let mut assist_sk_key_override: Option<String> = None;
            let replay_assist_sid = self.pending_replay_assist_skill_id.take();
            let replay_assist_def = if let Some(sid) = replay_assist_sid {
                match self.world.find_common_skill(&actor_name, sid) {
                    Some(found) => Some(found),
                    None => {
                        return Err(format!(
                            "assist common skill {sid} is not bound on {actor_name}"
                        ));
                    }
                }
            } else {
                None
            };
            let (action_kind_str, ability_name, skill_type_str) = if let Some((sk_name, def)) = replay_assist_def {
                assist_sk_key_override = Some(sk_name);
                ("Assist".to_string(), def.entry_ability, "Assist".to_string())
            } else if is_enemy {
                let skills = self
                    .skill_sets
                    .get(&actor_name)
                    .map(|s| s.enemy_skills.clone())
                    .unwrap_or_default();
                let ab = if skills.is_empty() {
                    String::new()
                } else {
                    let cur = self.enemy_turn_cursor.entry(actor_name.clone()).or_insert(0);
                    let chosen = skills[*cur % skills.len()].clone();
                    *cur += 1;
                    chosen
                };
                ("EnemySkill".to_string(), ab, "Skill".to_string())
            } else if is_dummy {
                let (ab, stype, _mapped_key, atk_ov, prefer_minion) =
                    self.resolve_battle_event_skill(&actor_name, action_override);
                dummy_prefer_minion = prefer_minion;
                attack_type_override = atk_ov;
                ("BattleEvent".to_string(), ab, stype)
            } else if is_memosprite {
                let ss = self
                    .skill_sets
                    .get(&actor_name)
                    .cloned()
                    .or_else(|| {
                        let avatar_id = self
                            .world
                            .get_entity(&actor_name)
                            .map(|e| e.avatar_id as i32)
                            .unwrap_or(0);
                        self.world
                            .servant_blueprints
                            .get(&avatar_id)
                            .or_else(|| {
                                self.world
                                    .servant_blueprints
                                    .values()
                                    .find(|bp| bp.name == actor_name)
                            })
                            .map(|bp| ActorSkillSet {
                                basic_ability: bp.basic_ability.clone(),
                                skill_ability: bp.skill_ability.clone(),
                                skill_abilities_by_key: bp.skill_abilities_by_key.clone(),
                                skill_sp_bases: bp.skill_sp_bases.clone(),
                                ..ActorSkillSet::default()
                            })
                    })
                    .unwrap_or_default();
                let intent_char = if policy.is_empty() {
                    'E'
                } else {
                    policy
                        .as_bytes()
                        .get(policy_idx % policy.len())
                        .copied()
                        .unwrap_or(b'E') as char
                };
                let want_skill = match action_override {
                    Some(ActionKind::Skill) => true,
                    Some(ActionKind::Basic) | Some(ActionKind::MemospriteSkill) => false,
                    _ => intent_char == 'E' || intent_char == 'e',
                };
                let is_player_controlled = self
                    .world
                    .get_entity(&actor_name)
                    .is_some_and(|e| e.is_player_controlled);
                let has_skill02 = !ss.skill_ability.is_empty()
                    || ss.skill_abilities_by_key.contains_key("Skill02")
                    || self
                        .world
                        .control_skill_mapping
                        .contains_key(&(actor_name.clone(), "ControlSkill02".to_string()));
                let (eff_sk_key_owned, ab) = if is_player_controlled && want_skill && has_skill02 {
                    let sk_key = self
                        .world
                        .control_skill_mapping
                        .get(&(actor_name.clone(), "ControlSkill02".to_string()))
                        .cloned()
                        .unwrap_or_else(|| "Skill02".to_string());
                    let mapped_ab = ss
                        .skill_abilities_by_key
                        .get(&sk_key)
                        .cloned()
                        .unwrap_or_default();
                    let ab = if !mapped_ab.is_empty() {
                        mapped_ab
                    } else if !ss.skill_ability.is_empty() {
                        ss.skill_ability
                    } else {
                        ss.basic_ability
                    };
                    (sk_key, ab)
                } else {
                    let sk_key = self
                        .world
                        .control_skill_mapping
                        .get(&(actor_name.clone(), "ControlSkill01".to_string()))
                        .or_else(|| self.world.turn_control_skill_snapshot.get(&actor_name))
                        .cloned()
                        .unwrap_or_else(|| "Skill01".to_string());
                    let mapped_ab = ss
                        .skill_abilities_by_key
                        .get(&sk_key)
                        .cloned()
                        .unwrap_or_default();
                    let ab = if !mapped_ab.is_empty() {
                        mapped_ab
                    } else if !ss.basic_ability.is_empty() {
                        ss.basic_ability
                    } else {
                        ss.skill_ability
                    };
                    (sk_key, ab)
                };
                servant_sk_key_override = Some(eff_sk_key_owned);
                ("Servant".to_string(), ab, "Servant".to_string())
            } else if is_countdown {
                ("Countdown".to_string(), String::new(), "Skill".to_string())
            } else {
                let in_hold_now = self.world.scheduler.continuous_action_hold();
                if !in_hold_now {
                    self.world.continuous_skill_uses = 0;
                    self.world.continuous_skill_count_baseline = None;
                }
                let mut want_skill = match action_override {
                    Some(ActionKind::Skill) => true,
                    Some(ActionKind::Basic) | Some(ActionKind::MemospriteSkill) => false,
                    _ => self.eval_policy_want_skill(&actor_name, &policy, policy_idx),
                };
                if in_hold_now && want_skill && self.world.should_stop_continuous_skill(&actor_name) {
                    want_skill = false;
                }
                let ss = self
                    .skill_sets
                    .get(&actor_name)
                    .cloned()
                    .or_else(|| {
                        let avatar_id = self
                            .world
                            .get_entity(&actor_name)
                            .filter(|e| e.is_avatar_change_target)
                            .map(|e| e.avatar_id as i32)?;
                        self.world
                            .avatar_change_blueprints
                            .get(&avatar_id)
                            .map(|bp| ActorSkillSet {
                                basic_ability: bp.skill01_ability.clone(),
                                basic_sp_delta: -bp.skill01_sp_cost,
                                ..ActorSkillSet::default()
                            })
                    })
                    .unwrap_or_default();
                let resolved_skill_ab = self
                    .world
                    .control_skill_mapping
                    .get(&(actor_name.clone(), "ControlSkill02".to_string()))
                    .and_then(|k| ss.skill_abilities_by_key.get(k))
                    .filter(|a| !a.is_empty())
                    .cloned()
                    .unwrap_or_else(|| ss.skill_ability.clone());
                let resolved_basic_ab = self
                    .world
                    .control_skill_mapping
                    .get(&(actor_name.clone(), "ControlSkill01".to_string()))
                    .or_else(|| self.world.turn_control_skill_snapshot.get(&actor_name))
                    .and_then(|k| ss.skill_abilities_by_key.get(k))
                    .filter(|a| !a.is_empty())
                    .cloned()
                    .unwrap_or_else(|| ss.basic_ability.clone());
                let skill_sk_key = self
                    .world
                    .control_skill_mapping
                    .get(&(actor_name.clone(), "ControlSkill02".to_string()))
                    .cloned()
                    .unwrap_or_else(|| "Skill02".to_string());
                let basic_sk_key = self
                    .world
                    .control_skill_mapping
                    .get(&(actor_name.clone(), "ControlSkill01".to_string()))
                    .or_else(|| self.world.turn_control_skill_snapshot.get(&actor_name))
                    .cloned()
                    .unwrap_or_else(|| "Skill01".to_string());
                let eff_skill_sp = self.resolve_sp_delta(&actor_name, &skill_sk_key, ss.skill_sp_delta);
                let eff_basic_sp = self.resolve_sp_delta(&actor_name, &basic_sk_key, ss.basic_sp_delta);
                let cost = (-eff_skill_sp).max(0);
                let skill_usable = self.replay_plan.is_some()
                    || (self.is_skill_usable(&actor_name, &skill_sk_key)
                        && !self.has_disabled_skill_type(&actor_name, "Skill")
                        && !self.has_disabled_skill_type(&actor_name, "BPSkill")
                        && !self.has_disabled_skill_type(&actor_name, "ControlSkill02"));
                let use_skill = want_skill
                    && skill_usable
                    && !resolved_skill_ab.is_empty()
                    && (cost == 0 || self.world.can_consume_sp_with_boost(&actor_name, cost));

                if let Some(e) = self.world.get_entity_mut(&actor_name) {
                    e.policy_index += 1;
                }

                if use_skill {
                    if self.world.continuous_skill_count_baseline.is_none()
                        && self.world.continuous_skill_caps.contains_key(&actor_name)
                    {
                        self.world.continuous_skill_count_baseline =
                            Some(self.world.skill_count_layers(&actor_name));
                    }
                    self.world.continuous_skill_uses += 1;
                    self.change_control_bp(&actor_name, "Skill", eff_skill_sp, false)?;
                    self.consume_non_persistent_skill_overrides(&actor_name, &skill_sk_key);
                    ("Skill".to_string(), resolved_skill_ab, "BPSkill".to_string())
                } else {
                    self.change_control_bp(&actor_name, "Basic", eff_basic_sp, false)?;
                    self.consume_non_persistent_skill_overrides(&actor_name, &basic_sk_key);
                    ("Basic".to_string(), resolved_basic_ab, "Normal".to_string())
                }
            };

            let cur_sk_key_owned: String = match skill_type_str.as_str() {
                "Normal" => self
                    .world
                    .control_skill_mapping
                    .get(&(actor_name.clone(), "ControlSkill01".to_string()))
                    .or_else(|| self.world.turn_control_skill_snapshot.get(&actor_name))
                    .cloned()
                    .unwrap_or_else(|| "Skill01".to_string()),
                "BPSkill" => self
                    .world
                    .control_skill_mapping
                    .get(&(actor_name.clone(), "ControlSkill02".to_string()))
                    .cloned()
                    .unwrap_or_else(|| "Skill02".to_string()),
                "Servant" => servant_sk_key_override
                    .or_else(|| {
                        self.world
                            .control_skill_mapping
                            .get(&(actor_name.clone(), "ControlSkill01".to_string()))
                            .cloned()
                    })
                    .or_else(|| {
                        self.world
                            .control_skill_mapping
                            .get(&(actor_name.clone(), "ControlSkill02".to_string()))
                            .cloned()
                    })
                    .or_else(|| self.world.turn_control_skill_snapshot.get(&actor_name).cloned())
                    .or_else(|| {
                        self.skill_sets.get(&actor_name).and_then(|ss| {
                            ss.skill_abilities_by_key
                                .iter()
                                .find(|(_, v)| *v == &ability_name)
                                .map(|(k, _)| k.clone())
                        })
                    })
                    .unwrap_or_else(|| "Skill01".to_string()),
                _ => assist_sk_key_override.unwrap_or_else(|| ability_name.clone()),
            };
            let cur_sk_key = cur_sk_key_owned.as_str();
            if matches!(skill_type_str.as_str(), "BPSkill" | "Normal") {
                self.update_fake_skill_hold(&actor_name, cur_sk_key);
            }
            let targets = target_ids.unwrap_or_else(|| {
                self.resolve_skill_targets(
                    &actor_name,
                    cur_sk_key,
                    &ability_name,
                    is_enemy,
                    dummy_prefer_minion,
                )
            });
            let attack_type_str = attack_type_override.as_deref().unwrap_or(&skill_type_str);
            let first_target = targets.first().cloned();
            let logged_targets = if self.world.score_only {
                Vec::new()
            } else {
                targets.clone()
            };
            let dmg_before = self.world.damage_log.len();
            if self.world.track_action_tags {
                self.world.action_template_tags.clear();
            }
            self.execute_skill_frame(
                &actor_name,
                &ability_name,
                cur_sk_key,
                targets,
                &skill_type_str,
                attack_type_str,
                false,
            )?;
            // Drain UseSkillOneMore chained sub-actions (e.g. Pollux multi-breath / Archer chain)
            let mut one_more_steps = 0usize;
            while self
                .world
                .pending_use_skill_one_more
                .get(&actor_name)
                .is_some_and(|q| !q.is_empty())
            {
                let alive = self
                    .world
                    .get_entity(&actor_name)
                    .is_some_and(|e| e.current_hp > 0.0 || e.is_infinite_hp);
                if !alive || one_more_steps >= 16 {
                    if let Some(q) = self.world.pending_use_skill_one_more.get_mut(&actor_name) {
                        q.clear();
                    }
                    break;
                }
                one_more_steps += 1;
                let (mut ctrl_type, child_idx, _) = self
                    .world
                    .pending_use_skill_one_more
                    .get_mut(&actor_name)
                    .map(|q| q.remove(0))
                    .unwrap_or_else(|| ("ControlSkill01".to_string(), None, false));
                let mut sub_dec_tgts: Option<Vec<String>> = None;
                let mut sub_decided_by_plan = false;
                let is_controlled_servant = is_memosprite
                    && self
                        .world
                        .get_entity(&actor_name)
                        .is_some_and(|e| e.is_player_controlled);
                if !is_battle_event && is_controlled_servant && self.replay_plan.is_some() {
                    if let Some((dec_kind, dec_tgts)) = self.pop_replay_actor_decision(&actor_name, false) {
                        ctrl_type = match dec_kind {
                            ActionKind::Skill => "ControlSkill02".to_string(),
                            ActionKind::Ultimate => "ControlSkill03".to_string(),
                            _ => "ControlSkill01".to_string(),
                        };
                        sub_dec_tgts = dec_tgts;
                        sub_decided_by_plan = true;
                    } else {
                        if let Some(q) = self.world.pending_use_skill_one_more.get_mut(&actor_name) {
                            q.clear();
                        }
                        break;
                    }
                }
                let (sub_sk_key, sub_ab, sub_sk_type_owned, sub_atk_type_owned) = if is_battle_event {
                    let mut chosen_kind: Option<ActionKind> = match ctrl_type.as_str() {
                        "ControlSkill02" => Some(ActionKind::Skill),
                        "ControlSkill03" => Some(ActionKind::Ultimate),
                        _ => Some(ActionKind::Basic),
                    };
                    if !self.battle_event_action_plan.is_empty() {
                        if let Some((dec_kind, dec_tgts)) =
                            self.pop_replay_battle_event_decision(&actor_name)
                        {
                            chosen_kind = Some(dec_kind);
                            sub_dec_tgts = dec_tgts;
                            sub_decided_by_plan = true;
                        } else {
                            if let Some(q) = self.world.pending_use_skill_one_more.get_mut(&actor_name) {
                                q.clear();
                            }
                            break;
                        }
                    }
                    let (ab, stype, sk_key, atk_ov, _prefer_minion) =
                        self.resolve_battle_event_skill(&actor_name, chosen_kind);
                    let atk_t = atk_ov.unwrap_or_else(|| stype.clone());
                    (sk_key, ab, stype, atk_t)
                } else {
                    let (def_key, sub_sk_type) = match ctrl_type.as_str() {
                        "ControlSkill02" => ("Skill02", if is_memosprite { "Servant" } else { "BPSkill" }),
                        "ControlSkill03" => ("Skill03", if is_memosprite { "Servant" } else { "Ultra" }),
                        _ => ("Skill01", if is_memosprite { "Servant" } else { "Normal" }),
                    };
                    let base_sk_key = self
                        .world
                        .control_skill_mapping
                        .get(&(actor_name.clone(), ctrl_type.clone()))
                        .cloned()
                        .unwrap_or_else(|| def_key.to_string());
                    let sub_sk_key = if let Some(ci) = child_idx {
                        self.skill_sets
                            .get(&actor_name)
                            .and_then(|ss| ss.skill_child_lists.get(&base_sk_key))
                            .and_then(|list| list.get(ci))
                            .cloned()
                            .unwrap_or(base_sk_key)
                    } else {
                        base_sk_key
                    };
                    let sub_ss = self
                        .skill_sets
                        .get(&actor_name)
                        .cloned()
                        .or_else(|| {
                            if !is_memosprite {
                                return None;
                            }
                            let avatar_id = self
                                .world
                                .get_entity(&actor_name)
                                .map(|e| e.avatar_id as i32)
                                .unwrap_or(0);
                            self.world
                                .servant_blueprints
                                .get(&avatar_id)
                                .or_else(|| {
                                    self.world
                                        .servant_blueprints
                                        .values()
                                        .find(|bp| bp.name == actor_name)
                                })
                                .map(|bp| ActorSkillSet {
                                    basic_ability: bp.basic_ability.clone(),
                                    skill_ability: bp.skill_ability.clone(),
                                    skill_abilities_by_key: bp.skill_abilities_by_key.clone(),
                                    skill_sp_bases: bp.skill_sp_bases.clone(),
                                    ..ActorSkillSet::default()
                                })
                        })
                        .unwrap_or_default();
                    let sub_ab = sub_ss
                        .skill_abilities_by_key
                        .get(&sub_sk_key)
                        .filter(|a| !a.is_empty())
                        .cloned()
                        .unwrap_or_else(|| match ctrl_type.as_str() {
                            "ControlSkill02" => sub_ss.skill_ability.clone(),
                            "ControlSkill03" => sub_ss.ult_ability.clone(),
                            _ => sub_ss.basic_ability.clone(),
                        });
                    (sub_sk_key, sub_ab, sub_sk_type.to_string(), sub_sk_type.to_string())
                };
                if sub_ab.is_empty() {
                    continue;
                }
                if self.replay_plan.is_some() && !sub_decided_by_plan {
                    self.replay_on_auto_chained_skill(&actor_name, 0);
                }
                let sub_targets = self.followup_targets(
                    &actor_name, &sub_sk_key, &sub_ab, is_enemy, sub_dec_tgts,
                )?;
                self.execute_skill_frame(
                    &actor_name,
                    &sub_ab,
                    &sub_sk_key,
                    sub_targets,
                    &sub_sk_type_owned,
                    &sub_atk_type_owned,
                    false,
                )?;
            }
            self.finish_chain(&actor_name, &ability_name, &skill_type_str, &logged_targets, one_more_steps)?;
            if self.world.score_only {
                self.record_turn_score(&actor_name, &action_kind_str, first_target.as_deref());
            } else {
                let dmg_dealt: f64 = self
                    .world
                    .damage_log
                    .iter_from(dmg_before)
                    .map(|r| r.breakdown.final_damage)
                    .sum();
                self.turn_log.push(TurnEventRecord {
                    turn_id: self.world.current_turn_id,
                    action_seq: self.action_seq,
                    wave: self.world.current_wave,
                    av: self.world.current_av,
                    cycle: self.current_cycle(),
                    actor_name: actor_name.clone(),
                    action_kind: action_kind_str,
                    ability_name,
                    sp_after: self.world.sp.current_sp,
                    damage_dealt: dmg_dealt,
                    targets: logged_targets,
                    action_tags: if self.world.track_action_tags {
                        std::mem::take(&mut self.world.action_template_tags)
                    } else {
                        Vec::new()
                    },
                    dmg_log_start: dmg_before,
                    dmg_log_end: self.world.damage_log.len(),
                });
            }
            }
        }
        self.complete_primary_action(&actor_name)?;
        if self.strict.active {
            return Ok(Some(actor_name));
        }
        self.drain_scheduler()?;

        // Natural turn end
        if !self.world.scheduler.continuous_action_hold() {
            if self.replay_plan.is_some() {
                self.replay_on_pre_turn_end(&actor_name)?;
                self.drain_scheduler()?;
            }
            self.end_current_turn(&actor_name)?;
            if self.replay_plan.is_some() {
                self.replay_on_turn_action_completed(&actor_name, false)?;
                self.drain_scheduler()?;
            }
            if !self.world.scheduler.continuous_action_hold() {
                self.trigger_auto_use_ultra_skills()?;
                if self.auto_ult {
                    self.enqueue_ready_ultimates();
                }
                self.drain_scheduler()?;
            }
        } else if self.replay_plan.is_some() {
            self.replay_on_turn_action_completed(&actor_name, false)?;
            self.drain_scheduler()?;
        }

        // Wave transition if all enemies defeated and next wave pending
        if self.can_transition_wave() {
            self.transition_to_next_wave()?;
        }

        Ok(Some(actor_name))
    }

    pub(crate) fn complete_primary_action(&mut self, actor_name: &str) -> Result<(), String> {
        self.turn_primary_action_done = true;
        self.world.turn_primary_action_done = true;

        // Enqueue auto-ultimates & drain scheduler
        if self.auto_ult {
            self.enqueue_ready_ultimates();
        }
        if self.world.scheduler.has_pending() {
            let mut sub_ctx = ExecutionContext::new(actor_name.to_string(), "");
            sub_ctx.param_entity_id = Some(actor_name.to_string());
            self.world
                .dispatch_event("OnListenBeforeTurnPhase1End", None, &mut sub_ctx)?;
        }
        Ok(())
    }

    fn suspend_action(&mut self, ability: AbilityContinuation, tail: ActionTail) {
        self.strict.skill = Some(Box::new(SuspendedSkill {
            ability: Some(ability), tail: Arc::new(tail), wave: None,
        }));
    }

    pub(super) fn suspend_wave_monster(&mut self, ability: AbilityContinuation, tail: WaveTail) {
        self.suspend_action(ability, ActionTail::WaveMonster(tail));
    }

    pub(super) fn suspend_enemy(
        &mut self, ability: AbilityContinuation, frame: SkillFrame, tail: EnemySkillTail,
    ) {
        self.suspend_action(ability, ActionTail::Enemy(frame, tail));
    }

    pub(crate) fn suspend_elation(
        &mut self, ability: AbilityContinuation, frame: SkillFrame, tail: ElationTail,
    ) {
        self.suspend_action(ability, ActionTail::Elation(frame, tail));
    }

    pub(crate) fn suspend_turn_opening(
        &mut self, ability: AbilityContinuation, enemy: bool, after_phase1: Option<bool>,
    ) {
        self.suspend_action(ability, ActionTail::TurnOpening { enemy, after_phase1 });
    }

    pub(crate) fn suspend_insert(&mut self, ability: AbilityContinuation, tail: InsertTail) {
        self.suspend_action(ability, ActionTail::Insert(tail));
    }

    pub(crate) fn suspend_insert_log(
        &mut self, frame: AbilityContinuation, actor: String, ability: String, skill_type: String, dmg_before: usize,
    ) {
        self.suspend_action(frame, ActionTail::InsertLog { actor, ability, skill_type, dmg_before });
    }

    pub(crate) fn finish_suspended_skill(
        &mut self, skill: SuspendedSkill, result: Result<Box<ExecutionContext>, String>,
    ) -> Result<(), String> {
        let mut tail = Arc::unwrap_or_clone(skill.tail);
        let frame = match &mut tail {
            ActionTail::Control(frame, _) | ActionTail::Ultimate(frame, _)
            | ActionTail::Enemy(frame, _) | ActionTail::Elation(frame, _) => Some(frame),
            ActionTail::TurnOpening { enemy, after_phase1 } => {
                return self.run_turn_opening(*result?, *enemy, *after_phase1).map(|_| ());
            }
            ActionTail::TurnPhase2 { actor, phase2_started } => {
                let mut ctx = result?;
                if !*phase2_started {
                    self.run_turn_phase2(actor, &mut ctx, true, true)?;
                }
                return Ok(());
            }
            _ => None,
        };
        let mut status = Ok(());
        if let Some(frame) = frame.filter(|frame| frame.opening.is_some()) {
            let opening = frame.opening.take().unwrap();
            match result {
                Ok(ctx) => {
                    frame.ctx = *ctx;
                    match self.run_skill_opening(frame, *opening, true) {
                        Ok(Some(ability)) => {
                            self.strict.skill = Some(Box::new(SuspendedSkill {
                                ability: Some(ability), tail: Arc::new(tail), wave: skill.wave,
                            }));
                            return Ok(());
                        }
                        Ok(None) => (),
                        Err(err) => status = Err(err),
                    }
                }
                Err(err) => {
                    frame.ctx = opening.ability;
                    status = Err(err);
                }
            }
        } else {
            status = result.map(|_| ());
        }
        self.finish_action_tail(tail, status)?;
        if let Some(wave) = skill.wave {
            if let Some(next) = self.strict.skill.as_mut() {
                next.wave = Some(wave);
            } else {
                self.finish_wave_monster(wave)?;
            }
        }
        Ok(())
    }

    fn finish_action_tail(&mut self, tail: ActionTail, result: Result<(), String>) -> Result<(), String> {
        let (frame, tail) = match tail {
            ActionTail::PaidControl { action, skill_key, targets } => {
                result?;
                let actor = action.actor.clone();
                self.start_paid_control(action, skill_key, targets, None, true)?;
                return self.finish_control_turn(&actor);
            }
            ActionTail::Control(frame, tail) => (frame, tail),
            ActionTail::TurnOpening { .. } | ActionTail::TurnPhase2 { .. } => unreachable!("handled before skill settlement"),
            ActionTail::Ultimate(frame, tail) => {
                let actor = frame.ctx.caster_id.clone();
                let ability = frame.ctx.ability_name.clone();
                self.finish_skill_frame(&actor, &ability, frame, result)?;
                // The interrupted primary or insert still owns its turn and its tail.
                return self.finish_ultimate_action(&actor, tail).map(|_| ());
            }
            ActionTail::WaveMonster(tail) => {
                result?;
                return self.finish_wave_monster(tail);
            }
            ActionTail::Enemy(frame, tail) => {
                let actor = frame.ctx.caster_id.clone();
                let ability = frame.ctx.ability_name.clone();
                let result = self.finish_skill_frame(&actor, &ability, frame, result);
                return self.resume_enemy_skill(&actor, ability, tail, result);
            }
            ActionTail::Insert(tail) => return self.finish_insert_ability(tail, result, true),
            ActionTail::InsertLog { actor, ability, skill_type, dmg_before } => {
                result?;
                self.log_scheduled_action(actor, ability, skill_type, dmg_before);
                return Ok(());
            }
            ActionTail::Elation(frame, tail) => {
                let result = self.finish_skill_frame(&tail.unit.tid, &tail.unit.entry_ab, frame, result);
                return self.finish_elation_unit(tail, result);
            }
        };
        let ability = frame.ctx.ability_name.clone();
        self.finish_skill_frame(&tail.action.actor, &ability, frame, result)?;
        self.finish_resumed_control(tail)
    }

    pub(crate) fn confirm_ultimate_skill(
        &mut self, actor: &str, key: &str, ability: &str, targets: &[String],
    ) -> Result<bool, String> {
        let mut tail = self.strict.ultimate.take().ok_or("missing ultimate action")?;
        self.world.pending_use_skill_one_more.get_mut(actor).unwrap().remove(0);
        tail.one_more_steps += 1;
        if let Some((ability, frame)) = self.execute_skill_frame_with_ctx(
            actor, ability, key, targets.to_vec(), "Ultra", "Ultra", false, None, None, true,
        )? {
            self.suspend_action(ability, ActionTail::Ultimate(frame, *tail));
            return Ok(true);
        }
        self.finish_ultimate_action(actor, *tail)
    }

    pub(crate) fn confirm_control_skill(
        &mut self, actor: &str, key: &str, ability: &str, targets: &[String],
    ) -> Result<bool, String> {
        if !self.requires_confirmation(actor)? || !self.world.scheduler.continuous_action_hold() {
            return Err(format!("{actor}/{key}: no held UseSkillOneMore confirmation"));
        }
        let mut tail = self.strict.confirm.take().ok_or("missing control action")?;
        self.world.pending_use_skill_one_more.get_mut(actor).unwrap().remove(0);
        tail.one_more_steps += 1;
        // Continue the parent frame: no second BP payment, action number or turn tail.
        if let Some((ability, frame)) = self.execute_skill_frame_with_ctx(
            actor, ability, key, targets.to_vec(), "Normal", "Normal", false, None, None, true,
        )? {
            self.suspend_action(ability, ActionTail::Control(frame, *tail));
        } else {
            self.finish_resumed_control(*tail)?;
        }
        Ok(true)
    }

    fn finish_resumed_control(&mut self, tail: ControlTail) -> Result<(), String> {
        let actor = tail.action.actor.clone();
        self.finish_control_action(tail)?;
        self.finish_control_turn(&actor)
    }

    pub(crate) fn abort_ultimate_confirm(&mut self, mut tail: UltimateTail) -> Result<(), String> {
        let actor = tail.actor.clone();
        self.world.pending_use_skill_one_more.remove(&actor);
        let release_hold = !self.paused_insert_in_hold
            || !self.has_living_side(true)
            || !self.has_living_side(false);
        if release_hold {
            tail.one_more_steps = tail.one_more_steps.max(1);
            self.finish_ultimate_action(&actor, tail)?;
        } else {
            let mut ctx = ExecutionContext::new(actor.clone(), tail.ability.clone());
            ctx.param_entity_id = Some(actor.clone());
            ctx.current_skill_type = "Ultra".to_owned();
            ctx.current_attack_type = "Ultra".to_owned();
            ctx.skill_target_ids = tail.targets.clone();
            ctx.ability_target_ids = tail.targets.clone();
            self.finish_skill_events(&actor, &mut ctx)?;
            tail.one_more_steps = 0;
            self.finish_ultimate_action(&actor, tail)?;
        }
        let stale_child_container = self
            .world
            .control_skill_mapping
            .get(&(actor.clone(), "ControlSkill03".into()))
            .is_some_and(|key| {
                self.skill_sets.get(&actor).is_some_and(|ss| {
                    ss.skill_child_lists.contains_key(key)
                        && ss
                            .skill_abilities_by_key
                            .get(key)
                            .is_none_or(String::is_empty)
                })
            });
        if stale_child_container {
            self.world
                .control_skill_mapping
                .remove(&(actor, "ControlSkill03".into()));
        }
        Ok(())
    }

    pub(crate) fn abort_control_confirm(&mut self, mut tail: ControlTail) -> Result<(), String> {
        let actor = tail.action.actor.clone();
        self.world.pending_use_skill_one_more.remove(&actor);
        tail.one_more_steps = tail.one_more_steps.max(1);
        self.strict.clear_held_target(&actor);
        self.finish_resumed_control(tail)
    }

    fn finish_control_turn(&mut self, actor: &str) -> Result<(), String> {
        if self.strict.control_paused() {
            return Ok(());
        }
        if let Some(insert) = self.paused_insert_action.take() {
            self.finish_manual_insert(insert)?;
        } else {
            self.complete_primary_action(actor)?;
        }
        Ok(())
    }

    /// Trigger automatic Ultra skills registered via `RPG.GameCore.AutoUseUltraSkill`
    /// for non-player entities (e.g., BattleEvent 60044) when energy reaches `max_energy`
    /// (1-to-1 with `simulator/vm/runtime.py::VMRuntime::trigger_auto_use_ultra_skills`).
    pub(crate) fn trigger_auto_use_ultra_skills(&mut self) -> Result<(), String> {
        if self.world.auto_use_entity_ultra_skills.is_empty() {
            return Ok(());
        }
        let entries: Vec<(String, Option<serde_json::Value>)> = self
            .world
            .auto_use_entity_ultra_skills
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (tid, tgt_spec) in entries {
            if self.world.in_auto_ultra.contains(&tid) || self.is_manual_assist_ultra(&tid) {
                continue;
            }
            let Some(actor) = self.world.get_entity(&tid).filter(|e| {
                let is_non_player_avatar = e.is_enemy
                    || e.is_battle_event
                    || e.is_countdown
                    || e.is_dummy
                    || e.is_memosprite;
                let alive = e.is_countdown || e.current_hp > 0.0 || e.is_infinite_hp;
                is_non_player_avatar
                    && alive
                    && e.max_energy > 0.0
                    && e.energy >= e.max_energy - 1e-6
            }) else {
                continue;
            };
            let energy_before = actor.energy;
            let dis_ultra = self
                .world
                .direct_skill_type_disables
                .get(&tid)
                .is_some_and(|s| s.contains("Ultra"))
                || self
                    .world
                    .modifier_engine
                    .get_owner_modifier_uids(&tid, None)
                    .into_iter()
                    .any(|u| {
                        self.world
                            .modifier_engine
                            .get_modifier(u)
                            .is_some_and(|m| !m.destroyed && m.disabled_skill_types.contains("Ultra"))
                    });
            if dis_ultra
                || self
                    .world
                    .modifier_engine
                    .has_behavior_flag(&tid, "STAT_CTRL", None)
            {
                continue;
            }
            let ultra_skill = self.world.battle_event_skills.get(&tid).and_then(|smap| {
                smap.iter()
                    .find(|(_, meta)| meta.skill_type == "Ultra" && !meta.entry_ability.is_empty())
                    .or_else(|| {
                        smap.iter().find(|(_, meta)| {
                            meta.attack_type == "Ultra" && !meta.entry_ability.is_empty()
                        })
                    })
                    .or_else(|| {
                        smap.get_key_value("Skill03")
                            .filter(|(_, meta)| !meta.entry_ability.is_empty())
                    })
                    .map(|(k, meta)| (k.clone(), meta.entry_ability.clone()))
            });
            let Some((sk_name, entry_ab)) = ultra_skill else {
                continue;
            };
            let dmg_log_start = self.world.damage_log.len();
            self.world.in_auto_ultra.insert(tid.clone());
            let run_res = (|| -> Result<(), String> {
                if let Some(e) = self.world.get_entity_mut(&tid) {
                    e.energy = 0.0;
                }
                let mut prep_ctx = ExecutionContext::new(tid.clone(), entry_ab.clone());
                prep_ctx.param_entity_id = Some(tid.clone());
                self.world
                    .dispatch_event("OnUltraSkillPrepare", Some(&tid), &mut prep_ctx)?;

                self.world.sync_views();
                let mut resolve_ctx = ExecutionContext::new(tid.clone(), entry_ab.clone());
                resolve_ctx.modifier_owner_id = Some(tid.clone());
                let mut eff_tgts = if let Some(ref spec) = tgt_spec {
                    crate::vm::target_alias::resolve_target_type(
                        &self.world,
                        Some(spec),
                        &resolve_ctx,
                    )
                } else {
                    Vec::new()
                };
                if eff_tgts.is_empty() {
                    eff_tgts = self
                        .world
                        .entities
                        .iter()
                        .filter(|e| {
                            e.is_enemy
                                && !e.is_countdown
                                && !e.is_unselectable
                                && (e.current_hp > 0.0 || e.is_infinite_hp)
                        })
                        .map(|e| e.name.clone())
                        .collect();
                }

                let prev_skill_name =
                    std::mem::replace(&mut self.world.current_skill_name, sk_name.clone());
                let prev_skill_actor =
                    std::mem::replace(&mut self.world.current_skill_actor, tid.clone());
                let prev_turn_skill_targets = std::mem::replace(
                    &mut self.world.current_turn_skill_targets,
                    eff_tgts.clone(),
                );
                let prev_sp_base = self.world.active_skill_sp_base.replace(0.0);
                let prev_sp_ratio = std::mem::replace(&mut self.world.skill_sp_ratio_granted, false);
                let prev_sp_explicit =
                    std::mem::replace(&mut self.world.skill_sp_explicit_modify_granted, false);

                let frame_res = (|| -> Result<(), String> {
                    let mut pre_ctx = ExecutionContext::new(tid.clone(), entry_ab.clone());
                    pre_ctx.skill_target_ids = eff_tgts.clone();
                    pre_ctx.param_skill_targets = eff_tgts.clone();
                    pre_ctx.current_skill_type = "Ultra".to_string();
                    self.world
                        .dispatch_event("OnBeforeSkillCost", Some(&tid), &mut pre_ctx)?;
                    self.world
                        .dispatch_event("OnBeforeSkillUse", Some(&tid), &mut pre_ctx)?;
                    let mut lpre_ctx = pre_ctx.clone();
                    lpre_ctx.param_entity_id = Some(tid.clone());
                    self.world.dispatch_param_flag_callback(
                        "CallBackBefore_OnListenBeforeSkillUse",
                        &lpre_ctx,
                    )?;
                    self.world
                        .dispatch_event("OnListenBeforeSkillUse", None, &mut lpre_ctx)?;

                    let mut exec_ctx = ExecutionContext::new(tid.clone(), entry_ab.clone());
                    exec_ctx.ability_target_ids = eff_tgts.clone();
                    exec_ctx.skill_target_ids = eff_tgts.clone();
                    exec_ctx.param_skill_targets = eff_tgts.clone();
                    exec_ctx.current_skill_type = "Ultra".to_string();
                    exec_ctx.current_attack_type = "Ultra".to_string();
                    self.world.execute_ability(&entry_ab, exec_ctx, "OnStart")?;

                    let mut post_ctx = ExecutionContext::new(tid.clone(), entry_ab.clone());
                    post_ctx.skill_target_ids = eff_tgts.clone();
                    post_ctx.param_skill_targets = eff_tgts.clone();
                    post_ctx.current_skill_type = "Ultra".to_string();
                    self.world
                        .dispatch_event("OnAfterSkillUse", Some(&tid), &mut post_ctx)?;
                    let mut lpost_ctx = post_ctx.clone();
                    lpost_ctx.param_entity_id = Some(tid.clone());
                    self.world
                        .dispatch_event("OnListenAfterSkillUse", None, &mut lpost_ctx)?;

                    let mut ae_ctx = ExecutionContext::new(tid.clone(), entry_ab.clone());
                    self.world
                        .dispatch_event("OnActionEnd", Some(&tid), &mut ae_ctx)?;
                    let mut lae_ctx = ExecutionContext::new(tid.clone(), entry_ab.clone());
                    lae_ctx.param_entity_id = Some(tid.clone());
                    self.world
                        .dispatch_event("OnListenActionEnd", None, &mut lae_ctx)?;

                    let mut settle_ctx = ExecutionContext::new(tid.clone(), entry_ab.clone());
                    settle_ctx.param_entity_id = Some(tid.clone());
                    settle_ctx.param_flags =
                        vec!["CallBack_SettleSkillOrInsertAbility".to_string()];
                    self.world
                        .dispatch_event("CheckParamFlagCallBack", None, &mut settle_ctx)?;

                    let mut aa_ctx = ExecutionContext::new(tid.clone(), entry_ab.clone());
                    self.world
                        .dispatch_event("OnAfterAction", Some(&tid), &mut aa_ctx)?;
                    let mut laa_ctx = ExecutionContext::new(tid.clone(), entry_ab.clone());
                    laa_ctx.param_entity_id = Some(tid.clone());
                    self.world
                        .dispatch_event("OnListenAfterAction", None, &mut laa_ctx)?;
                    Ok(())
                })();

                self.world.current_turn_skill_targets = prev_turn_skill_targets;
                self.world.current_skill_name = prev_skill_name;
                self.world.current_skill_actor = prev_skill_actor;
                self.world.active_skill_sp_base = prev_sp_base;
                self.world.skill_sp_ratio_granted = prev_sp_ratio;
                self.world.skill_sp_explicit_modify_granted = prev_sp_explicit;
                frame_res?;
                if self.world.native_challenge && !self.world.score_only {
                    self.auto_ultra_log.push(crate::simulator::AutoUltraRecord {
                        wave: self.world.current_wave,
                        turn_id: self.world.current_turn_id,
                        after_action: self.action_seq,
                        av: self.world.current_av,
                        actor: tid.clone(),
                        skill_key: sk_name,
                        ability: entry_ab,
                        targets: eff_tgts,
                        energy_before,
                        energy_after: self.world.get_entity(&tid).map(|e| e.energy),
                        dmg_log_start,
                        dmg_log_end: self.world.damage_log.len(),
                    });
                }
                Ok(())
            })();
            self.world.in_auto_ultra.remove(&tid);
            run_res?;
        }
        Ok(())
    }

    pub(crate) fn end_current_turn(&mut self, actor_name: &str) -> Result<(), String> {
        if self.begin_turn_end(actor_name, false)? {
            self.drain_scheduler()?;
        }
        self.finish_turn_end(actor_name)
    }

    pub(crate) fn begin_turn_end(&mut self, actor_name: &str, resumable: bool) -> Result<bool, String> {
        self.world.status_mgr.tick_on_turn_end(actor_name);
        let mut te_ctx = ExecutionContext::new(actor_name.to_string(), "");
        te_ctx.param_entity_id = Some(actor_name.to_string());

        self.world.in_turn_phase1_end = true;
        self.world
            .dispatch_event("OnListenBeforeTurnPhase1End", None, &mut te_ctx)?;
        self.world
            .dispatch_event("OnListenTurnEnd", None, &mut te_ctx)?;
        self.world.in_turn_phase1_end = false;
        self.world
            .process_on_level_turn_end(actor_name, &mut te_ctx)?;

        let run_phase2 = self.world.get_entity(actor_name).is_some_and(|e| {
            (!e.is_countdown || e.is_battle_event) && (e.current_hp > 0.0 || e.is_infinite_hp)
        });
        if run_phase2 {
            self.run_turn_phase2(actor_name, &mut te_ctx, false, resumable)?;
        }
        Ok(run_phase2)
    }

    fn run_turn_phase2(
        &mut self, actor: &str, ctx: &mut ExecutionContext, skip_begin: bool, resumable: bool,
    ) -> Result<(), String> {
        for (event, owner) in [("OnListenTurnPhase2Begin", None), ("OnPhase2", Some(actor))]
            .into_iter().skip(usize::from(skip_begin))
        {
            if resumable {
                if let Some(ability) = self.world.dispatch_resumable_event(event, owner, ctx)? {
                    self.suspend_action(ability, ActionTail::TurnPhase2 {
                        actor: actor.to_owned(), phase2_started: owner.is_some(),
                    });
                    break;
                }
            } else {
                self.world.dispatch_event(event, owner, ctx)?;
            }
        }
        Ok(())
    }

    pub(crate) fn finish_turn_end(&mut self, actor_name: &str) -> Result<(), String> {
        let mut reset_dist = self.world.pending_turn_reset_distance.take().unwrap_or(10000.0);
        if let Some(set_delay) = self.world.pending_turn_set_delay_dist.take() {
            reset_dist = (reset_dist + set_delay).max(0.0);
        }
        let immediate_jump = std::mem::take(&mut self.world.pending_turn_immediate_jump);
        let skip_reset = self
            .world
            .get_entity(actor_name)
            .is_some_and(|e| e.skip_reset_dist_on_turn_end);
        if skip_reset {
            // Python `core._end_current_turn`：`_vm_skip_reset_dist_on_turn_end` 生效时
            // 不重置跑道，距离仍为 0 则该单位在同 AV 再次就绪。
            self.world.pending_turn_reset_distance = None;
            self.world.pending_turn_set_delay_dist = None;
            let action_state_locked = self
                .world
                .get_entity(actor_name)
                .is_some_and(|e| !e.action_state_false_keys.is_empty());
            if let Some(e) = self.world.get_entity_mut(actor_name) {
                e.skip_reset_dist_on_turn_end = false;
                if action_state_locked {
                    e.distance_remaining = 1e12;
                    if e.saved_distance_before_action_state_false.is_none() {
                        e.saved_distance_before_action_state_false = Some(10000.0);
                    }
                }
            }
            if !action_state_locked
                && self
                    .world
                    .get_entity(actor_name)
                    .is_some_and(|e| e.distance_remaining <= 1e-6)
            {
                self.notify_entity_ready(actor_name, immediate_jump);
            }
        } else {
            if let Some(e) = self.world.get_entity_mut(actor_name) {
                e.reset_distance(reset_dist);
            }
            if self
                .world
                .get_entity(actor_name)
                .is_some_and(|e| e.distance_remaining <= 1e-6)
            {
                self.notify_entity_ready(actor_name, immediate_jump);
            }
        }

        self.world.turn_control_skill_snapshot.remove(actor_name);
        self.world.current_turn_entity = None;
        self.turn_began_broken = false;
        self.turn_primary_action_done = false;
        self.world.turn_primary_action_done = false;
        self.world.sync_views();
        Ok(())
    }

    /// Execute one complete turn step (returns `None` if battle ended).
    pub fn step(
        &mut self,
        action_override: Option<ActionKind>,
        target_ids: Option<Vec<String>>,
    ) -> Result<Option<String>, String> {
        if !self.battle_started {
            self.start_battle(false)?;
        }
        if !self.has_living_side(true) || !self.has_living_side(false) {
            return Ok(None);
        }
        for _ in 0..16 {
            if self.world.current_turn_entity.is_some() {
                break;
            }
            if !self.has_living_side(true) || !self.has_living_side(false) {
                return Ok(None);
            }
            if self.advance_to_next_turn()?.is_none() {
                if self.alive_names().is_empty()
                    || !self.has_living_side(true)
                    || !self.has_living_side(false)
                {
                    return Ok(None);
                }
                continue;
            }
        }
        if self.world.current_turn_entity.is_none() {
            return Ok(None);
        }
        self.execute_current_turn(action_override, target_ids)
    }

    /// Run battle until `max_av`, `max_turns`, victory, or defeat.
    pub fn run_until_av(&mut self, max_av: f64, max_turns: usize) -> Result<BattleSummary, String> {
        if !self.battle_started {
            self.start_battle(false)?;
        }
        let mut turns = 0usize;
        while turns < max_turns {
            if !self.has_living_side(true) || !self.has_living_side(false) {
                break;
            }
            let next_av = self.peek_landing_av();
            if next_av > max_av + 1e-6 {
                break;
            }
            if self.step(None, None)?.is_none() {
                break;
            }
            turns += 1;
        }
        let (total_damage, total_hits) = if self.world.score_only {
            (self.world.score_total_damage, self.world.score_total_hits)
        } else {
            (
                self.world
                    .damage_log
                    .iter()
                    .map(|r| r.breakdown.final_damage)
                    .sum(),
                self.world.damage_log.len(),
            )
        };
        Ok(BattleSummary {
            total_turns: self.world.current_turn_id,
            total_actions: self.action_seq,
            final_av: self.world.current_av,
            final_cycle: self.current_cycle(),
            final_wave: self.world.current_wave,
            total_damage,
            total_hits,
            victory: !self.has_living_side(true) && self.pending_waves.is_empty(),
            defeat: !self.has_living_side(false),
        })
    }
}
