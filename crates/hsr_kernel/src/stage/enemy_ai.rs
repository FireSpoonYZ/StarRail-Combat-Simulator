//! Enemy AI specification, state tracking, target selection, and turn execution.

use crate::entity::{DeathState, Entity};
use crate::expr::dotnet_hash;
use crate::simulator::TurnSimulator;
use crate::vm::predicates::eval_predicate;
use crate::vm::random::RandomKind;
use crate::vm::target_alias::{resolve_target_alias, resolve_target_type, ExecutionContext};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::Deserialize;
use serde_json::Value;
use std::sync::Arc;

mod selector;
use selector::{DecisionTail, Selector};

#[derive(Debug, Clone, Default, Deserialize, serde::Serialize)]
pub struct EnemySkillMeta {
    #[serde(default)]
    pub trigger_key: String,
    #[serde(default)]
    pub skill_id: i32,
    #[serde(default)]
    pub entry_ability: String,
    #[serde(default = "default_one_f64")]
    pub delay_ratio: f64,
    #[serde(default)]
    pub target_type: String,
    #[serde(default)]
    pub skill_target_type: String,
    #[serde(default)]
    pub allow_enemy_servant: String,
    #[serde(default)]
    #[serde(with = "crate::vm::checkpoint_option")]
    pub complex_skill_ai: Option<Value>,
    #[serde(default)]
    pub verified_hp_shield_ai: bool,
    #[serde(default)]
    pub friend_select_caster: bool,
    #[serde(default)]
    pub plain_friend_select: bool,
    #[serde(default)]
    pub is_passive: bool,
    #[serde(default)]
    pub has_damage: bool,
    #[serde(default)]
    pub sp_hit_base: f64,
}

fn default_one_f64() -> f64 {
    1.0
}

fn default_equal_str() -> String {
    "Equal".to_string()
}

#[derive(Debug, Clone, Default, Deserialize, serde::Serialize)]
pub struct EnemyUsabilityAxis {
    #[serde(default)]
    pub skill_name: String,
    #[serde(default)]
    pub initial_cd: i32,
    #[serde(default)]
    pub cd: i32,
    #[serde(default)]
    pub check_score: f64,
}

#[derive(Debug, Clone, Default, Deserialize, serde::Serialize)]
pub struct EnemyAIDecision {
    #[serde(default)]
    pub decision_name: String,
    #[serde(default)]
    pub phase_condition: Option<i32>,
    #[serde(default = "default_equal_str")]
    pub phase_compare_type: String,
    #[serde(default)]
    pub ai_flag_condition: Option<i32>,
    #[serde(default)]
    pub next_ai_flag: Option<i32>,
    #[serde(default)]
    pub use_skills: Vec<String>,
    #[serde(default)]
    pub condition_predicates: Vec<Value>,
    #[serde(default)]
    pub root_task: Value,
    #[serde(default = "default_one_f64")]
    pub success_score: f64,
    #[serde(default)]
    pub usability_axes: Vec<EnemyUsabilityAxis>,
}

impl EnemyAIDecision {
    fn matches_phase(&self, phase: i32) -> bool {
        let Some(cond) = self.phase_condition else {
            return true;
        };
        match self.phase_compare_type.as_str() {
            "Equal" => phase == cond,
            "GreaterEqual" => phase >= cond,
            "Greater" => phase > cond,
            "LessEqual" => phase <= cond,
            "Less" => phase < cond,
            _ => phase == cond,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, serde::Serialize)]
pub struct EnemyAISpec {
    #[serde(default = "default_one_i32")]
    pub initial_ai_flag: i32,
    #[serde(default)]
    pub has_one_more: bool,
    #[serde(default)]
    pub decisions: Vec<EnemyAIDecision>,
    #[serde(default)]
    pub skills_by_key: FxHashMap<String, EnemySkillMeta>,
    #[serde(default)]
    pub override_ai_skill_sequence: Vec<i32>,
}

fn default_one_i32() -> i32 {
    1
}

/// Only the unexecuted tail of the current AI decision is known at an interrupt.
/// A subsequent decision (including its target selection) runs after the window.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct EnemyTurnCursor {
    turn: i64,
    action_idx: usize,
    sub_idx: usize,
    pending_skills: Vec<String>,
    can_one_more: bool,
    next_turn_one_more: bool,
}

/// A selector can suspend before UseSkill commits its sub-action number.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct EnemyTargetTail {
    actor: String,
    cursor: EnemyTurnCursor,
    draw: EnemyDraw,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
enum EnemyDraw {
    UseSkill(String, EnemySkillMeta),
    Selector(Box<DecisionTail>),
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct EnemySkillTail {
    cursor: EnemyTurnCursor,
    prev_sp_hit_base: f64,
    dmg_before: usize,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct EnemyAIState {
    pub spec: Arc<EnemyAISpec>,
    pub phase: i32,
    pub ai_flag: i32,
    pub turn_count: i32,
    pub skill_last_used_turn: FxHashMap<String, i32>,
    pub has_one_more: bool,
    pub vm_manages_one_more: bool,
    pub ai_selected_targets: FxHashMap<String, Vec<String>>,
    pub fast_action_provider_synced: bool,
    cursor: Option<EnemyTurnCursor>,
}

impl EnemyAIState {
    pub fn from_spec(spec: EnemyAISpec) -> Self {
        let ai_flag = spec.initial_ai_flag;
        let has_one_more = spec.has_one_more;
        Self {
            spec: Arc::new(spec),
            phase: 1,
            ai_flag,
            turn_count: 0,
            skill_last_used_turn: FxHashMap::default(),
            has_one_more,
            vm_manages_one_more: false,
            ai_selected_targets: FxHashMap::default(),
            fast_action_provider_synced: false,
            cursor: None,
        }
    }

    fn passes_usability(&self, dec: &EnemyAIDecision) -> bool {
        for ax in &dec.usability_axes {
            match self.skill_last_used_turn.get(&ax.skill_name) {
                None => {
                    if self.turn_count < ax.initial_cd {
                        return false;
                    }
                }
                Some(&last) => {
                    if (self.turn_count - last) < ax.cd.max(1) {
                        return false;
                    }
                }
            }
        }
        true
    }
}

#[test]
fn fork_shares_enemy_spec_but_not_flags_cooldowns_or_targets() {
    let root = EnemyAIState::from_spec(EnemyAISpec::default());
    let mut fork = root.clone();
    assert!(Arc::ptr_eq(&root.spec, &fork.spec));
    fork.ai_flag += 1;
    fork.skill_last_used_turn.insert("Skill01".into(), 1);
    fork.ai_selected_targets
        .insert("Skill01".into(), vec!["Ally".into()]);
    assert_ne!(root.ai_flag, fork.ai_flag);
    assert!(root.skill_last_used_turn.is_empty());
    assert!(root.ai_selected_targets.is_empty());
}

impl TurnSimulator {
    pub fn set_enemy_ai_json(&mut self, entity_name: &str, ai_json: &str) -> Result<(), String> {
        let spec: EnemyAISpec = serde_json::from_str(ai_json)
            .map_err(|e| format!("invalid EnemyAISpec json for {entity_name}: {e}"))?;
        let mut state = EnemyAIState::from_spec(spec);
        let tpl_id = if let Some(ent) = self.world.get_entity(entity_name) {
            state.phase = ent.monster_phase.max(1);
            ent.monster_template_id
        } else {
            0
        };
        let mut sp_bases: Vec<(String, f64)> = Vec::new();
        for (sk_key, sk_meta) in &state.spec.skills_by_key {
            self.world.skill_meta_for_cooldown.insert(
                (entity_name.to_string(), sk_key.clone()),
                (sk_meta.skill_id, tpl_id),
            );
            if sk_meta.sp_hit_base > 0.0 {
                sp_bases.push((sk_key.clone(), sk_meta.sp_hit_base));
            }
        }
        self.world
            .enemy_skill_sp_hit_bases
            .insert(entity_name.to_string(), sp_bases);
        self.enemy_ai_states.insert(entity_name.to_string(), state);
        Ok(())
    }

    pub(crate) fn living_allies_ordered(&self) -> Vec<String> {
        let mut avatars: Vec<&Entity> = Vec::new();
        let mut memos: Vec<&Entity> = Vec::new();
        for e in &self.world.entities {
            if !e.is_enemy
                && !e.is_countdown
                && !e.is_unselectable
                && (self.world.free_run_rng_seed.is_none() || (!e.is_battle_event && !e.is_departed
                    && !e.is_stage_controller && !e.is_dummy && !e.removed_from_battle
                    && !e.vm_limbo_pending && !e.unselectable_by_teams.contains("TeamDark")))
                && (e.current_hp > 0.0 || e.is_infinite_hp)
            {
                if e.is_memosprite {
                    memos.push(e);
                } else {
                    avatars.push(e);
                }
            }
        }
        let avatar_rank: FxHashMap<&str, usize> = avatars
            .iter()
            .enumerate()
            .map(|(i, e)| (e.name.as_str(), i))
            .collect();
        memos.sort_by_key(|m| {
            m.master_name
                .as_deref()
                .and_then(|mn| avatar_rank.get(mn).copied())
                .unwrap_or(99)
        });
        let mut out = Vec::with_capacity(avatars.len() + memos.len());
        for a in avatars {
            out.push(a.name.clone());
        }
        for m in memos {
            out.push(m.name.clone());
        }
        out
    }

    fn selectable_enemy_team(&self, ctx: &ExecutionContext) -> Vec<String> {
        let mut team = resolve_target_alias(&self.world, "AllTeamMember", ctx);
        team.retain(|name| self.world.get_entity(name).is_some_and(|e| {
            e.is_living_selectable_enemy() && !e.removed_from_battle && !e.not_in_formation
                && !e.vm_limbo_pending && !e.is_dummy && !e.is_stage_controller
        }));
        team
    }

    fn candidate_overrides_enemy_select(&self, name: &str) -> bool {
        let engine = &self.world.modifier_engine;
        if engine.has_behavior_flag(name, "TauntForAutoLock", None)
            || engine.has_behavior_flag(name, "Charm", None)
        {
            return true;
        }
        let mut seen_self_taunt = false;
        for &uid in engine.owner_modifier_uids_slice(name, None) {
            let Some(m) = engine.get_modifier(uid).filter(|m| !m.destroyed) else {
                continue;
            };
            let Some(def) = self.world.bundle.lookup_instance_modifier(
                m.def_id,
                &m.name,
                &m.reference_mod_name,
                &m.ability_name,
            ) else {
                continue;
            };
            let has_restrict = def.target_select_restrict.is_some()
                || !def.target_select_restrict_type.is_empty();
            let has_taunt =
                def.behavior_flags.contains("Taunt") || m.behavior_flags.contains("Taunt");
            if !has_restrict && !has_taunt {
                continue;
            }
            // A target's own EnemySelect TargetSelectRestrict (e.g. MCommon_CTRL_Taunt,
            // DeadLock_Target) only constrains that target's own cast, not enemy aggro.
            if def.target_select_restrict_type == "EnemySelect"
                && def.target_select_restrict.is_some()
            {
                seen_self_taunt |= has_taunt;
                continue;
            }
            return true;
        }
        engine.has_behavior_flag(name, "Taunt", None) && !seen_self_taunt
    }

    pub(crate) fn resolve_enemy_skill_targets(
        &mut self,
        actor_name: &str,
        sk: &EnemySkillMeta,
        ai_picked: &[String],
        sub_idx: usize,
        plan_idx: Option<usize>,
    ) -> Result<Vec<String>, String> {
        self.pick_enemy_skill_targets(actor_name, sk, ai_picked, sub_idx, plan_idx, false)?
            .ok_or_else(|| "unexpected enemy target suspension".to_owned())
    }

    pub(crate) fn pick_enemy_skill_targets(
        &mut self,
        actor_name: &str,
        sk: &EnemySkillMeta,
        ai_picked: &[String],
        sub_idx: usize,
        plan_idx: Option<usize>,
        can_suspend: bool,
    ) -> Result<Option<Vec<String>>, String> {
        let mut living_allies = self.living_allies_ordered();
        if self.world.free_run_rng_seed.is_some() {
            let ctx = ExecutionContext::new(actor_name, &sk.entry_ability);
            let gap = |detail: &str| self.world.random_gap(&ctx, RandomKind::EnemyTarget, detail);
            if !self.enemy_target_plan.is_empty() || self.replay_plan.is_some() {
                return Err(gap("seeded enemy selection cannot use replay plans"));
            }
            if sk.allow_enemy_servant == "Forbidden" {
                living_allies.retain(|name| self.world.get_entity(name).is_some_and(|e| !e.is_memosprite));
            }
            let target_type = if sk.skill_target_type.is_empty() { &sk.target_type } else { &sk.skill_target_type };
            if matches!(target_type.as_str(), "Self" | "Caster") {
                return Ok(Some(vec![actor_name.to_owned()]));
            }
            if target_type == "AllEnemy" {
                if living_allies.is_empty() {
                    return Err(gap("empty filtered AllEnemy pool"));
                }
                return Ok(Some(living_allies));
            }
            if matches!(target_type.as_str(), "AllTeamMember" | "FriendSelect") {
                self.world.sync_views_fast();
                let team = self.selectable_enemy_team(&ctx);
                if target_type == "AllTeamMember" && !team.is_empty() && ai_picked.is_empty() {
                    return Ok(Some(team));
                }
                if target_type == "FriendSelect" {
                    // 4.8 UseSkill 0x18C0B8596..8648 and 0x18C0B86EA..882C: Next(0,Count)
                    // over the selected list, or the legal same-team pool when no selector ran.
                    if sk.plain_friend_select && sk.complex_skill_ai.is_none() {
                        let pool = if ai_picked.is_empty() {
                            &team[..]
                        } else {
                            ai_picked
                        };
                        let missing =
                            if pool.is_empty() || pool.iter().any(|name| !team.contains(name)) {
                                Some("empty or stale FriendSelect pool")
                            } else if self.world.in_charm_action
                                || self.world.charm_target_override.is_some()
                                || self.world.charm_active_target.is_some()
                                || self.world.pending_charm_skill.is_some()
                                || self.world.target_restricted(actor_name)
                                || pool.iter().any(|name| self.world.target_restricted(name))
                            {
                                Some("unresolved FriendSelect target override")
                            } else {
                                None
                            };
                        if let Some(reason) = missing {
                            let candidates = self.world.target_candidates(&ctx, pool)?;
                            return Err(self.world.unresolved_ai_target(
                                &ctx,
                                &sk.trigger_key,
                                "UseSkill/FriendSelect",
                                &Value::Null,
                                candidates,
                                reason,
                            ));
                        }
                        if pool.len() == 1 {
                            return Ok(Some(pool.to_vec()));
                        }
                        let index = self.world.pick_uniform_index(
                            &ctx,
                            RandomKind::EnemyTarget,
                            pool.iter().cloned(),
                            can_suspend,
                        )?;
                        return Ok(index.map(|i| vec![pool[i].clone()]));
                    }
                    if ai_picked.len() == 1 && team.contains(&ai_picked[0]) {
                        return Ok(Some(ai_picked.to_vec()));
                    }
                    // FriendSelect without exclusions + an explicit Caster entry, never a fallback to self.
                    if sk.friend_select_caster && sk.target_type == "Caster" && ai_picked.is_empty()
                        && team.len() == 1 && team[0] == actor_name && !self.world.target_restricted(actor_name)
                    {
                        return Ok(Some(team));
                    }
                }
                return Err(self.world.random_gap(&ctx, RandomKind::EnemyTarget,
                    &format!("unresolved {target_type} for {}: {team:?}, AI selected {ai_picked:?}", sk.trigger_key)));
            }
            if target_type == "EnemySelect" {
                if !ai_picked.is_empty() {
                    living_allies.retain(|name| ai_picked.contains(name));
                }
                match living_allies.len() {
                    0 => return Err(gap("empty filtered EnemySelect pool")),
                    1 => return Ok(Some(living_allies)),
                    _ => {}
                }
                if let Some(config) = &sk.complex_skill_ai {
                    return self.world.select_complex_target(&ctx, &sk.trigger_key, "ComplexSkillAI",
                        config, &living_allies, false).map(|name| Some(vec![name]));
                }
                // No taunt/lock-on precedence is inferred from ordinary EnemySelect aggro.
                if self.world.in_charm_action || self.world.charm_target_override.is_some()
                    || self.world.charm_active_target.is_some() || self.world.pending_charm_skill.is_some()
                    || self.world.target_restricted(actor_name)
                    || living_allies.iter().any(|name| self.candidate_overrides_enemy_select(name))
                {
                    return Err(gap("unresolved EnemySelect target override"));
                }
                let weights = living_allies.iter().map(|name| {
                    let weight = self.world.calculate_entity_stat_ref(name, crate::status::StatType::Aggro, false, None);
                    (name.clone(), weight)
                }).collect();
                let index = self.world.draw_weighted(&ctx, RandomKind::EnemyTarget, weights, can_suspend)?;
                return Ok(index.map(|i| vec![living_allies.remove(i)]));
            }
            return Err(gap(&format!("unknown enemy targeting rule {target_type:?} for {}", sk.trigger_key)));
        }
        Ok(Some(self.resolve_legacy_skill_targets(actor_name, sk, ai_picked, sub_idx, plan_idx, living_allies)))
    }

    fn resolve_legacy_skill_targets(
        &self,
        actor_name: &str,
        sk: &EnemySkillMeta,
        ai_picked: &[String],
        sub_idx: usize,
        plan_idx: Option<usize>,
        living_allies: Vec<String>,
    ) -> Vec<String> {
        let ai_picked_alive: Vec<String> = ai_picked
            .iter()
            .filter(|tid| {
                self.world
                    .get_entity(tid)
                    .is_some_and(|e| e.current_hp > 0.0 || e.is_infinite_hp)
            })
            .cloned()
            .collect();
        let plan_pick = |pool: &[String]| -> Option<String> {
            if self.enemy_target_plan.is_empty() || pool.is_empty() {
                return None;
            }
            if let Some(pidx) = plan_idx {
                if let Some((_, _, subs)) = self.enemy_target_plan.get(pidx) {
                    let tlist = subs.get(sub_idx).or_else(|| subs.first());
                    if let Some(ts) = tlist {
                        for t in ts {
                            if pool.iter().any(|c| c == t) {
                                return Some(t.clone());
                            }
                        }
                    }
                }
            }
            let now_av = self.world.current_av;
            for (p_av, p_enemy, subs) in &self.enemy_target_plan {
                if (p_av - now_av).abs() < 1.0 && (p_enemy.is_empty() || p_enemy == actor_name) {
                    let tlist = subs.get(sub_idx).or_else(|| subs.first());
                    if let Some(ts) = tlist {
                        for t in ts {
                            if pool.iter().any(|c| c == t) {
                                return Some(t.clone());
                            }
                        }
                    }
                }
            }
            None
        };
        let pick_freerun_ally = |pool: &[String]| -> String {
            if pool.len() <= 1 || !self.enemy_target_plan.is_empty() || self.replay_plan.is_some() {
                return pool[0].clone();
            }
            let mut weights: Vec<f64> = Vec::with_capacity(pool.len());
            let mut total = 0.0;
            for name in pool {
                let w = self
                    .world
                    .get_entity(name)
                    .map(|e| e.base_aggro.max(1.0))
                    .unwrap_or(100.0);
                weights.push(w);
                total += w;
            }
            if total <= 0.0 {
                return pool[0].clone();
            }
            // Deterministic golden-ratio low-discrepancy sampling proportional to official aggro
            // (prevents unrealistic 100% Slot-0 tunnel-vision on sustainless teams while keeping
            // TurnSimulator::clone() bit-identical).
            let u = ((self.action_seq as f64 + 1.0 + sub_idx as f64 * 0.37) * 0.6180339887498949)
                .fract();
            let mut acc = 0.0;
            let threshold = u * total;
            for (idx, &w) in weights.iter().enumerate() {
                acc += w;
                if threshold < acc {
                    return pool[idx].clone();
                }
            }
            pool[pool.len() - 1].clone()
        };
        match sk.target_type.as_str() {
            "Caster" | "Self" => vec![actor_name.to_string()],
            "AllEnemy" => {
                if living_allies.is_empty() {
                    vec![actor_name.to_string()]
                } else {
                    living_allies
                }
            }
            "FriendSelect" => {
                if !ai_picked_alive.is_empty() {
                    if let Some(picked) = plan_pick(&ai_picked_alive) {
                        return vec![picked];
                    }
                    return vec![ai_picked_alive[0].clone()];
                }
                let other_enemies: Vec<String> = self
                    .world
                    .entities
                    .iter()
                    .filter(|e| {
                        e.is_enemy
                            && !e.is_countdown
                            && (e.current_hp > 0.0 || e.is_infinite_hp)
                            && e.name != actor_name
                    })
                    .map(|e| e.name.clone())
                    .collect();
                if let Some(picked) = plan_pick(&other_enemies) {
                    return vec![picked];
                }
                if let Some(first) = other_enemies.into_iter().next() {
                    return vec![first];
                }
                vec![actor_name.to_string()]
            }
            "SkillPointEntity" => {
                let mut others: Vec<&Entity> = self
                    .world
                    .entities
                    .iter()
                    .filter(|e| {
                        e.is_enemy
                            && !e.is_countdown
                            && (e.current_hp > 0.0 || e.is_infinite_hp)
                            && e.name != actor_name
                    })
                    .collect();
                others.sort_by(|a, b| {
                    b.is_boss
                        .cmp(&a.is_boss)
                        .then_with(|| b.base_max_hp.total_cmp(&a.base_max_hp))
                });
                others
                    .first()
                    .map(|e| vec![e.name.clone()])
                    .unwrap_or_else(|| vec![actor_name.to_string()])
            }
            _ => {
                let cand_allies: Vec<String> = if ai_picked_alive.is_empty() {
                    Vec::new()
                } else {
                    living_allies
                        .iter()
                        .filter(|a| ai_picked_alive.contains(a))
                        .cloned()
                        .collect()
                };
                if !sk.has_damage && !ai_picked_alive.is_empty() && cand_allies.is_empty() {
                    if let Some(picked) = plan_pick(&ai_picked_alive) {
                        return vec![picked];
                    }
                    return vec![ai_picked_alive[0].clone()];
                }
                if !cand_allies.is_empty() {
                    if let Some(picked) = plan_pick(&cand_allies) {
                        return vec![picked];
                    }
                    return vec![pick_freerun_ally(&cand_allies)];
                }
                if (sk.has_damage || sk.target_type == "EnemySelect") && !living_allies.is_empty() {
                    if let Some(picked) = plan_pick(&living_allies) {
                        return vec![picked];
                    }
                    return vec![pick_freerun_ally(&living_allies)];
                }
                vec![actor_name.to_string()]
            }
        }
    }

    fn ai_predicate(&self, ctx: &ExecutionContext, pred: &Value) -> Result<bool, String> {
        match eval_predicate(&self.world, Some(pred), ctx) {
            Ok(value) => Ok(value),
            Err(_) if self.world.free_run_rng_seed.is_none() => Ok(false),
            Err(error) => Err(self.world.random_gap(ctx, RandomKind::EnemyTarget,
                &format!("enemy AI predicate {pred}: {error}"))),
        }
    }

    fn apply_ai_skill_selector(
        &self,
        pool: &[String],
        sel: &Value,
        ai_ctx: &ExecutionContext,
    ) -> Result<Vec<String>, String> {
        let seeded = self.world.free_run_rng_seed.is_some();
        let unsupported = || self.world.random_gap(ai_ctx, RandomKind::EnemyTarget,
            &format!("unsupported SelectAISkillTarget selector {sel}"));
        let Some(obj) = sel.as_object() else {
            return if seeded { Err(unsupported()) } else { Ok(pool.to_vec()) };
        };
        let st = obj.get("$type").and_then(Value::as_str).unwrap_or("");
        if seeded {
            // MaxNumber, SortConfig, etc. change sorting/truncation rules and stay rejected.
            let allowed = match st {
                "RPG.GameCore.AIComposeSelector" => ["SelectorList", "ComposeType"].as_slice(),
                "RPG.GameCore.AITaskTargetTypeSelector" => ["TargetType"].as_slice(),
                "RPG.GameCore.AIModifierNameSelector" => {
                    ["ModifierName", "ModifierCaster", "RandomWhenEquals"].as_slice()
                }
                "RPG.GameCore.AIMonsterIDSelector" => ["MonsterIDList"].as_slice(),
                "RPG.GameCore.AIMonsterRankSelector" => ["PropertyStrategy"].as_slice(),
                _ => return Err(unsupported()),
            };
            let required = allowed[0];
            if obj
                .keys()
                .any(|key| key != "$type" && key != "InverseResultFlag" && !allowed.contains(&key.as_str()))
                || obj.get("InverseResultFlag").is_some_and(|v| !v.is_boolean())
                || !obj.contains_key(required)
            {
                return Err(unsupported());
            }
        }
        let inv = obj
            .get("InverseResultFlag")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        Ok(match st {
            "RPG.GameCore.AIComposeSelector" => {
                let compose = obj
                    .get("ComposeType")
                    .and_then(Value::as_str)
                    .unwrap_or("ByAnd");
                if seeded
                    && obj.contains_key("ComposeType")
                    && !matches!(obj["ComposeType"].as_str(), Some("ByAnd" | "ByOr"))
                {
                    return Err(unsupported());
                }
                let list = obj.get("SelectorList").and_then(Value::as_array);
                if seeded && list.is_none_or(Vec::is_empty) {
                    return Err(unsupported());
                }
                let cur = if compose == "ByOr" {
                    let mut matched = FxHashSet::default();
                    for sub in list.into_iter().flatten() {
                        for cid in self.apply_ai_skill_selector(pool, sub, ai_ctx)? {
                            matched.insert(cid);
                        }
                    }
                    pool.iter()
                        .filter(|cid| matched.contains(cid.as_str()))
                        .cloned()
                        .collect()
                } else {
                    let mut cur = pool.to_vec();
                    for sub in list.into_iter().flatten() {
                        cur = self.apply_ai_skill_selector(&cur, sub, ai_ctx)?;
                    }
                    cur
                };
                if inv {
                    let cur_set: FxHashSet<String> = cur.into_iter().collect();
                    pool.iter()
                        .filter(|cid| !cur_set.contains(cid.as_str()))
                        .cloned()
                        .collect()
                } else {
                    cur
                }
            }
            "RPG.GameCore.AITaskTargetTypeSelector" => {
                let target = &sel["TargetType"];
                if seeded && (target["$type"] != "RPG.GameCore.TargetAlias"
                    || !matches!(target["Alias"].as_str(), Some("Caster" | "CasterSummonedMinions"
                        | "CasterSummoner" | "AllTeamMember" | "AllTeammate" | "AllEnemyIgnoreServant"))) {
                    return Err(unsupported());
                }
                let t_ids: FxHashSet<String> =
                    resolve_target_type(&self.world, obj.get("TargetType"), ai_ctx)
                        .into_iter()
                        .collect();
                pool.iter()
                    .filter(|cid| {
                        let has = t_ids.contains(cid.as_str());
                        if inv { !has } else { has }
                    })
                    .cloned()
                    .collect()
            }
            "RPG.GameCore.AIMonsterIDSelector" if seeded => {
                // 4.8 Soldier01_03_AI_Tutorial:160,221 selects two variants of template 1012010 separately.
                let Some(ids) = sel["MonsterIDList"].as_array() else { return Err(unsupported()) };
                if ids.is_empty() || ids.iter().any(|id| !matches!(id.as_i64(), Some(1..=2_147_483_647))) {
                    return Err(unsupported());
                }
                let mut matched = Vec::new();
                for name in pool {
                    let Some(entity) = self.world.get_entity(name).filter(|e| e.is_enemy && e.monster_id > 0) else {
                        return Err(unsupported());
                    };
                    if ids.iter().any(|id| *id == entity.monster_id) != inv {
                        matched.push(name.clone());
                    }
                }
                matched
            }
            "RPG.GameCore.AIModifierNameSelector" => {
                if seeded && obj.get("RandomWhenEquals").is_some_and(|v| !v.is_boolean()) {
                    return Err(unsupported());
                }
                let caster_filter = match obj.get("ModifierCaster") {
                    None => None,
                    Some(mc)
                        if mc.as_object().is_some_and(|o| o.len() == 2)
                            && mc["$type"] == "RPG.GameCore.TargetAlias"
                            && mc["Alias"] == "Caster" =>
                    {
                        Some(ai_ctx.caster_id.as_str())
                    }
                    Some(_) if seeded => return Err(unsupported()),
                    Some(_) => None,
                };
                let mname = obj
                    .get("ModifierName")
                    .and_then(|v| v.get("Value").and_then(Value::as_str).or_else(|| v.as_str()))
                    .unwrap_or("");
                if mname.is_empty() {
                    return if seeded { Err(unsupported()) } else { Ok(pool.to_vec()) };
                }
                pool.iter()
                    .filter(|cid| {
                        let has = self.world.modifier_engine.has_modifier(cid, mname, caster_filter);
                        if inv { !has } else { has }
                    })
                    .cloned()
                    .collect()
            }
            "RPG.GameCore.AIMonsterRankSelector" => {
                let strat = obj
                    .get("PropertyStrategy")
                    .and_then(Value::as_str)
                    .unwrap_or("Max");
                if seeded && (!matches!(sel["PropertyStrategy"].as_str(), Some("Min" | "Max"))
                    || pool.iter().any(|name| !self.world.get_entity(name).is_some_and(|e| matches!(
                        e.monster_rank.as_str(), "Minion" | "MinionLv2" | "Elite" | "LittleBoss" | "BigBoss" | "Boss")))) {
                    return Err(unsupported());
                }
                let rank_of = |cid: &str| -> i32 {
                    if let Some(e) = self.world.get_entity(cid) {
                        match e.monster_rank.as_str() {
                            "Minion" => 1,
                            "MinionLv2" => 2,
                            "Elite" => 3,
                            "LittleBoss" => 4,
                            "BigBoss" | "Boss" => 5,
                            "" => {
                                if e.is_boss {
                                    4
                                } else {
                                    2
                                }
                            }
                            _ => 0,
                        }
                    } else {
                        2
                    }
                };
                let ranks: Vec<(String, i32)> =
                    pool.iter().map(|cid| (cid.clone(), rank_of(cid))).collect();
                let target_rank = if strat == "Min" {
                    ranks.iter().map(|(_, r)| *r).min().unwrap_or(0)
                } else {
                    ranks.iter().map(|(_, r)| *r).max().unwrap_or(0)
                };
                ranks
                    .into_iter()
                    .filter(|(_, r)| if inv { *r != target_rank } else { *r == target_rank })
                    .map(|(cid, _)| cid)
                    .collect()
            }
            _ => pool.to_vec(),
        })
    }

    pub(crate) fn eval_ai_root_task(
        &mut self,
        actor_name: &str,
        node: &Value,
        skills_by_key: &FxHashMap<String, EnemySkillMeta>,
        ai_ctx: &mut ExecutionContext,
        out_skills: &mut Vec<String>,
        can_one_more: &mut bool,
        next_turn_one_more: &mut bool,
        ai_flag_out: &mut i32,
        selected_targets: &mut FxHashMap<String, Vec<String>>,
    ) -> Result<Option<Box<Selector>>, String> {
        if let Some(arr) = node.as_array() {
            for (i, item) in arr.iter().enumerate() {
                if let Some(mut pending) = self.eval_ai_root_task(
                    actor_name,
                    item,
                    skills_by_key,
                    ai_ctx,
                    out_skills,
                    can_one_more,
                    next_turn_one_more,
                    ai_flag_out,
                    selected_targets,
                )? {
                    pending.rest.extend_from_slice(&arr[i + 1..]);
                    return Ok(Some(pending));
                }
            }
            return Ok(None);
        }
        let Some(obj) = node.as_object() else {
            return Ok(None);
        };
        let nt = obj.get("$type").and_then(Value::as_str).unwrap_or("");
        match nt {
            "RPG.GameCore.UseSkill" => {
                if let Some(sk) = obj.get("SkillName").and_then(Value::as_str) {
                    if !sk.is_empty() {
                        out_skills.push(sk.to_string());
                    }
                }
            }
            "RPG.GameCore.SequenceConfig" => {
                if let Some(tl) = obj.get("TaskList") {
                    return self.eval_ai_root_task(
                        actor_name,
                        tl,
                        skills_by_key,
                        ai_ctx,
                        out_skills,
                        can_one_more,
                        next_turn_one_more,
                        ai_flag_out,
                        selected_targets,
                    );
                }
            }
            "RPG.GameCore.PredicateTaskList" => {
                let ok = match obj.get("Predicate") {
                    Some(pred) if self.strict.active && self.world.free_run_rng_seed.is_some()
                        && crate::vm::ir::pred_contains_random_chance(Some(pred)) =>
                    {
                        let mut tests = crate::vm::executor::PredicateCursor::new(pred);
                        let Some(passed) = tests.eval(&self.world, ai_ctx, true)? else {
                            return Ok(Some(Selector::predicate(tests, node)));
                        };
                        passed
                    }
                    Some(pred) => self.ai_predicate(ai_ctx, pred)?,
                    None => true,
                };
                let branch = if ok {
                    obj.get("SuccessTaskList")
                } else {
                    obj.get("FailedTaskList")
                };
                if let Some(b) = branch {
                    return self.eval_ai_root_task(
                        actor_name,
                        b,
                        skills_by_key,
                        ai_ctx,
                        out_skills,
                        can_one_more,
                        next_turn_one_more,
                        ai_flag_out,
                        selected_targets,
                    );
                }
            }
            "RPG.GameCore.Retarget" => {
                let cands = resolve_target_type(&self.world, obj.get("TargetType"), ai_ctx);
                let pred = obj.get("Predicate");
                let mut matched = false;
                for tid in cands {
                    if let Some(p) = pred {
                        let t_ctx = ai_ctx.clone_with_param(Some(tid));
                        if !self.ai_predicate(&t_ctx, p)? {
                            continue;
                        }
                    }
                    matched = true;
                    break;
                }
                let branch = if matched {
                    obj.get("TaskList")
                } else {
                    obj.get("FailedTaskList")
                };
                if let Some(b) = branch {
                    return self.eval_ai_root_task(
                        actor_name,
                        b,
                        skills_by_key,
                        ai_ctx,
                        out_skills,
                        can_one_more,
                        next_turn_one_more,
                        ai_flag_out,
                        selected_targets,
                    );
                }
            }
            "RPG.GameCore.AddModifier" | "RPG.GameCore.RemoveModifier" => {
                self.world.execute_task(node, ai_ctx)?;
                let mval = obj
                    .get("ModifierName")
                    .and_then(|v| v.get("Value").and_then(Value::as_str).or_else(|| v.as_str()))
                    .unwrap_or("");
                if mval == "OneMorePerTurn" {
                    if nt == "RPG.GameCore.RemoveModifier" {
                        *can_one_more = false;
                        *next_turn_one_more = false;
                    } else {
                        *next_turn_one_more = true;
                    }
                }
            }
            "RPG.GameCore.DefineDynamicValue"
            | "RPG.GameCore.SetDynamicValue"
            | "RPG.GameCore.SetDynamicValueByAddValue" => {
                self.world.execute_task(node, ai_ctx)?;
                let dk = obj
                    .get("DynamicKey")
                    .or_else(|| obj.get("Key"))
                    .and_then(|v| v.get("Value").and_then(Value::as_str).or_else(|| v.as_str()))
                    .unwrap_or("");
                if dk == "AIFlag" {
                    let h = dotnet_hash("AIFlag");
                    if let Some(&nf) = self
                        .world
                        .entity_dynamics
                        .get(&(actor_name.to_string(), h))
                    {
                        *ai_flag_out = nf.round() as i32;
                    }
                }
            }
            "RPG.GameCore.SelectAISkillTarget" => {
                let seeded = self.world.free_run_rng_seed.is_some();
                if seeded {
                    let skill = node["SkillName"].as_str().unwrap_or_default();
                    if skill.is_empty() || !skills_by_key.contains_key(skill) || !obj.contains_key("Selector") {
                        return Err(self.world.random_gap(ai_ctx, RandomKind::EnemyTarget,
                            &format!("missing skill or selector for {node}")));
                    }
                    self.world.sync_views_fast();
                }
                if let Some(sk_name) = obj.get("SkillName").and_then(Value::as_str) {
                    if !sk_name.is_empty() {
                        let is_friend = skills_by_key.get(sk_name).is_some_and(|m| {
                            m.skill_target_type.contains("Friend")
                                || m.target_type.contains("Friend")
                        });
                        let cands: Vec<String> = if is_friend && seeded {
                            self.selectable_enemy_team(ai_ctx)
                        } else if is_friend {
                            self.world
                                .entities
                                .iter()
                                .filter(|e| {
                                    e.is_enemy
                                        && !e.is_countdown
                                        && !e.is_unselectable
                                        && (e.current_hp > 0.0 || e.is_infinite_hp)
                                })
                                .map(|e| e.name.clone())
                                .collect()
                        } else {
                            self.living_allies_ordered()
                        };
                        let selector = &node["Selector"];
                        let filtered = if seeded && selector["$type"] == "RPG.GameCore.AIComplexSkillAISelector" {
                            let sk = skills_by_key.get(sk_name).ok_or_else(|| self.world.random_gap(
                                ai_ctx, RandomKind::EnemyTarget, &format!("missing skill {sk_name}")))?;
                            let mut pool = cands;
                            if sk.allow_enemy_servant == "Forbidden" {
                                pool.retain(|name| self.world.get_entity(name).is_some_and(|e| !e.is_memosprite));
                            }
                            let verified = sk.verified_hp_shield_ai
                                && sk.skill_target_type == "EnemySelect" && sk.allow_enemy_servant == "Forbidden"
                                && sk.trigger_key == sk_name && !sk.entry_ability.is_empty()
                                && selector == &serde_json::json!({"$type":"RPG.GameCore.AIComplexSkillAISelector",
                                    "UseSourceInSkillConfig":sk_name});
                            vec![self.world.select_complex_target(
                                &ExecutionContext::new(actor_name, &sk.entry_ability), sk_name,
                                "SelectAISkillTarget/AIComplexSkillAISelector",
                                sk.complex_skill_ai.as_ref().unwrap_or(&Value::Null), &pool, verified)?]
                        } else if let Some(sel) = obj.get("Selector") {
                            let mut ctx = ai_ctx.clone();
                            if let Some(skill) = skills_by_key.get(sk_name) {
                                ctx.ability_name.clone_from(&skill.entry_ability);
                            }
                            if seeded && !is_friend && self.shuffled_selector(sel) {
                                let Some(skill) = skills_by_key.get(sk_name).filter(|skill| {
                                    skill.skill_target_type == "EnemySelect"
                                        || (skill.skill_target_type.is_empty() && skill.target_type == "EnemySelect")
                                }) else {
                                    return Err(self.world.random_gap(&ctx, RandomKind::EnemyTarget,
                                        "unverified shuffled selector target type"));
                                };
                                if skill.entry_ability.is_empty() {
                                    return Err(self.world.random_gap(&ctx, RandomKind::EnemyTarget,
                                        "missing shuffled selector ability"));
                                }
                                return self.select_shuffled_target(sk_name, sel, cands, ctx, selected_targets);
                            }
                            let filtered = self.apply_ai_skill_selector(&cands, sel, &ctx)?;
                            if seeded && is_friend && filtered.len() != 1 && (filtered.is_empty()
                                || !skills_by_key.get(sk_name).is_some_and(|sk| sk.plain_friend_select))
                            {
                                let missing = if filtered.is_empty() {
                                    "empty eligible FriendSelect pool"
                                } else {
                                    "unverified FriendSelect target restrictions"
                                };
                                let candidates = self.world.target_candidates(&ctx, &filtered)?;
                                return Err(self.world.unresolved_ai_target(&ctx, sk_name,
                                    "SelectAISkillTarget/FriendSelect", node, candidates, missing));
                            }
                            filtered
                        } else {
                            cands
                        };
                        if seeded && filtered.is_empty() {
                            return Err(self.world.random_gap(ai_ctx, RandomKind::EnemyTarget,
                                &format!("unresolved SelectAISkillTarget {sk_name}: {selector}")));
                        }
                        if seeded && is_friend {
                            // 4.8 SelectAISkillTarget 0x18BDE6260..63FD appends unique IDs;
                            // no RNG or choice until the actual UseSkill boundary.
                            let pool = selected_targets.entry(sk_name.to_string()).or_default();
                            for name in filtered {
                                if !pool.contains(&name) {
                                    pool.push(name);
                                }
                            }
                        } else if !filtered.is_empty() {
                            selected_targets.insert(sk_name.to_string(), filtered);
                        }
                    }
                }
            }
            _ if self.world.free_run_rng_seed.is_some() => {
                return Err(self.world.random_gap(ai_ctx, RandomKind::EnemyTarget,
                    &format!("unsupported enemy AI task {nt}")));
            }
            _ => {}
        }
        Ok(None)
    }

    pub(crate) fn enemy_sub_action_pending(&self, actor_name: &str) -> bool {
        let Some(state) = self.enemy_ai_states.get(actor_name) else {
            return false;
        };
        let Some(cursor) = &state.cursor else {
            return false;
        };
        let w = &self.world;
        cursor.turn == w.current_turn_id
            && w.current_turn_entity.as_deref() == Some(actor_name)
            && w.get_entity(actor_name).is_some_and(|e| {
                e.monster_phase == state.phase
                    && e.death_state() == DeathState::Alive
                    && !e.removed_from_battle
                    && !e.is_action_bar_frozen()
                    && !e.is_broken
                    && !e.skip_current_turn
            })
            && !w.modifier_engine
                .has_behavior_flag(actor_name, "DisableAction", None)
            && self.has_living_side(false)
            && (!cursor.pending_skills.is_empty()
                || w.modifier_engine.has_modifier(actor_name, "OneMore", None)
                || (cursor.action_idx == 1
                    && cursor.can_one_more
                    && (!state.vm_manages_one_more
                        || w.modifier_engine.has_modifier(actor_name, "OneMorePerTurn", None))))
    }

    pub(crate) fn execute_enemy_ai_turn(&mut self, actor_name: &str) -> Result<(), String> {
        let Some(mut state) = self.enemy_ai_states.remove(actor_name) else {
            return Ok(());
        };
        let result = self.run_enemy_ai_turn(actor_name, &mut state);
        self.enemy_ai_states.insert(actor_name.to_string(), state);
        result
    }

    fn run_enemy_ai_turn(
        &mut self,
        actor_name: &str,
        state: &mut EnemyAIState,
    ) -> Result<(), String> {
        let turn_plan_idx: Option<usize> = {
            let now_av = self.world.current_av;
            let mut chosen: Option<usize> = None;
            for (idx, (p_av, p_enemy, _)) in self.enemy_target_plan.iter().enumerate() {
                if self.enemy_target_plan_used.contains(&idx) {
                    continue;
                }
                if (p_av - now_av).abs() < 1.0 && p_enemy == actor_name {
                    chosen = Some(idx);
                    break;
                }
            }
            if chosen.is_none() {
                for (idx, (p_av, p_enemy, _)) in self.enemy_target_plan.iter().enumerate() {
                    if self.enemy_target_plan_used.contains(&idx) {
                        continue;
                    }
                    if (p_av - now_av).abs() < 1.0 && p_enemy.is_empty() {
                        chosen = Some(idx);
                        break;
                    }
                }
            }
            if let Some(idx) = chosen {
                self.enemy_target_plan_used.insert(idx);
            }
            chosen
        };
        if !state.fast_action_provider_synced {
            state.fast_action_provider_synced = true;
            if (!self.enemy_windwalk_names.is_empty() || self.has_windwalk_events)
                && self.check_enemy_windwalk(actor_name)
            {
                self.grant_fast_action(actor_name, actor_name)?;
            }
        }
        if !self.enemy_attack_skip_plan.is_empty() {
            let has_dynamic_ai_flag = state.spec.decisions.iter().any(|d| {
                d.next_ai_flag.is_some()
                    || d.root_task
                        .get("TaskList")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter().any(|t| {
                                t.get("$type").and_then(Value::as_str)
                                    == Some("RPG.GameCore.SetDynamicValueByAddValue")
                            })
                        })
                        .unwrap_or(false)
            });
            let has_any_damage_skill = state
                .spec
                .skills_by_key
                .values()
                .any(|sk| !sk.is_passive && sk.has_damage);
            if has_any_damage_skill
                && !has_dynamic_ai_flag
                && self.should_skip_enemy_attack(actor_name, self.world.current_av)
            {
                state.turn_count += 1;
                if !self.enemy_windwalk_names.is_empty() || self.has_windwalk_events {
                    let alive_enemies: Vec<String> = self
                        .world
                        .entities
                        .iter()
                        .filter(|e| {
                            e.is_enemy
                                && e.current_hp > 0.0
                                && (e.name == actor_name
                                    || self.enemy_ai_states.contains_key(&e.name))
                        })
                        .map(|e| e.name.clone())
                        .collect();
                    for ally_name in alive_enemies {
                        if self.check_enemy_windwalk(&ally_name) {
                            self.grant_fast_action(&ally_name, actor_name)?;
                        }
                    }
                }
                let tpl_id = self
                    .world
                    .get_entity(actor_name)
                    .map(|e| e.monster_template_id)
                    .unwrap_or(0);
                let sup_skills: Vec<(String, i32)> = state
                    .spec
                    .skills_by_key
                    .iter()
                    .filter(|(_, sk)| !sk.is_passive && !sk.has_damage && !sk.trigger_key.is_empty())
                    .map(|(k, sk)| (k.clone(), sk.skill_id))
                    .collect();
                for (sk_key, sk_id) in sup_skills {
                    state
                        .skill_last_used_turn
                        .insert(sk_key.clone(), state.turn_count);
                    self.world.skill_usage_turn.insert(
                        (actor_name.to_string(), sk_key.clone()),
                        self.world.current_turn_id,
                    );
                    let gkey = if sk_id > 0 {
                        (sk_id, String::new())
                    } else {
                        (-tpl_id, sk_key)
                    };
                    self.world
                        .global_skill_usage_turn
                        .insert(gkey, self.world.current_turn_id);
                }
                return Ok(());
            }
        }
        let cur_phase = self
            .world
            .get_entity(actor_name)
            .map(|e| e.monster_phase.max(1))
            .unwrap_or(1);
        if state.phase != cur_phase {
            state.phase = cur_phase;
            state.ai_flag = 1;
        }
        let h_aiflag = dotnet_hash("AIFlag");
        if let Some(&vm_flag) = self
            .world
            .entity_dynamics
            .get(&(actor_name.to_string(), h_aiflag))
        {
            state.ai_flag = vm_flag.round() as i32;
        }
        let has_vm_om = self
            .world
            .modifier_engine
            .has_modifier(actor_name, "OneMorePerTurn", None);
        if has_vm_om
            || state.vm_manages_one_more
            || self
                .world
                .modifier_engine
                .one_more_per_turn_owners
                .contains(actor_name)
        {
            state.vm_manages_one_more = true;
            state.has_one_more = has_vm_om;
        }

        let cursor = state
            .cursor
            .take()
            .filter(|c| c.turn == self.world.current_turn_id)
            .unwrap_or(EnemyTurnCursor {
                turn: self.world.current_turn_id,
                action_idx: 0,
                sub_idx: 0,
                pending_skills: Vec::new(),
                can_one_more: state.has_one_more,
                next_turn_one_more: state.has_one_more,
            });

        self.run_enemy_actions(actor_name, state, cursor, turn_plan_idx)
    }

    fn run_enemy_actions(
        &mut self,
        actor_name: &str,
        state: &mut EnemyAIState,
        mut cursor: EnemyTurnCursor,
        turn_plan_idx: Option<usize>,
    ) -> Result<(), String> {
        let h_aiflag = dotnet_hash("AIFlag");
        loop {
            let alive = self
                .world
                .get_entity(actor_name)
                .is_some_and(|e| e.current_hp > 0.0 || e.is_infinite_hp);
            if !alive {
                break;
            }
            if cursor.pending_skills.is_empty() {
                if cursor.action_idx >= 8 {
                    break;
                }
                let has_rt_om = self
                    .world
                    .modifier_engine
                    .has_modifier(actor_name, "OneMore", None);
                if cursor.action_idx == 1 && !cursor.can_one_more && !has_rt_om {
                    break;
                }
                if cursor.action_idx >= 2 && !has_rt_om {
                    break;
                }
                cursor.action_idx += 1;
                if cursor.action_idx >= 2 && has_rt_om {
                    let uids = self
                        .world
                        .modifier_engine
                        .get_owner_modifier_uids(actor_name, Some("OneMore"));
                    let mut decremented = false;
                    if cursor.action_idx == 2 {
                        if let Some(&uid) = uids.first() {
                            if let Some(m) = self.world.modifier_engine.get_modifier_mut(uid) {
                                if let Some(lt) = m.life_time {
                                    if lt >= 2.0 {
                                        m.life_time = Some(lt - 1.0);
                                        decremented = true;
                                    }
                                }
                            }
                        }
                    }
                    if !decremented {
                        let bundle = self.world.bundle.clone();
                        for uid in uids {
                            self.world.modifier_engine.destroy_modifier(&bundle, uid);
                        }
                    }
                }

                if let Some(&vm_flag2) = self
                    .world
                    .entity_dynamics
                    .get(&(actor_name.to_string(), h_aiflag))
                {
                    state.ai_flag = vm_flag2.round() as i32;
                } else {
                    self.world
                        .entity_dynamics
                        .insert((actor_name.to_string(), h_aiflag), state.ai_flag as f64);
                }
                let prev_ai_flag = state.ai_flag;
                state.turn_count += 1;

                self.world.sync_views();
                let eval_ctx = ExecutionContext::new(actor_name.to_string(), "");
                let mut matched_idx: Option<usize> = None;
                let mut best_score = -1.0_f64;
                for (idx, dec) in state.spec.decisions.iter().enumerate() {
                    if !dec.matches_phase(state.phase) {
                        continue;
                    }
                    if let Some(fc) = dec.ai_flag_condition {
                        if fc != state.ai_flag {
                            continue;
                        }
                    }
                    if !state.passes_usability(dec) {
                        continue;
                    }
                    if !dec.condition_predicates.is_empty() {
                        let mut ok = true;
                        for pred in &dec.condition_predicates {
                            if !self.ai_predicate(&eval_ctx, pred)? {
                                ok = false;
                                break;
                            }
                        }
                        if !ok {
                            continue;
                        }
                    } else if dec.ai_flag_condition.is_none() && dec.usability_axes.is_empty()
                        && (self.world.free_run_rng_seed.is_none() || state.spec.decisions.len() != 1)
                    {
                        continue;
                    }
                    if dec.success_score > best_score {
                        best_score = dec.success_score;
                        matched_idx = Some(idx);
                    }
                }
                if matched_idx.is_none() && self.world.free_run_rng_seed.is_some() {
                    return Err(self.world.random_gap(&eval_ctx, RandomKind::EnemyTarget, &format!(
                        "no eligible enemy AI decision: phase={} AIFlag={} turn={}",
                        state.phase, state.ai_flag, state.turn_count)));
                }
                if matched_idx.is_none() {
                    for (idx, dec) in state.spec.decisions.iter().enumerate() {
                        if dec.matches_phase(state.phase)
                            && dec.ai_flag_condition == Some(state.ai_flag)
                            && state.passes_usability(dec)
                        {
                            matched_idx = Some(idx);
                            break;
                        }
                    }
                }
                if matched_idx.is_none() {
                    for (idx, dec) in state.spec.decisions.iter().enumerate() {
                        if dec.matches_phase(state.phase)
                            && dec.ai_flag_condition == Some(state.ai_flag)
                        {
                            matched_idx = Some(idx);
                            break;
                        }
                    }
                }
                if matched_idx.is_none() {
                    for (idx, dec) in state.spec.decisions.iter().enumerate() {
                        if dec.matches_phase(state.phase) && state.passes_usability(dec) {
                            matched_idx = Some(idx);
                            break;
                        }
                    }
                }
                if matched_idx.is_none() {
                    for (idx, dec) in state.spec.decisions.iter().enumerate() {
                        if dec.matches_phase(state.phase) {
                            matched_idx = Some(idx);
                            break;
                        }
                    }
                }
                let Some(d_idx) = matched_idx else {
                    break;
                };
                let dec = state.spec.decisions[d_idx].clone();
                if let Some(nf) = dec.next_ai_flag {
                    state.ai_flag = nf;
                }
                for sk_nm in &dec.use_skills {
                    state
                        .skill_last_used_turn
                        .insert(sk_nm.clone(), state.turn_count);
                }
                let mut chosen_keys: Vec<String> = dec.use_skills.clone();
                if chosen_keys.is_empty() && !state.spec.override_ai_skill_sequence.is_empty() {
                    let seq = &state.spec.override_ai_skill_sequence;
                    let sid = seq[(state.turn_count.max(1) as usize - 1) % seq.len()];
                    if let Some((k, _)) = state
                        .spec
                        .skills_by_key
                        .iter()
                        .find(|(_, v)| v.skill_id == sid)
                    {
                        chosen_keys.push(k.clone());
                    }
                }
                if !dec.root_task.is_null() {
                    let root_type = dec
                        .root_task
                        .get("$type")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let root_tasks_val = if !root_type.is_empty()
                        && root_type != "RPG.GameCore.SequenceConfig"
                    {
                        Value::Array(vec![dec.root_task.clone()])
                    } else {
                        dec.root_task
                            .get("TaskList")
                            .cloned()
                            .unwrap_or(Value::Array(Vec::new()))
                    };
                    let has_dynamic_root = root_tasks_val
                        .as_array()
                        .map(|arr| {
                            arr.iter().any(|t| {
                                matches!(
                                    t.get("$type").and_then(Value::as_str),
                                    Some(
                                        "RPG.GameCore.PredicateTaskList"
                                            | "RPG.GameCore.Retarget"
                                            | "RPG.GameCore.SetDynamicValueByAddValue"
                                            | "RPG.GameCore.SequenceConfig"
                                    )
                                )
                            })
                        })
                        .unwrap_or(false);
                    let mut ai_ctx = ExecutionContext::new(actor_name.to_string(), "");
                    ai_ctx.ability_target_ids = vec![actor_name.to_string()];
                    ai_ctx.modifier_owner_id = Some(actor_name.to_string());
                    if has_dynamic_root {
                        state.ai_flag = prev_ai_flag;
                    }
                    self.world.entity_dynamics.insert(
                        (actor_name.to_string(), h_aiflag), state.ai_flag as f64,
                    );
                    let mut keys = if has_dynamic_root { Vec::new() } else { std::mem::take(&mut chosen_keys) };
                    if let Some(pending) = self.run_decision_tasks(
                        actor_name, state, &mut cursor, &mut ai_ctx, &root_tasks_val,
                        has_dynamic_root, &mut keys,
                    )? {
                        cursor.pending_skills = keys;
                        self.pause_selector(actor_name, cursor, pending, ai_ctx, has_dynamic_root, dec.decision_name);
                        return Ok(());
                    }
                    if !has_dynamic_root || !keys.is_empty() || self.world.free_run_rng_seed.is_some() {
                        chosen_keys = keys;
                    }
                }
                if chosen_keys.is_empty() {
                    if self.world.free_run_rng_seed.is_some() {
                        return Err(self.world.random_gap(&eval_ctx, RandomKind::EnemyTarget,
                            &format!("no selected skill for enemy AI decision {:?}", dec.decision_name)));
                    }
                    break;
                }
                cursor.pending_skills.extend(chosen_keys);
            }
            if cursor.pending_skills.is_empty() {
                break;
            }
            let sk_key = cursor.pending_skills.remove(0);
            let Some(sk_meta) = state.spec.skills_by_key.get(&sk_key).cloned() else {
                if self.world.free_run_rng_seed.is_some() {
                    return Err(self.world.random_gap(&ExecutionContext::new(actor_name, ""),
                        RandomKind::EnemyTarget, &format!("missing enemy AI skill {sk_key}")));
                }
                continue;
            };
            if sk_meta.is_passive {
                continue;
            }
            cursor.sub_idx += 1;
            self.action_seq += 1;
            self.av_batch_seq += 1;
            self.world.pending_turn_reset_distance = Some(10000.0 * sk_meta.delay_ratio);
            let ai_picked = state
                .ai_selected_targets
                .remove(&sk_key)
                .unwrap_or_default();
            let idx = cursor.sub_idx.saturating_sub(1);
            let targets = if self.strict.active {
                self.pick_enemy_skill_targets(
                    actor_name,
                    &sk_meta,
                    &ai_picked,
                    idx,
                    turn_plan_idx,
                    true,
                )?
            } else {
                Some(self.resolve_enemy_skill_targets(
                    actor_name,
                    &sk_meta,
                    &ai_picked,
                    idx,
                    turn_plan_idx,
                )?)
            };
            let Some(targets) = targets else {
                self.strict.enemy_target = Some(Box::new(EnemyTargetTail {
                    actor: actor_name.into(),
                    cursor,
                    draw: EnemyDraw::UseSkill(sk_key, sk_meta),
                }));
                return Ok(());
            };
            let Some(next) = self.start_enemy_skill(
                actor_name,
                sk_key,
                sk_meta,
                targets,
                cursor,
                turn_plan_idx,
            )?
            else {
                return Ok(());
            };
            cursor = next;
            let more = self.after_enemy_skill(actor_name, state, &mut cursor)?;
            if self.strict.active {
                return self.finish_enemy_step(actor_name, state, cursor, more);
            }
            self.drain_scheduler()?;
            if self.auto_ult {
                self.enqueue_ready_ultimates();
            }
            if self.replay_plan.is_some() {
                self.replay_on_sub_action_end(actor_name, more)?;
            }
            self.drain_scheduler()?;
            if cursor.sub_idx >= 32 {
                break;
            }
        }
        self.end_enemy_turn(actor_name, state, cursor.next_turn_one_more)
    }

    fn start_enemy_skill(
        &mut self,
        actor_name: &str,
        sk_key: String,
        sk_meta: EnemySkillMeta,
        targets: Vec<String>,
        cursor: EnemyTurnCursor,
        turn_plan_idx: Option<usize>,
    ) -> Result<Option<EnemyTurnCursor>, String> {
        self.world.skill_usage_turn.insert(
            (actor_name.to_string(), sk_key.clone()),
            self.world.current_turn_id,
        );
        let tpl_id = self
            .world
            .get_entity(actor_name)
            .map(|e| e.monster_template_id)
            .unwrap_or(0);
        let gkey = if sk_meta.skill_id > 0 {
            (sk_meta.skill_id, String::new())
        } else {
            (-tpl_id, sk_key.clone())
        };
        self.world
            .global_skill_usage_turn
            .insert(gkey, self.world.current_turn_id);
        self.world
            .skill_meta_for_cooldown
            .entry((actor_name.to_string(), sk_key.clone()))
            .or_insert((sk_meta.skill_id, tpl_id));
        let dmg_before = self.world.damage_log.len();
        if self.world.track_action_tags {
            self.world.action_template_tags.clear();
        }
        let tail = EnemySkillTail {
            cursor,
            dmg_before,
            prev_sp_hit_base: self.world.current_enemy_sp_hit_base,
        };
        self.world.current_enemy_sp_hit_base = sk_meta.sp_hit_base;
        let frame_res = if self.strict.active {
            self.execute_skill_frame_with_ctx(
                actor_name,
                &sk_meta.entry_ability,
                &sk_key,
                targets,
                "Skill",
                "Skill",
                false,
                None,
                None,
                true,
            )
        } else {
            let prev_enemy_has_damage = self.world.oracle.current_enemy_skill_has_damage;
            let prev_enemy_plan_idx = self.world.oracle.current_enemy_plan_idx;
            self.world.oracle.current_enemy_skill_has_damage = sk_meta.has_damage;
            self.world.oracle.current_enemy_sub_idx = tail.cursor.sub_idx.saturating_sub(1);
            self.world.oracle.current_enemy_plan_idx = turn_plan_idx;
            let result = self.execute_skill_frame(
                actor_name,
                &sk_meta.entry_ability,
                &sk_key,
                targets,
                "Skill",
                "Skill",
                false,
            );
            self.world.oracle.current_enemy_skill_has_damage = prev_enemy_has_damage;
            self.world.oracle.current_enemy_plan_idx = prev_enemy_plan_idx;
            result.map(|_| None)
        };
        if let Ok(Some((ability, frame))) = frame_res {
            self.suspend_enemy(ability, frame, tail);
            return Ok(None);
        }
        self.finish_enemy_skill(
            actor_name,
            sk_meta.entry_ability,
            tail,
            frame_res.map(|_| ()),
        )
        .map(Some)
    }

    fn finish_enemy_skill(
        &mut self,
        actor: &str,
        ability: String,
        tail: EnemySkillTail,
        result: Result<(), String>,
    ) -> Result<EnemyTurnCursor, String> {
        self.world.current_enemy_sp_hit_base = tail.prev_sp_hit_base;
        result?;
        self.log_scheduled_action(actor.into(), ability, "EnemySkill".into(), tail.dmg_before);
        Ok(tail.cursor)
    }

    pub(crate) fn resume_enemy_target(
        &mut self,
        tail: EnemyTargetTail,
        targets: Vec<String>,
    ) -> Result<(), String> {
        let EnemyTargetTail { actor, cursor, draw } = tail;
        let EnemyDraw::UseSkill(key, skill) = draw else {
            return Err("expected a suspended UseSkill target".into());
        };
        if let Some(cursor) = self.start_enemy_skill(&actor, key, skill, targets, cursor, None)? {
            self.resume_enemy_step(&actor, cursor)?;
        }
        Ok(())
    }

    pub(super) fn resume_enemy_skill(
        &mut self,
        actor: &str,
        ability: String,
        tail: EnemySkillTail,
        result: Result<(), String>,
    ) -> Result<(), String> {
        let cursor = self.finish_enemy_skill(actor, ability, tail, result)?;
        self.resume_enemy_step(actor, cursor)
    }

    fn resume_enemy_step(
        &mut self,
        actor: &str,
        mut cursor: EnemyTurnCursor,
    ) -> Result<(), String> {
        let mut state = self
            .enemy_ai_states
            .remove(actor)
            .ok_or_else(|| format!("missing suspended AI for {actor}"))?;
        let result = self
            .after_enemy_skill(actor, &mut state, &mut cursor)
            .and_then(|more| self.finish_enemy_step(actor, &mut state, cursor, more));
        self.enemy_ai_states.insert(actor.into(), state);
        result?;
        if !self.enemy_sub_action_pending(actor) {
            self.complete_primary_action(actor)?;
        }
        Ok(())
    }

    fn after_enemy_skill(
        &mut self,
        actor_name: &str,
        state: &mut EnemyAIState,
        cursor: &mut EnemyTurnCursor,
    ) -> Result<bool, String> {
        if state.vm_manages_one_more
            || self
                .world
                .modifier_engine
                .one_more_per_turn_owners
                .contains(actor_name)
        {
            state.vm_manages_one_more = true;
            if !self
                .world
                .modifier_engine
                .has_modifier(actor_name, "OneMorePerTurn", None)
            {
                cursor.can_one_more = false;
                cursor.next_turn_one_more = false;
            } else {
                cursor.next_turn_one_more = true;
            }
        }
        let has_rt_om_next = self
            .world
            .modifier_engine
            .has_modifier(actor_name, "OneMore", None);
        let has_next_sub_action = !cursor.pending_skills.is_empty()
            || (cursor.action_idx == 1 && (cursor.can_one_more || has_rt_om_next))
            || (cursor.action_idx >= 2 && cursor.action_idx < 8 && has_rt_om_next);
        if has_next_sub_action || (!self.strict.active && self.world.scheduler.has_pending()) {
            let mut sub_ctx = ExecutionContext::new(actor_name.to_string(), "");
            sub_ctx.param_entity_id = Some(actor_name.to_string());
            self.world
                .dispatch_event("OnListenBeforeTurnPhase1End", None, &mut sub_ctx)?;
        }
        Ok(has_next_sub_action)
    }

    fn finish_enemy_step(
        &mut self,
        actor: &str,
        state: &mut EnemyAIState,
        cursor: EnemyTurnCursor,
        more: bool,
    ) -> Result<(), String> {
        if !more {
            return self.end_enemy_turn(actor, state, cursor.next_turn_one_more);
        }
        if cursor.sub_idx >= 32 {
            return Err(format!(
                "{actor}: enemy sub-action limit reached on turn {}",
                cursor.turn
            ));
        }
        state.cursor = Some(cursor);
        Ok(())
    }

    fn end_enemy_turn(
        &mut self,
        actor_name: &str,
        state: &mut EnemyAIState,
        next_turn_one_more: bool,
    ) -> Result<(), String> {
        if state.vm_manages_one_more
            || self
                .world
                .modifier_engine
                .one_more_per_turn_owners
                .contains(actor_name)
        {
            state.vm_manages_one_more = true;
            state.has_one_more = self
                .world
                .modifier_engine
                .has_modifier(actor_name, "OneMorePerTurn", None);
        } else {
            state.has_one_more = next_turn_one_more;
        }
        if self
            .world
            .modifier_engine
            .has_modifier(actor_name, "MCommon_FastAction", None)
        {
            let uids = self
                .world
                .modifier_engine
                .get_owner_modifier_uids(actor_name, Some("MCommon_FastAction"));
            let bundle = self.world.bundle.clone();
            for uid in uids {
                self.world.modifier_engine.destroy_modifier(&bundle, uid);
            }
            self.world.pending_turn_reset_distance = Some(0.0);
        }
        Ok(())
    }

}
