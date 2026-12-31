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
    pub target_filter: Option<Value>,
    #[serde(default)]
    pub avoid_self: bool,
    #[serde(default, with = "crate::vm::checkpoint_option")]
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

impl EnemySkillMeta {
    fn target_kind(&self) -> &str {
        if self.skill_target_type.is_empty() { &self.target_type } else { &self.skill_target_type }
    }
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
    UseSkill(String, EnemySkillMeta, Option<Vec<String>>),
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
    pub ai_selected_targets: Vec<String>,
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
            ai_selected_targets: Vec::new(),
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
    fork.ai_selected_targets.push("Ally".into());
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

    // SelectAISkillTarget and the empty-list UseSkill fallback start with the
    // same lockable entities, in runtime creation order (not owner slot order).
    fn ai_candidates(&self, sk: &EnemySkillMeta, ctx: &ExecutionContext, friend: bool) -> Result<Vec<String>, String> {
        let mut pool = if friend { self.selectable_enemy_team(ctx) } else { self.living_allies_ordered() };
        pool.retain(|name| self.world.get_entity(name).is_some_and(|e| {
            e.death_state() == DeathState::Alive && !e.not_in_formation
                && !(sk.avoid_self && name == &ctx.caster_id)
                && !(sk.allow_enemy_servant == "Forbidden" && e.is_memosprite)
                && (friend || !self.world.modifier_engine.has_behavior_flag(name, "Stealth", None))
        }));
        pool.sort_by_key(|name| self.world.get_entity(name).unwrap().spawn_seq);
        if let Some(filter) = &sk.target_filter {
            let mut filter_ctx = ctx.clone();
            filter_ctx.ability_target_ids = vec![ctx.caster_id.clone()];
            let ids = self.probe_targets(filter, &filter_ctx, false).ok_or_else(||
                self.world.random_gap(ctx, RandomKind::EnemyTarget, "stochastic AI TargetFilter"))?;
            pool.retain(|id| ids.contains(id));
        }
        if sk.target_kind() == "EnemySelect" {
            if let Some(lock) = self.restricted_target(&ctx.caster_id, "EnemySelect", false, |id| pool.contains(id))? {
                pool.retain(|id| id == &lock);
            }
        }
        Ok(pool)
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
        if self.world.free_run_rng_seed.is_none() {
            return Ok(Some(self.resolve_legacy_skill_targets(
                actor_name, sk, ai_picked, sub_idx, plan_idx, self.living_allies_ordered(),
            )));
        }
        let ctx = ExecutionContext::new(actor_name, &sk.entry_ability);
        let gap = |detail: &str| self.world.random_gap(&ctx, RandomKind::EnemyTarget, detail);
        if !self.enemy_target_plan.is_empty() || self.replay_plan.is_some() {
            return Err(gap("seeded enemy selection cannot use replay plans"));
        }
        if self.world.in_charm_action || self.world.charm_target_override.is_some()
            || self.world.charm_active_target.is_some() || self.world.pending_charm_skill.is_some()
            || self.world.modifier_engine.has_behavior_flag(actor_name, "Charm", None)
        {
            return Err(gap("unresolved enemy Charm target override"));
        }
        let ty = sk.target_kind();
        let friend = match ty {
            "Self" | "Caster" if ai_picked.is_empty() => return Ok(Some(vec![actor_name.into()])),
            "AllEnemy" | "EnemySelect" => false,
            "AllTeamMember" | "FriendSelect" => true,
            _ => return Err(gap(&format!("unknown enemy targeting rule {ty:?} for {}", sk.trigger_key))),
        };
        self.world.sync_views_fast();
        let pool = self.ai_candidates(sk, &ctx, friend)?;
        if ai_picked.iter().any(|id| !pool.contains(id)) {
            return Err(self.world.random_gap(
                &ctx,
                RandomKind::EnemyTarget,
                &format!(
                    "empty or stale {ty} for {}: {pool:?}, AI selected {ai_picked:?}",
                    sk.trigger_key
                ),
            ));
        }
        if pool.is_empty() {
            if ty == "EnemySelect"
                && sk.target_type != "Caster"
                && sk.target_filter.is_none()
                && sk.complex_skill_ai.is_none()
            {
                return Ok(Some(Vec::new()));
            }
            return Err(self.world.random_gap(
                &ctx,
                RandomKind::EnemyTarget,
                &format!(
                    "empty or stale {ty} for {}: {pool:?}, AI selected {ai_picked:?}",
                    sk.trigger_key
                ),
            ));
        }
        // 4.8 UseSkill 0x18c0b85a3: a preselection is an ordered list of
        // slots, not an aggro filter. Next(0, count) also consumes a singleton.
        let index = if !ai_picked.is_empty() {
            self.world.pick_uniform_index(&ctx, RandomKind::EnemyTarget, ai_picked.iter().cloned(), can_suspend)?
        } else if friend {
            if ty == "FriendSelect" && !sk.plain_friend_select
                && !(sk.friend_select_caster && sk.target_type == "Caster" && pool == [actor_name])
            {
                return Err(self.world.random_gap(&ctx, RandomKind::EnemyTarget,
                    &format!("unresolved FriendSelect for {}: {pool:?}", sk.trigger_key)));
            }
            self.world.pick_uniform_index(&ctx, RandomKind::EnemyTarget, pool.iter().cloned(), can_suspend)?
        } else if let Some(config) = &sk.complex_skill_ai {
            let name = self.world.select_complex_target(&ctx, &sk.trigger_key, "ComplexSkillAI",
                config, &pool, false)?;
            Some(pool.iter().position(|id| id == &name).ok_or("invalid ComplexSkillAI target")?)
        } else {
            let weights = pool.iter().map(|id| {
                let weight = self.world.calculate_entity_stat_ref(id, crate::status::StatType::Aggro, false, None);
                (id.clone(), weight)
            }).collect();
            self.world.draw_weighted(&ctx, RandomKind::EnemyTarget, weights, can_suspend)?
        };
        // A group skill rolls a lock target too, but hits the entire original team.
        if matches!(ty, "AllEnemy" | "AllTeamMember") {
            return Ok(index.map(|_| pool));
        }
        let slots = if ai_picked.is_empty() { pool.as_slice() } else { ai_picked };
        Ok(index.map(|i| vec![slots[i].clone()]))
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
            // Sorting is distinct from filtering and requires an implemented strategy.
            let allowed = match st {
                "RPG.GameCore.AIComposeSelector" => ["SelectorList", "ComposeType"].as_slice(),
                "RPG.GameCore.AITaskTargetTypeSelector" => ["TargetType"].as_slice(),
                "RPG.GameCore.AIModifierNameSelector" => [
                    "ModifierName",
                    "ModifierCaster",
                    "RandomWhenEquals",
                    "MaxNumber",
                    "SortConfig",
                ]
                .as_slice(),
                "RPG.GameCore.AIPropertySelector" => ["Property", "PropertyStrategy"].as_slice(),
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
                if seeded && obj.contains_key("InverseResultFlag") {
                    return Err(unsupported());
                }
                if compose == "ByOr" {
                    let mut first = Vec::new();
                    for sub in list.into_iter().flatten() {
                        first = self.apply_ai_skill_selector(pool, sub, ai_ctx)?;
                        if !first.is_empty() { break; }
                    }
                    first
                } else {
                    let mut cur = pool.to_vec();
                    for sub in list.into_iter().flatten() {
                        cur = self.apply_ai_skill_selector(&cur, sub, ai_ctx)?;
                    }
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
                // Sorting runs separately because equal-value groups may suspend.
                if seeded && !sel["SortConfig"].is_null() { return Err(unsupported()); }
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
                pool.iter().filter(|cid| {
                    self.world.modifier_engine.has_modifier(cid, mname, caster_filter) != inv
                }).cloned().collect()
            }
            "RPG.GameCore.AIPropertySelector" => {
                let prop = obj.get("Property").and_then(Value::as_str);
                let strat = obj.get("PropertyStrategy").and_then(Value::as_str);
                if prop != Some("CurrentHP") || !matches!(strat, Some("MaxRatio" | "MinRatio")) {
                    return if seeded { Err(unsupported()) } else { Ok(pool.to_vec()) };
                }
                let mut ratios: Vec<(String, f64)> = Vec::with_capacity(pool.len());
                for cid in pool {
                    let Some(e) = self.world.get_entity(cid) else {
                        return if seeded { Err(unsupported()) } else { Ok(pool.to_vec()) };
                    };
                    let max_hp = self.world.calculate_entity_stat_ref(
                        cid,
                        crate::status::StatType::MaxHpPercent,
                        false,
                        None,
                    );
                    if !e.current_hp.is_finite() || !max_hp.is_finite() || max_hp <= 0.0 {
                        return if seeded { Err(unsupported()) } else { Ok(pool.to_vec()) };
                    }
                    // Native FixPoint compares the rounded Q32 ratios, not a tolerance band.
                    const Q32: f64 = (1u64 << 32) as f64;
                    ratios.push((cid.clone(), (e.current_hp / max_hp * Q32).round()));
                }
                let Some(target_ratio) = (if strat == Some("MinRatio") {
                    ratios.iter().map(|(_, r)| *r).min_by(f64::total_cmp)
                } else {
                    ratios.iter().map(|(_, r)| *r).max_by(f64::total_cmp)
                }) else {
                    return Ok(Vec::new());
                };
                ratios
                    .into_iter()
                    .filter(|(_, r)| {
                        (*r == target_ratio) != inv
                    })
                    .map(|(cid, _)| cid)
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
        selected_targets: &mut Vec<String>,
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
            | "RPG.GameCore.SetDynamicValueByAddValue"
            | "RPG.GameCore.SetDynamicValueByCopying" => {
                let h_aiflag = dotnet_hash("AIFlag");
                if self.world.execute_dynamic_value_task(node, ai_ctx)? == Some(h_aiflag) {
                    if let Some(&nf) = self
                        .world
                        .entity_dynamics
                        .get(&(actor_name.to_string(), h_aiflag))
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
                        let sk = skills_by_key.get(sk_name);
                        let is_friend = sk.is_some_and(|sk| matches!(sk.target_kind(), "FriendSelect" | "AllTeamMember"));
                        let cands = if seeded {
                            let sk = sk.unwrap(); // checked above
                            self.ai_candidates(sk, &ExecutionContext::new(actor_name, &sk.entry_ability), is_friend)?
                        } else if is_friend {
                            self.world.entities.iter().filter(|e| e.is_enemy && !e.is_countdown && !e.is_unselectable
                                && (e.current_hp > 0.0 || e.is_infinite_hp)).map(|e| e.name.clone()).collect()
                        } else {
                            self.living_allies_ordered()
                        };
                        let selector = &node["Selector"];
                        let filtered = if seeded && selector["$type"] == "RPG.GameCore.AIComplexSkillAISelector" {
                            let sk = skills_by_key.get(sk_name).ok_or_else(|| self.world.random_gap(
                                ai_ctx, RandomKind::EnemyTarget, &format!("missing skill {sk_name}")))?;
                            let verified = sk.verified_hp_shield_ai
                                && sk.skill_target_type == "EnemySelect" && sk.allow_enemy_servant == "Forbidden"
                                && sk.trigger_key == sk_name && !sk.entry_ability.is_empty()
                                && selector == &serde_json::json!({"$type":"RPG.GameCore.AIComplexSkillAISelector",
                                    "UseSourceInSkillConfig":sk_name});
                            vec![self.world.select_complex_target(
                                &ExecutionContext::new(actor_name, &sk.entry_ability), sk_name,
                                "SelectAISkillTarget/AIComplexSkillAISelector",
                                sk.complex_skill_ai.as_ref().unwrap_or(&Value::Null), &cands, verified)?]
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
                                return self.select_shuffled_target(sel, cands, ctx, selected_targets);
                            }
                            if seeded && sel["$type"] == "RPG.GameCore.AIModifierNameSelector" && !sel["SortConfig"].is_null() {
                                return self.select_sorted_modifier(cands, sel, ctx, selected_targets);
                            }
                            self.apply_ai_skill_selector(&cands, sel, &ctx)?
                        } else {
                            cands
                        };
                        selector::append_unique(selected_targets, filtered);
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
                                matches!(
                                    t.get("$type").and_then(Value::as_str),
                                    Some(
                                        "RPG.GameCore.SetDynamicValueByAddValue"
                                            | "RPG.GameCore.SetDynamicValueByCopying"
                                    )
                                )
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
            if !alive || !self.has_living_side(false) {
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
                state.ai_selected_targets.clear();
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
                                            | "RPG.GameCore.SetDynamicValueByCopying"
                                            | "RPG.GameCore.SequenceConfig"
                                    )
                                )
                            })
                        })
                        .unwrap_or(false);
                    let mut ai_ctx = ExecutionContext::new(actor_name.to_string(), "");
                    ai_ctx.ability_target_ids = vec![actor_name.to_string()];
                    ai_ctx.modifier_owner_id = Some(actor_name.to_string());
                    let has_root_aiflag_write = root_tasks_val.as_array().is_some_and(|arr| {
                        arr.iter().any(|t| {
                            matches!(
                                t.get("$type").and_then(Value::as_str),
                                Some(
                                    "RPG.GameCore.DefineDynamicValue"
                                        | "RPG.GameCore.SetDynamicValue"
                                )
                            ) && t.as_object().and_then(|map| {
                                crate::vm::executor::BattleWorld::dynamic_task_write_key_hash(
                                    map, &ai_ctx,
                                )
                            }) == Some(h_aiflag)
                        })
                    });
                    if has_dynamic_root || has_root_aiflag_write {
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
                } else if let Some(nf) = dec.next_ai_flag {
                    self.world
                        .entity_dynamics
                        .insert((actor_name.to_string(), h_aiflag), nf as f64);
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
            let prev_reset = self.world.pending_turn_reset_distance;
            self.world.pending_turn_reset_distance = Some(10000.0 * sk_meta.delay_ratio);
            let ai_picked = std::mem::take(&mut state.ai_selected_targets);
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
                let group = match sk_meta.target_kind() {
                    "AllEnemy" | "AllTeamMember" => Some(self.ai_candidates(&sk_meta,
                        &ExecutionContext::new(actor_name, &sk_meta.entry_ability), sk_meta.target_kind() == "AllTeamMember")?),
                    _ => None,
                };
                self.strict.enemy_target = Some(Box::new(EnemyTargetTail {
                    actor: actor_name.into(),
                    cursor,
                    draw: EnemyDraw::UseSkill(sk_key, sk_meta, group),
                }));
                return Ok(());
            };
            if targets.is_empty() {
                self.action_seq -= 1;
                self.av_batch_seq -= 1;
                self.world.pending_turn_reset_distance = prev_reset;
                let more = self.after_enemy_skill(actor_name, state, &mut cursor)?;
                if self.strict.active {
                    return self.finish_enemy_step(actor_name, state, cursor, more);
                }
                self.drain_scheduler()?;
                if self.auto_ult {
                    self.enqueue_ready_ultimates();
                }
                self.drain_scheduler()?;
                if cursor.sub_idx >= 32 {
                    break;
                }
                continue;
            }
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
        let EnemyDraw::UseSkill(key, skill, group) = draw else {
            return Err("expected a suspended UseSkill target".into());
        };
        if let Some(cursor) = self.start_enemy_skill(&actor, key, skill, group.unwrap_or(targets), cursor, None)? {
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

#[cfg(test)]
mod enemy_ai_tests {
    use super::*;
    use crate::entity::EntityId;
    use serde_json::json;

    fn gepard_fixture(has_one_more: bool, lethal: bool) -> TurnSimulator {
        let mut sim = TurnSimulator::new();
        sim.world.set_free_run_rng_seed(Some(53));
        sim.world
            .add_entity(Entity::new(EntityId(1), "gepard", 100.0, 1000.0, true));
        sim.world
            .add_entity(Entity::new(EntityId(2), "hero", 100.0, 1000.0, false));
        let on_start = if lethal {
            json!([
                {
                    "$type": "RPG.GameCore.SetDynamicEntityParam",
                    "ReadTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                    "ParamTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                    "DynamicKey": "hit"
                },
                {
                    "$type": "RPG.GameCore.ForceKill",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"}
                }
            ])
        } else {
            json!([
                {
                    "$type": "RPG.GameCore.SetDynamicEntityParam",
                    "ReadTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                    "ParamTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                    "DynamicKey": "hit"
                }
            ])
        };
        sim.world
            .bundle_mut()
            .load_ability_value("ab_skill02", &json!({"OnStart": on_start}));
        sim.set_enemy_ai_json(
            "gepard",
            &json!({
                "initial_ai_flag": 101,
                "has_one_more": has_one_more,
                "decisions": [{
                    "decision_name": "UseSkill02",
                    "ai_flag_condition": 101,
                    "use_skills": ["Skill02"],
                    "root_task": {
                        "$type": "RPG.GameCore.SequenceConfig",
                        "TaskList": [{"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill02"}]
                    }
                }],
                "skills_by_key": {
                    "Skill02": {
                        "trigger_key": "Skill02",
                        "entry_ability": "ab_skill02",
                        "skill_target_type": "EnemySelect",
                        "target_type": "EnemySelect"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        sim
    }

    #[test]
    fn enemy_turn_skips_cleanly_when_all_allies_dead_before_turn_or_before_one_more() {
        // Subcase A: all allies dead before enemy turn begins.
        let mut dead_before = gepard_fixture(false, false);
        dead_before.world.get_entity_mut("hero").unwrap().current_hp = 0.0;
        dead_before.execute_enemy_ai_turn("gepard").unwrap();
        assert!(dead_before.turn_log.is_empty());
        assert_eq!(dead_before.world.random_cursor(), 0);
        assert_eq!(dead_before.action_seq, 0);
        assert!(!dead_before
            .world
            .dynamic_entity_params
            .contains_key(&("gepard".into(), "hit".into())));

        // Subcase B: Action 1 kills sole living ally before OneMore Action 2.
        let mut kill_before_one_more = gepard_fixture(true, true);
        kill_before_one_more
            .execute_enemy_ai_turn("gepard")
            .unwrap();
        assert_eq!(kill_before_one_more.turn_log.len(), 1);
        assert_eq!(kill_before_one_more.world.random_cursor(), 1);
        assert_eq!(
            kill_before_one_more.world.dynamic_entity_params[&("gepard".into(), "hit".into())],
            ["hero"]
        );
    }

    #[test]
    fn enemy_select_skips_cleanly_when_all_remaining_allies_are_non_targetable() {
        let mut base = gepard_fixture(false, false);
        base.world
            .bundle_mut()
            .load_global_modifier_value("StealthMod", &json!({"BehaviorFlagList": ["Stealth"]}));

        let setup_cases: [(&str, fn(&mut TurnSimulator)); 6] = [
            ("departed", |s| {
                s.world.get_entity_mut("hero").unwrap().is_departed = true;
            }),
            ("unselectable", |s| {
                s.world.get_entity_mut("hero").unwrap().is_unselectable = true;
            }),
            ("team_dark_unselectable", |s| {
                s.world
                    .get_entity_mut("hero")
                    .unwrap()
                    .unselectable_by_teams
                    .insert("TeamDark".into());
            }),
            ("revivable_limbo", |s| {
                let h = s.world.get_entity_mut("hero").unwrap();
                h.current_hp = 0.0;
                h.in_revivable_limbo = true;
            }),
            ("stealth", |s| {
                s.world
                    .grant_modifier_simple("hero", "hero", "StealthMod")
                    .unwrap();
            }),
            ("forbidden_servant_only", |s| {
                s.world.get_entity_mut("hero").unwrap().is_memosprite = true;
                s.set_enemy_ai_json(
                    "gepard",
                    &json!({
                        "initial_ai_flag": 101,
                        "decisions": [{
                            "decision_name": "UseSkill02",
                            "ai_flag_condition": 101,
                            "use_skills": ["Skill02"],
                            "root_task": {
                                "$type": "RPG.GameCore.SequenceConfig",
                                "TaskList": [{"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill02"}]
                            }
                        }],
                        "skills_by_key": {
                            "Skill02": {
                                "trigger_key": "Skill02",
                                "entry_ability": "ab_skill02",
                                "skill_target_type": "EnemySelect",
                                "allow_enemy_servant": "Forbidden"
                            }
                        }
                    })
                    .to_string(),
                )
                .unwrap();
            }),
        ];

        for (label, mutate) in setup_cases {
            for strict in [false, true] {
                let mut sim = base.clone();
                sim.strict.active = strict;
                mutate(&mut sim);
                sim.execute_enemy_ai_turn("gepard")
                    .unwrap_or_else(|e| panic!("{label} (strict={strict}) failed: {e}"));
                assert!(
                    sim.turn_log.is_empty(),
                    "{label} (strict={strict}) must not cast skill"
                );
                assert_eq!(sim.world.random_cursor(), 0, "{label} (strict={strict})");
                assert_eq!(sim.action_seq, 0, "{label} (strict={strict})");
                assert!(
                    !sim.world
                        .dynamic_entity_params
                        .contains_key(&("gepard".into(), "hit".into())),
                    "{label} (strict={strict}) must not hit any invalid target"
                );
            }
        }

        // Mixed team: 1 selectable ally alongside all excluded states -> targets strictly hero_ok.
        let mut mixed = base.clone();
        mixed.strict.active = true;
        for (idx, name) in ["departed", "unsel", "limbo", "stealth", "dead"]
            .into_iter()
            .enumerate()
        {
            let mut e = Entity::new(EntityId(10 + idx as u32), name, 100.0, 1000.0, false);
            match name {
                "departed" => e.is_departed = true,
                "unsel" => e.is_unselectable = true,
                "limbo" => {
                    e.current_hp = 0.0;
                    e.in_revivable_limbo = true;
                }
                "dead" => e.current_hp = 0.0,
                _ => {}
            }
            mixed.world.add_entity(e);
        }
        mixed
            .world
            .grant_modifier_simple("stealth", "stealth", "StealthMod")
            .unwrap();
        mixed.world.pause_enemy_targets(true).unwrap();
        mixed.execute_enemy_ai_turn("gepard").unwrap();
        let pt = mixed.world.pending_random().unwrap();
        assert_eq!(pt.id.kind, RandomKind::EnemyTarget);
        assert_eq!(pt.candidates.len(), 1);
        assert_eq!(pt.candidates[0].value, "hero");
        assert_eq!(pt.candidates[0].probability, 1.0);
        mixed.resume_strict(&pt.id, Some("hero")).unwrap();
        assert_eq!(
            mixed.world.dynamic_entity_params[&("gepard".into(), "hit".into())],
            ["hero"]
        );
    }

    #[test]
    fn enemy_select_stale_ai_picked_empty_target_filter_and_empty_friend_select_still_fail_closed()
    {
        let mut sim = gepard_fixture(false, false);
        sim.world
            .add_entity(Entity::new(EntityId(3), "other_enemy", 100.0, 1000.0, true));
        let mut dead = Entity::new(EntityId(4), "dead_ally", 100.0, 1000.0, false);
        dead.current_hp = 0.0;
        sim.world.add_entity(dead);
        let mut dep = Entity::new(EntityId(5), "dep_ally", 100.0, 1000.0, false);
        dep.is_departed = true;
        sim.world.add_entity(dep);

        let sk = EnemySkillMeta {
            trigger_key: "Skill02".into(),
            entry_ability: "ab_skill02".into(),
            skill_target_type: "EnemySelect".into(),
            target_type: "EnemySelect".into(),
            ..Default::default()
        };

        // Stale or illegal ai_picked MUST fail closed whether pool is non-empty or empty.
        for bad in [
            vec!["dead_ally".into()],
            vec!["dep_ally".into()],
            vec!["other_enemy".into()],
            vec!["hero".into(), "dead_ally".into()],
        ] {
            let mut s = sim.clone();
            assert!(s
                .resolve_enemy_skill_targets("gepard", &sk, &bad, 0, None)
                .unwrap_err()
                .contains("empty or stale EnemySelect"));
            assert_eq!(s.world.random_cursor(), 0);
        }
        let mut empty_pool = sim.clone();
        empty_pool.world.get_entity_mut("hero").unwrap().is_departed = true;
        let mut empty_pool_stale = empty_pool.clone();
        assert!(empty_pool_stale
            .resolve_enemy_skill_targets("gepard", &sk, &["hero".into()], 0, None)
            .unwrap_err()
            .contains("empty or stale EnemySelect"));
        assert_eq!(empty_pool_stale.world.random_cursor(), 0);

        // Empty-pool AllEnemy, EnemySelect with EntryAbility=Caster, and ComplexSkillAI MUST fail closed.
        let mut all_enemy_sk = sk.clone();
        all_enemy_sk.skill_target_type = "AllEnemy".into();
        all_enemy_sk.target_type = "AllEnemy".into();
        let mut s_all = empty_pool.clone();
        assert!(s_all
            .resolve_enemy_skill_targets("gepard", &all_enemy_sk, &[], 0, None)
            .unwrap_err()
            .contains("empty or stale AllEnemy"));
        assert_eq!(s_all.world.random_cursor(), 0);

        let mut caster_entry_sk = sk.clone();
        caster_entry_sk.target_type = "Caster".into();
        let mut s_caster = empty_pool.clone();
        assert!(s_caster
            .resolve_enemy_skill_targets("gepard", &caster_entry_sk, &[], 0, None)
            .unwrap_err()
            .contains("empty or stale EnemySelect"));
        assert_eq!(s_caster.world.random_cursor(), 0);

        let mut complex_sk = sk.clone();
        complex_sk.complex_skill_ai = Some(json!({"Groups": []}));
        let mut s_complex = empty_pool.clone();
        assert!(s_complex
            .resolve_enemy_skill_targets("gepard", &complex_sk, &[], 0, None)
            .unwrap_err()
            .contains("empty or stale EnemySelect"));
        assert_eq!(s_complex.world.random_cursor(), 0);

        // EnemySelect with TargetFilter matching nobody MUST fail closed.
        let mut filtered_sk = sk.clone();
        filtered_sk.target_filter = Some(json!({
            "$type": "RPG.GameCore.TargetSequence",
            "Sequence": [
                {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllLightTeam"},
                {
                    "$type": "RPG.GameCore.TargetFilter",
                    "Predicate": {
                        "$type": "RPG.GameCore.ByIsContainModifier",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                        "ModifierName": {"Value": "NeverPresent"}
                    }
                }
            ]
        }));
        assert!(sim
            .clone()
            .resolve_enemy_skill_targets("gepard", &filtered_sk, &[], 0, None)
            .unwrap_err()
            .contains("empty or stale EnemySelect"));

        // Empty FriendSelect (AvoidSelf with solo enemy) MUST fail closed.
        let mut solo_enemy = TurnSimulator::new();
        solo_enemy.world.set_free_run_rng_seed(Some(53));
        solo_enemy
            .world
            .add_entity(Entity::new(EntityId(1), "witch", 100.0, 1000.0, true));
        solo_enemy
            .world
            .add_entity(Entity::new(EntityId(2), "hero", 100.0, 1000.0, false));
        let friend_sk = EnemySkillMeta {
            trigger_key: "Skill02".into(),
            entry_ability: "ab_skill02".into(),
            skill_target_type: "FriendSelect".into(),
            avoid_self: true,
            plain_friend_select: true,
            ..Default::default()
        };
        assert!(solo_enemy
            .resolve_enemy_skill_targets("witch", &friend_sk, &[], 0, None)
            .unwrap_err()
            .contains("empty or stale FriendSelect"));
    }

    #[test]
    fn enemy_select_empty_skip_drains_inserts_before_one_more_action_two() {
        for strict in [false, true] {
            let mut sim = TurnSimulator::new();
            sim.strict.active = strict;
            sim.world.set_free_run_rng_seed(Some(57));
            sim.world
                .add_entity(Entity::new(EntityId(1), "gepard", 100.0, 1000.0, true));
            let mut hero = Entity::new(EntityId(2), "hero", 100.0, 1000.0, false);
            hero.is_departed = true;
            sim.world.add_entity(hero);
            sim.world.current_turn_id = 1;
            sim.world.current_turn_entity = Some("gepard".into());

            sim.world.bundle_mut().load_global_modifier_value(
                "Phase1EndInsert",
                &json!({
                    "_CallbackList": [{
                        "Event": "OnListenBeforeTurnPhase1End",
                        "CallbackConfig": [{
                            "$type": "RPG.GameCore.TurnInsertAbility",
                            "AbilityName": {"Value": "ab_insert"},
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                            "AbilityTarget": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"}
                        }]
                    }]
                }),
            );
            sim.world
                .grant_modifier_simple("gepard", "gepard", "Phase1EndInsert")
                .unwrap();
            sim.world.bundle_mut().load_ability_value(
                "ab_insert",
                &json!({
                    "OnStart": [{
                        "$type": "RPG.GameCore.SetDynamicValue",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                        "DynamicKey": {"Value": "InsertBeforeAction2"},
                        "Value": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                    }]
                }),
            );
            sim.world
                .bundle_mut()
                .load_ability_value("ab_skill02", &json!({"OnStart": []}));
            sim.world.bundle_mut().load_ability_value(
                "ab_skill03",
                &json!({
                    "OnStart": [{
                        "$type": "RPG.GameCore.SetDynamicValueByCopying",
                        "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                        "FromDynamicKey": {"Value": "InsertBeforeAction2"},
                        "ToDynamicKey": {"Value": "SawInsertInAction2"}
                    }]
                }),
            );
            sim.set_enemy_ai_json(
                "gepard",
                &json!({
                    "initial_ai_flag": 1,
                    "has_one_more": true,
                    "decisions": [
                        {
                            "decision_name": "Act1",
                            "ai_flag_condition": 1,
                            "next_ai_flag": 2,
                            "use_skills": ["Skill02"],
                            "root_task": {
                                "$type": "RPG.GameCore.SequenceConfig",
                                "TaskList": [{"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill02"}]
                            }
                        },
                        {
                            "decision_name": "Act2",
                            "ai_flag_condition": 2,
                            "next_ai_flag": 1,
                            "use_skills": ["Skill03"],
                            "root_task": {
                                "$type": "RPG.GameCore.SequenceConfig",
                                "TaskList": [{"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill03"}]
                            }
                        }
                    ],
                    "skills_by_key": {
                        "Skill02": {
                            "trigger_key": "Skill02",
                            "entry_ability": "ab_skill02",
                            "skill_target_type": "EnemySelect",
                            "target_type": "EnemySelect"
                        },
                        "Skill03": {
                            "trigger_key": "Skill03",
                            "entry_ability": "ab_skill03",
                            "skill_target_type": "Caster",
                            "target_type": "Caster"
                        }
                    }
                })
                .to_string(),
            )
            .unwrap();

            sim.execute_enemy_ai_turn("gepard").unwrap();
            if strict {
                assert!(sim.enemy_sub_action_pending("gepard"));
                assert!(sim.world.scheduler.has_pending());
                sim.drain_scheduler().unwrap();
                sim.execute_enemy_ai_turn("gepard").unwrap();
                assert!(!sim.enemy_sub_action_pending("gepard"));
            }
            assert_eq!(sim.world.random_cursor(), 0, "strict={strict}");
            assert_eq!(
                sim.world
                    .entity_dynamics
                    .get(&("gepard".into(), dotnet_hash("InsertBeforeAction2")))
                    .copied(),
                Some(1.0),
                "strict={strict}"
            );
            assert_eq!(
                sim.world
                    .entity_dynamics
                    .get(&("gepard".into(), dotnet_hash("SawInsertInAction2")))
                    .copied(),
                Some(1.0),
                "strict={strict}: insert must drain before OneMore Action 2"
            );
            assert!(
                sim.turn_log.iter().all(|e| e.ability_name != "ab_skill02"),
                "strict={strict}: skipped Skill02 must not be logged"
            );
            assert!(
                sim.turn_log.iter().any(|e| e.ability_name == "ab_skill03"),
                "strict={strict}: Action 2 Caster skill must execute"
            );
        }
    }

    #[test]
    fn dynamic_root_set_dynamic_value_by_copying_executes_in_order_and_isolates_foreign_targets() {
        let mut sim = TurnSimulator::new();
        sim.world.set_free_run_rng_seed(Some(59));
        for (i, (name, is_enemy)) in [("boss", true), ("actor", true), ("hero", false)]
            .into_iter()
            .enumerate()
        {
            sim.world.add_entity(Entity::new(
                EntityId(1 + i as u32),
                name,
                100.0,
                1000.0,
                is_enemy,
            ));
        }
        sim.world.bundle_mut().load_ability_value("ab1", &json!({}));
        sim.world
            .entity_dynamics
            .insert(("boss".into(), dotnet_hash("AIFlag")), 4.0);

        let run_root = |base: &TurnSimulator, root_task: Value| {
            let mut s = base.clone();
            s.set_enemy_ai_json(
                "actor",
                &json!({
                    "initial_ai_flag": 1,
                    "decisions": [{
                        "decision_name": "act",
                        "ai_flag_condition": 1,
                        "use_skills": ["Skill01"],
                        "root_task": root_task
                    }],
                    "skills_by_key": {
                        "Skill01": {
                            "trigger_key": "Skill01",
                            "entry_ability": "ab1",
                            "skill_target_type": "EnemySelect"
                        }
                    }
                })
                .to_string(),
            )
            .unwrap();
            s.execute_enemy_ai_turn("actor").unwrap();
            s
        };

        let copy_boss_aiflag = json!({
            "$type": "RPG.GameCore.SetDynamicValueByCopying",
            "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllTeammate"},
            "FromDynamicKey": {"Value": "AIFlag"},
            "ToDynamicKey": {"Value": "AIFlag"}
        });
        let define_aiflag_9 = json!({
            "$type": "RPG.GameCore.DefineDynamicValue",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
            "DynamicKey": {"Value": "AIFlag"},
            "ResetValue": {"IsDynamic": false, "FixedValue": {"Value": 9}}
        });

        // PredicateTaskList dynamic root copies AIFlag cleanly.
        let via_pred = run_root(
            &sim,
            json!({
                "$type": "RPG.GameCore.SequenceConfig",
                "TaskList": [
                    {
                        "$type": "RPG.GameCore.PredicateTaskList",
                        "SuccessTaskList": [
                            copy_boss_aiflag.clone(),
                            {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill01"}
                        ]
                    }
                ]
            }),
        );
        assert_eq!(via_pred.enemy_ai_states["actor"].ai_flag, 4);

        // Source-order parity: copy then define(9) -> 9; define(9) then copy -> 4.
        let copy_then_def = run_root(
            &sim,
            json!({
                "$type": "RPG.GameCore.SequenceConfig",
                "TaskList": [
                    copy_boss_aiflag.clone(),
                    define_aiflag_9.clone(),
                    {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill01"}
                ]
            }),
        );
        assert_eq!(copy_then_def.enemy_ai_states["actor"].ai_flag, 9);

        let def_then_copy = run_root(
            &sim,
            json!({
                "$type": "RPG.GameCore.SequenceConfig",
                "TaskList": [
                    define_aiflag_9,
                    copy_boss_aiflag,
                    {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill01"}
                ]
            }),
        );
        assert_eq!(def_then_copy.enemy_ai_states["actor"].ai_flag, 4);

        // Foreign ToTargetType (LevelEntity) and ContextAbility scope must NOT corrupt actor.ai_flag.
        let foreign = run_root(
            &sim,
            json!({
                "$type": "RPG.GameCore.SequenceConfig",
                "TaskList": [
                    {
                        "$type": "RPG.GameCore.SetDynamicValueByCopying",
                        "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllTeammate"},
                        "ToTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "LevelEntity"},
                        "FromDynamicKey": {"Value": "AIFlag"},
                        "ToDynamicKey": {"Value": "AIFlag"}
                    },
                    {
                        "$type": "RPG.GameCore.SetDynamicValueByCopying",
                        "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllTeammate"},
                        "FromDynamicKey": {"Value": "AIFlag"},
                        "ToDynamicKey": {"Value": "AIFlag"},
                        "TargetContextScope": "ContextAbility"
                    },
                    {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill01"}
                ]
            }),
        );
        assert_eq!(foreign.enemy_ai_states["actor"].ai_flag, 1);
        assert_eq!(
            foreign
                .world
                .entity_dynamics
                .get(&("__LEVEL__".into(), dotnet_hash("AIFlag")))
                .copied(),
            Some(4.0)
        );
    }
}
