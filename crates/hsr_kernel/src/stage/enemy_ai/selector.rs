//! The AI decision has already applied its flag, cooldown and task prefix.
//! Resume at the interrupted predicate or target, not at the decision boundary.
use super::*;
use crate::vm::{random::RandomPoint, target_alias::{TargetResolution, TargetStop}};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct Selector {
    draw: Selection,
    pub(super) rest: Vec<Value>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
enum Selection {
    Target {
        ctx: Box<ExecutionContext>,
        pending: Box<TargetResolution>,
        pool: Vec<String>,
        inverse: bool,
    },
    Ties(Box<ModifierTies>),
    Predicate {
        tests: crate::vm::executor::PredicateCursor,
        task: Value,
    },
}

pub(super) fn append_unique(selected: &mut Vec<String>, ids: Vec<String>) {
    for id in ids {
        if !selected.contains(&id) {
            selected.push(id);
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct ModifierTies {
    ctx: ExecutionContext,
    pool: Vec<String>,
    matched: Vec<(String, i32)>,
    start: usize,
    next: usize,
    cap: Option<usize>,
    inverse: bool,
}

impl ModifierTies {
    fn valid_checkpoint(&self, p: &RandomPoint) -> bool {
        p.id.kind == RandomKind::TargetShuffle && p.id.ability == self.ctx.ability_name
            && self.start < self.next && self.next < self.matched.len()
            && p.candidates.len() == self.next + 1 - self.start
            && self.matched[self.start..=self.next].iter().zip(&p.candidates)
                .all(|((name, score), c)| name == &c.value && *score == self.matched[self.start].1
                    && c.probability == 1. / p.candidates.len() as f64)
    }

    fn run(mut self, sim: &TurnSimulator, selected: &mut Vec<String>, mut resolved: Option<usize>)
        -> Result<Option<Box<Selector>>, String>
    {
        // 4.8 SortByModifierValue: inside-out Fisher-Yates within each tie,
        // before truncation or inversion, even if inversion erases the order.
        while self.next < self.matched.len() {
            let i = self.next;
            if self.matched[i].1 != self.matched[self.start].1 {
                self.start = i;
            } else {
                let index = if let Some(index) = resolved.take() {
                    index
                } else if let Some(index) = sim.world.pick_uniform_index(
                    &self.ctx, RandomKind::TargetShuffle,
                    self.matched[self.start..=i].iter().map(|(name, _)| name.clone()), sim.strict.active,
                )? {
                    index
                } else {
                    return Ok(Some(Box::new(Selector { draw: Selection::Ties(Box::new(self)), rest: Vec::new() })));
                };
                self.matched.swap(i, self.start + index);
            }
            self.next += 1;
        }
        if let Some(cap) = self.cap {
            self.matched.truncate(cap);
        }
        let mut ids: Vec<_> = self.matched.into_iter().map(|(id, _)| id).collect();
        if self.inverse {
            self.pool.retain(|id| !ids.contains(id));
            ids = self.pool;
        }
        append_unique(selected, ids);
        Ok(None)
    }
}

impl Selector {
    pub(super) fn predicate(tests: crate::vm::executor::PredicateCursor, node: &Value) -> Box<Self> {
        Box::new(Self {
            draw: Selection::Predicate { tests, task: node.clone() },
            rest: Vec::new(),
        })
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct DecisionTail {
    selector: Box<Selector>,
    ctx: ExecutionContext,
    dynamic: bool,
    name: String,
}

impl EnemyTargetTail {
    pub(crate) fn is_selector(&self) -> bool {
        matches!(self.draw, EnemyDraw::Selector(_))
    }

    pub(crate) fn valid_checkpoint(&self, point: &RandomPoint) -> bool {
        self.actor == point.id.actor && self.cursor.turn == point.id.turn && match &self.draw {
            EnemyDraw::UseSkill(_, skill, _) => point.id.kind == RandomKind::EnemyTarget && point.id.ability == skill.entry_ability,
            EnemyDraw::Selector(tail) => match &tail.selector.draw {
                Selection::Target { ctx, pending, .. } =>
                    ctx.ability_name == point.id.ability && pending.valid_checkpoint(point),
                Selection::Ties(ties) => ties.valid_checkpoint(point),
                Selection::Predicate { .. } => point.id.kind == RandomKind::ByRandomChance
                    && tail.ctx.ability_name == point.id.ability
                    && tail.ctx.param_entity_id.as_ref().or(tail.ctx.modifier_owner_id.as_ref()) == point.id.target.as_ref(),
            },
        }
    }
}

// Only the documented, implemented sequence operators; an unknown stage must
// not be treated as an identity by the permissive legacy target resolver.
fn supported_sequence(spec: &Value) -> bool {
    let Some(steps) = spec["Sequence"].as_array() else { return false };
    let Some((first, rest)) = steps.split_first() else { return false };
    spec["$type"] == "RPG.GameCore.TargetSequence"
        && spec.as_object().is_some_and(|o| o.len() == 2)
        && ((first.as_object().is_some_and(|o| o.len() == 2) && first["$type"] == "RPG.GameCore.TargetAlias" && first["Alias"] == "AllLightTeamIgnoreServant")
            || supported_sequence(first))
        && rest.iter().all(|step| {
            let Some(obj) = step.as_object() else { return false };
            match step["$type"].as_str() {
                Some("RPG.GameCore.TargetShuffle") => obj.len() == 1,
                Some("RPG.GameCore.TargetFilterAliveState") => obj.len() == 2 && matches!(step["Mask"].as_str(), Some("Mask_AliveOrLimbo" | "Bit_Alive")),
                Some("RPG.GameCore.TargetSortByModifierStatusCount") => obj.len() == 3 && step["HighestFirst"].is_boolean() && matches!(step["BuffStatus"].as_str(), Some("Buff" | "Debuff")),
                Some("RPG.GameCore.TargetFilter") => obj.len() == 2 && supported_filter(&step["Predicate"]),
                Some("RPG.GameCore.TargetTake") => obj.len() == 2 && step["Count"] == serde_json::json!({"IsDynamic":false,"FixedValue":{"Value":1}}),
                _ => false,
            }
        })
}

fn supported_filter(pred: &Value) -> bool {
    let Some(obj) = pred.as_object() else { return false };
    if pred["$type"] == "RPG.GameCore.ByAnd" {
        return obj.len() == 2 && pred["PredicateList"].as_array().is_some_and(|list| !list.is_empty() && list.iter().all(supported_filter));
    }
    pred["TargetType"] == serde_json::json!({"$type":"RPG.GameCore.TargetAlias", "Alias":"ParamEntity"})
        && obj.len() == 3 && match pred["$type"].as_str() {
            Some("RPG.GameCore.ByIsTargetUnselectable") => pred["Inverse"].is_boolean(),
            Some("RPG.GameCore.ByTargetAliveState") => pred["AliveStateMask"] == "Bit_OnStage",
            _ => false,
        }
}

impl TurnSimulator {
    pub(super) fn shuffled_selector(&self, selector: &Value) -> bool {
        if selector["$type"] != "RPG.GameCore.AITaskTargetTypeSelector"
            || selector.as_object().is_none_or(|o| o.keys().any(|key| !matches!(key.as_str(), "$type" | "TargetType" | "InverseResultFlag")))
            || selector.get("InverseResultFlag").is_some_and(|v| !v.is_boolean()) { return false; }
        let target = &selector["TargetType"];
        if target["$type"] != "RPG.GameCore.TargetAlias" || target.as_object().is_none_or(|o| o.len() != 2) { return false; }
        let Some(spec) = target["Alias"].as_str().and_then(|name| self.world.bundle.global_target_aliases.get(name)) else { return false };
        supported_sequence(spec) && spec["Sequence"].as_array().and_then(|steps| steps.last()).is_some_and(|s| s["$type"] == "RPG.GameCore.TargetTake")
    }

    pub(super) fn select_shuffled_target(
        &self, selector:&Value, pool:Vec<String>, ctx:ExecutionContext,
        selected:&mut Vec<String>,
    ) -> Result<Option<Box<Selector>>, String> {
        let inverse = selector["InverseResultFlag"] == true;
        match self.world.resolve_targets_at_draw(selector.get("TargetType"), &ctx, self.strict.active) {
            Err(TargetStop::Error(err)) => Err(err),
            Err(TargetStop::Paused(pending)) => Ok(Some(Box::new(Selector {
                draw: Selection::Target { ctx: Box::new(ctx), pending, pool, inverse },
                rest: Vec::new(),
            }))),
            Ok(ids) => {
                Self::finish_selector(pool, inverse, &ids, selected);
                Ok(None)
            }
        }
    }

    fn finish_selector(mut pool: Vec<String>, inverse: bool, ids: &[String], selected: &mut Vec<String>) {
        pool.retain(|name| ids.contains(name) != inverse);
        append_unique(selected, pool);
    }

    pub(super) fn select_sorted_modifier(
        &self, pool: Vec<String>, selector: &Value, ctx: ExecutionContext, selected: &mut Vec<String>,
    ) -> Result<Option<Box<Selector>>, String> {
        let unsupported = || self.world.random_gap(&ctx, RandomKind::EnemyTarget,
            &format!("unsupported SelectAISkillTarget selector {selector}"));
        let mut filter = selector.clone();
        let obj = filter.as_object_mut().ok_or_else(unsupported)?;
        let sort = obj.remove("SortConfig").ok_or_else(unsupported)?;
        let sort = sort.as_object().ok_or_else(unsupported)?;
        if sort.keys().any(|key| key != "ModifierName") {
            return Err(unsupported());
        }
        let name = match sort.get("ModifierName") {
            Some(v) => Some(v.as_str().filter(|s| !s.is_empty()).ok_or_else(unsupported)?),
            None => None,
        };
        let inverse = match obj.remove("InverseResultFlag") {
            Some(v) => v.as_bool().ok_or_else(unsupported)?,
            None => false,
        };
        let ids = self.apply_ai_skill_selector(&pool, &filter, &ctx)?;
        let engine = &self.world.modifier_engine;
        let mut matched: Vec<_> = ids.into_iter().map(|id| {
            let score = name.and_then(|name| engine.owner_modifier_uids_slice(&id, Some(name)).iter()
                .filter_map(|&uid| engine.get_modifier(uid).filter(|m| !m.destroyed).map(|m| m.layer))
                .max()).unwrap_or(i32::MIN);
            (id, score)
        }).collect();
        matched.sort_by_key(|(_, score)| std::cmp::Reverse(*score));
        let cap = if let Some(n) = selector.get("MaxNumber").filter(|_| !matched.is_empty()) {
            let n = self.world.eval_dynamic_value(Some(n), &ctx, f64::NAN);
            if !n.is_finite() { return Err(unsupported()); }
            (n >= 1.).then_some(n as usize)
        } else {
            None
        };
        let next = if selector["RandomWhenEquals"] == true { 1 } else { matched.len() };
        ModifierTies { ctx, pool, matched, start: 0, next, cap, inverse }.run(self, selected, None)
    }

    pub(super) fn run_decision_tasks(&mut self, actor:&str, state:&mut EnemyAIState, cursor:&mut EnemyTurnCursor, ctx:&mut ExecutionContext, nodes:&Value, dynamic:bool, keys:&mut Vec<String>) -> Result<Option<Box<Selector>>,String> {
        let evaluate = |sim: &mut Self, state: &mut EnemyAIState, cursor: &mut EnemyTurnCursor, ctx: &mut ExecutionContext, task: &Value, keys: &mut Vec<String>| {
            sim.eval_ai_root_task(actor, task, &state.spec.skills_by_key, ctx, keys, &mut cursor.can_one_more, &mut cursor.next_turn_one_more, &mut state.ai_flag, &mut state.ai_selected_targets)
        };
        if dynamic { return evaluate(self, state, cursor, ctx, nodes, keys); }
        let Some(tasks) = nodes.as_array() else { return Ok(None) };
        for (i, task) in tasks.iter().enumerate() {
            let tt = task["$type"].as_str().unwrap_or_default();
            match tt {
                "RPG.GameCore.AddModifier" | "RPG.GameCore.RemoveModifier" | "RPG.GameCore.SelectAISkillTarget" => {
                    if let Some(mut pending) = evaluate(self, state, cursor, ctx, task, &mut Vec::new())? {
                        pending.rest.extend_from_slice(&tasks[i + 1..]);
                        return Ok(Some(pending));
                    }
                }
                "RPG.GameCore.DefineDynamicValue"
                | "RPG.GameCore.SetDynamicValue"
                | "RPG.GameCore.SetDynamicValueByCopying" => {
                    let h_aiflag = dotnet_hash("AIFlag");
                    if self.world.execute_dynamic_value_task(task, ctx)? == Some(h_aiflag) {
                        if let Some(&nf) = self
                            .world
                            .entity_dynamics
                            .get(&(actor.to_string(), h_aiflag))
                        {
                            state.ai_flag = nf.round() as i32;
                        }
                    }
                }
                "RPG.GameCore.UseSkill" | "RPG.GameCore.UseSequencedSkill" => (),
                _ if self.world.free_run_rng_seed.is_some() => return Err(self.world.random_gap(ctx, RandomKind::EnemyTarget, &format!("unsupported enemy AI task {tt}"))),
                _ => (),
            }
        }
        Ok(None)
    }

    pub(super) fn pause_selector(&mut self, actor:&str, cursor:EnemyTurnCursor, selector:Box<Selector>, ctx:ExecutionContext, dynamic:bool, name:String) {
        self.strict.enemy_target = Some(Box::new(EnemyTargetTail { actor:actor.into(), cursor, draw:EnemyDraw::Selector(Box::new(DecisionTail {selector, ctx, dynamic, name})) }));
    }

    pub(crate) fn resume_enemy_selector(&mut self, tail:EnemyTargetTail, index:usize) -> Result<(),String> {
        let EnemyTargetTail { actor, mut cursor, draw } = tail;
        let EnemyDraw::Selector(tail) = draw else { return Err("missing suspended AI selector".into()) };
        let DecisionTail { selector, mut ctx, dynamic, name } = *tail;
        let Selector { draw, mut rest } = *selector;
        let mut state = self.enemy_ai_states.remove(&actor).ok_or_else(|| format!("missing suspended AI for {actor}"))?;
        let result = (|| {
            match draw {
                Selection::Predicate { mut tests, task } => {
                    let Some(passed) = tests.eval(&self.world, &mut ctx, index == 0)? else {
                        let draw = Selection::Predicate { tests, task };
                        self.pause_selector(&actor, cursor, Box::new(Selector { draw, rest }), ctx, dynamic, name);
                        return Ok(());
                    };
                    let branch = if passed { "SuccessTaskList" } else { "FailedTaskList" };
                    if let Some(tasks) = task.get(branch) {
                        rest.insert(0, tasks.clone());
                    }
                }
                Selection::Ties(ties) => {
                    if let Some(mut pending) = ties.run(self, &mut state.ai_selected_targets, Some(index))? {
                        pending.rest = rest;
                        self.pause_selector(&actor, cursor, pending, ctx, dynamic, name);
                        return Ok(());
                    }
                }
                Selection::Target { ctx: target, pending, pool, inverse } => {
                    let ids = match pending.resume(&self.world, &target, index) {
                        Err(TargetStop::Error(err)) => return Err(err),
                        Err(TargetStop::Paused(pending)) => {
                            let draw = Selection::Target { ctx: target, pending, pool, inverse };
                            self.pause_selector(&actor, cursor, Box::new(Selector { draw, rest }), ctx, dynamic, name);
                            return Ok(());
                        }
                        Ok(ids) => ids,
                    };
                    Self::finish_selector(pool, inverse, &ids, &mut state.ai_selected_targets);
                }
            }
            let mut keys = std::mem::take(&mut cursor.pending_skills);
            let pending = self.run_decision_tasks(&actor, &mut state, &mut cursor, &mut ctx, &Value::Array(rest), dynamic, &mut keys)?;
            cursor.pending_skills = keys;
            if let Some(pending) = pending {
                self.pause_selector(&actor, cursor, pending, ctx, dynamic, name);
                return Ok(());
            }
            if cursor.pending_skills.is_empty() {
                return Err(self.world.random_gap(&ctx, RandomKind::EnemyTarget, &format!("no selected skill for enemy AI decision {name:?}")));
            }
            self.run_enemy_actions(&actor, &mut state, cursor, None)
        })();
        self.enemy_ai_states.insert(actor, state);
        result
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod copy_task_tests {
    use super::*;
    use crate::entity::EntityId;
    use serde_json::json;

    fn copy_fixture(boss_ai_flag: f64, to_key: Value) -> TurnSimulator {
        let mut sim = TurnSimulator::new();
        sim.world.set_free_run_rng_seed(Some(41));
        for (i, (name, is_enemy)) in [("boss", true), ("hearse", true), ("hero", false)]
            .into_iter()
            .enumerate()
        {
            sim.world.add_entity(Entity::new(
                EntityId(1 + i as u32),
                name,
                100.,
                1000.,
                is_enemy,
            ));
        }
        for m in ["BossTag", "Action1Done"] {
            sim.world
                .bundle_mut()
                .load_global_modifier_value(m, &json!({}));
        }
        sim.world
            .grant_modifier_simple("boss", "boss", "BossTag")
            .unwrap();
        sim.world.bundle_mut().load_global_target_alias_value(
            "Test_Boss_Self",
            &json!({
                "$type": "RPG.GameCore.TargetSequence",
                "Sequence": [
                    {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
                    {
                        "$type": "RPG.GameCore.TargetFilter",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByIsContainModifier",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                            "ModifierName": {"Value": "BossTag"}
                        }
                    }
                ]
            }),
        );
        for (ab, code) in [("ab1", 1.0), ("ab3", 3.0), ("ab4", 4.0)] {
            sim.world.bundle_mut().load_ability_value(
                ab,
                &json!({
                    "OnStart": [{
                        "$type": "RPG.GameCore.SetDynamicValue",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                        "DynamicKey": {"Value": "LastSkillCode"},
                        "Value": {"IsDynamic": false, "FixedValue": {"Value": code}}
                    }]
                }),
            );
        }
        sim.world
            .entity_dynamics
            .insert(("boss".into(), dotnet_hash("AIFlag")), boss_ai_flag);

        let action1_done = |inv: bool| {
            json!({
                "$type": "RPG.GameCore.ByIsContainModifier",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                "ModifierName": {"Value": "Action1Done"},
                "Inverse": inv
            })
        };
        let ai_spec = json!({
            "initial_ai_flag": 1,
            "has_one_more": true,
            "decisions": [
                {
                    "decision_name": "UseSkill01",
                    "condition_predicates": [action1_done(true)],
                    "use_skills": ["Skill01"],
                    "root_task": {
                        "$type": "RPG.GameCore.SequenceConfig",
                        "TaskList": [
                            {
                                "$type": "RPG.GameCore.SetDynamicValueByCopying",
                                "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Test_Boss_Self"},
                                "FromDynamicKey": {"Value": "AIFlag"},
                                "ToDynamicKey": to_key
                            },
                            {
                                "$type": "RPG.GameCore.AddModifier",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                                "ModifierName": {"Value": "Action1Done"}
                            },
                            {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill01"}
                        ]
                    }
                },
                {
                    "decision_name": "UseSkill04",
                    "ai_flag_condition": 2,
                    "condition_predicates": [action1_done(false)],
                    "use_skills": ["Skill04"],
                    "root_task": {
                        "$type": "RPG.GameCore.SequenceConfig",
                        "TaskList": [{"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill04"}]
                    }
                },
                {
                    "decision_name": "UseSkill03",
                    "ai_flag_condition": 3,
                    "condition_predicates": [action1_done(false)],
                    "use_skills": ["Skill03"],
                    "root_task": {
                        "$type": "RPG.GameCore.SequenceConfig",
                        "TaskList": [{"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill03"}]
                    }
                }
            ],
            "skills_by_key": {
                "Skill01": {"trigger_key": "Skill01", "entry_ability": "ab1", "skill_target_type": "EnemySelect"},
                "Skill03": {"trigger_key": "Skill03", "entry_ability": "ab3", "skill_target_type": "EnemySelect"},
                "Skill04": {"trigger_key": "Skill04", "entry_ability": "ab4", "skill_target_type": "EnemySelect"}
            }
        });
        sim.set_enemy_ai_json("hearse", &ai_spec.to_string())
            .unwrap();
        sim
    }

    #[test]
    fn static_decision_set_dynamic_value_by_copying_syncs_ai_flag_across_sub_actions() {
        for (boss_flag, expected_skill_code, to_key) in [
            (3.0, 3.0, json!({"Value": "AIFlag"})),
            (2.0, 4.0, json!({"Value": "AIFlag"})),
            (3.0, 3.0, json!({"Hash": dotnet_hash("AIFlag")})),
        ] {
            let mut sim = copy_fixture(boss_flag, to_key);
            sim.execute_enemy_ai_turn("hearse").unwrap();
            assert_eq!(sim.turn_log.len(), 2);
            assert_eq!(sim.enemy_ai_states["hearse"].ai_flag, boss_flag as i32);
            assert_eq!(
                sim.world
                    .entity_dynamics
                    .get(&("hearse".into(), dotnet_hash("AIFlag")))
                    .copied(),
                Some(boss_flag)
            );
            assert_eq!(
                sim.world
                    .entity_dynamics
                    .get(&("hearse".into(), dotnet_hash("LastSkillCode")))
                    .copied(),
                Some(expected_skill_code)
            );
        }
    }

    #[test]
    fn static_decision_copy_handles_non_aiflag_missing_source_resumed_tail_and_rejects_unknown() {
        let mut sim = TurnSimulator::new();
        sim.strict.active = true;
        sim.world.set_free_run_rng_seed(Some(41));
        for (i, (name, is_enemy)) in [("boss", true), ("enemy", true), ("a", false), ("b", false)]
            .into_iter()
            .enumerate()
        {
            sim.world.add_entity(Entity::new(
                EntityId(1 + i as u32),
                name,
                100.,
                1000.,
                is_enemy,
            ));
        }
        sim.world
            .bundle_mut()
            .load_ability_value("entry", &json!({}));
        sim.world.bundle_mut().load_global_target_alias_value(
            "pool",
            &json!({
                "$type": "RPG.GameCore.TargetSequence",
                "Sequence": [
                    {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllLightTeamIgnoreServant"},
                    {"$type": "RPG.GameCore.TargetShuffle"},
                    {"$type": "RPG.GameCore.TargetTake", "Count": {"IsDynamic": false, "FixedValue": {"Value": 1}}}
                ]
            }),
        );
        sim.world
            .entity_dynamics
            .insert(("boss".into(), dotnet_hash("Charge")), 7.0);
        sim.world
            .entity_dynamics
            .insert(("boss".into(), dotnet_hash("AIFlag")), 5.0);

        // Non-AIFlag copy + AIFlag copy after a paused shuffled selector.
        let root = json!({
            "$type": "RPG.GameCore.SequenceConfig",
            "TaskList": [
                {
                    "$type": "RPG.GameCore.SetDynamicValueByCopying",
                    "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllTeammate"},
                    "FromDynamicKey": {"Value": "Charge"},
                    "ToDynamicKey": {"Value": "StoredCharge"}
                },
                {
                    "$type": "RPG.GameCore.SelectAISkillTarget",
                    "SkillName": "Skill02",
                    "Selector": {
                        "$type": "RPG.GameCore.AITaskTargetTypeSelector",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "pool"}
                    }
                },
                {
                    "$type": "RPG.GameCore.SetDynamicValueByCopying",
                    "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllTeammate"},
                    "FromDynamicKey": {"Value": "AIFlag"},
                    "ToDynamicKey": {"Value": "AIFlag"}
                },
                {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill02"}
            ]
        });
        let make_sim = |root_task: Value| {
            let mut s = sim.clone();
            s.set_enemy_ai_json(
                "enemy",
                &json!({
                    "initial_ai_flag": 1,
                    "decisions": [{
                        "decision_name": "act",
                        "ai_flag_condition": 1,
                        "use_skills": ["Skill02"],
                        "root_task": root_task
                    }],
                    "skills_by_key": {
                        "Skill02": {
                            "trigger_key": "Skill02",
                            "entry_ability": "entry",
                            "skill_target_type": "EnemySelect"
                        }
                    }
                })
                .to_string(),
            )
            .unwrap();
            s
        };

        let mut paused = make_sim(root);
        paused.world.pause_retargets(true).unwrap();
        paused.execute_enemy_ai_turn("enemy").unwrap();
        // Pre-selector copy ran; post-selector AIFlag copy has not run yet.
        assert_eq!(
            paused
                .world
                .entity_dynamics
                .get(&("enemy".into(), dotnet_hash("StoredCharge")))
                .copied(),
            Some(7.0)
        );
        assert_eq!(paused.enemy_ai_states["enemy"].ai_flag, 1);
        let p = paused.world.pending_random().unwrap();
        paused.resume_strict(&p.id, None).unwrap();
        assert_eq!(paused.enemy_ai_states["enemy"].ai_flag, 5);
        assert_eq!(
            paused
                .world
                .entity_dynamics
                .get(&("enemy".into(), dotnet_hash("AIFlag")))
                .copied(),
            Some(5.0)
        );

        // Missing source target copies 0.0 and syncs state.ai_flag to 0 (no stale leak).
        let mut missing_src = make_sim(json!({
            "$type": "RPG.GameCore.SequenceConfig",
            "TaskList": [
                {
                    "$type": "RPG.GameCore.SetDynamicValueByCopying",
                    "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "CasterSummoner"},
                    "FromDynamicKey": {"Value": "AIFlag"},
                    "ToDynamicKey": {"Value": "AIFlag"}
                },
                {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill02"}
            ]
        }));
        missing_src.execute_enemy_ai_turn("enemy").unwrap();
        assert_eq!(missing_src.enemy_ai_states["enemy"].ai_flag, 0);
        assert_eq!(
            missing_src
                .world
                .entity_dynamics
                .get(&("enemy".into(), dotnet_hash("AIFlag")))
                .copied(),
            Some(0.0)
        );

        // Anti-masking: unknown static AI task still fails closed.
        let mut unknown = make_sim(json!({
            "$type": "RPG.GameCore.SequenceConfig",
            "TaskList": [
                {"$type": "RPG.GameCore.UnknownAITask"},
                {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill02"}
            ]
        }));
        assert!(unknown
            .execute_enemy_ai_turn("enemy")
            .unwrap_err()
            .contains("unsupported enemy AI task RPG.GameCore.UnknownAITask"));
    }

    #[test]
    fn static_and_dynamic_define_set_aiflag_omitted_value_parity_and_resume_order() {
        let mut base = TurnSimulator::new();
        base.strict.active = true;
        base.world.set_free_run_rng_seed(Some(43));
        for (i, (name, is_enemy)) in [("enemy", true), ("a", false), ("b", false)]
            .into_iter()
            .enumerate()
        {
            base.world.add_entity(Entity::new(
                EntityId(1 + i as u32),
                name,
                100.,
                1000.,
                is_enemy,
            ));
        }
        base.world
            .bundle_mut()
            .load_ability_value("ab_zero", &json!({}));
        base.world
            .bundle_mut()
            .load_ability_value("ab_five", &json!({}));
        base.world.bundle_mut().load_global_target_alias_value(
            "pool",
            &json!({
                "$type": "RPG.GameCore.TargetSequence",
                "Sequence": [
                    {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllLightTeamIgnoreServant"},
                    {"$type": "RPG.GameCore.TargetShuffle"},
                    {"$type": "RPG.GameCore.TargetTake", "Count": {"IsDynamic": false, "FixedValue": {"Value": 1}}}
                ]
            }),
        );

        let skills = json!({
            "Skill07": {"trigger_key": "Skill07", "entry_ability": "ab_five", "skill_target_type": "EnemySelect"},
            "Skill08": {"trigger_key": "Skill08", "entry_ability": "ab_zero", "skill_target_type": "EnemySelect"}
        });
        let make_sim = |decisions: Value, initial_flag: i32| {
            let mut s = base.clone();
            s.set_enemy_ai_json(
                "enemy",
                &json!({
                    "initial_ai_flag": initial_flag,
                    "decisions": decisions,
                    "skills_by_key": skills
                })
                .to_string(),
            )
            .unwrap();
            s
        };

        // 1. Static root WITHOUT next_ai_flag: DefineDynamicValue(AIFlag) & SetDynamicValue(AIFlag)
        //    omitting ResetValue/Value (both string Value and Hash DynamicKey) reset AIFlag 5 -> 0.
        for reset_task in [
            json!({
                "$type": "RPG.GameCore.DefineDynamicValue",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                "DynamicKey": {"Value": "AIFlag"},
                "ContextScope": "TargetEntity"
            }),
            json!({
                "$type": "RPG.GameCore.DefineDynamicValue",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                "DynamicKey": {"Hash": dotnet_hash("AIFlag")},
                "ContextScope": "TargetEntity"
            }),
            json!({
                "$type": "RPG.GameCore.SetDynamicValue",
                "DynamicKey": {"Value": "AIFlag"},
                "ContextScope": "TargetEntity"
            }),
        ] {
            let mut s = make_sim(
                json!([
                    {
                        "decision_name": "at_five",
                        "ai_flag_condition": 5,
                        "use_skills": ["Skill07"],
                        "root_task": {
                            "$type": "RPG.GameCore.SequenceConfig",
                            "TaskList": [
                                reset_task,
                                {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill07"}
                            ]
                        }
                    },
                    {
                        "decision_name": "at_zero",
                        "ai_flag_condition": 0,
                        "use_skills": ["Skill08"],
                        "root_task": {
                            "$type": "RPG.GameCore.SequenceConfig",
                            "TaskList": [
                                {
                                    "$type": "RPG.GameCore.DefineDynamicValue",
                                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                                    "DynamicKey": {"Value": "AIFlag"},
                                    "ResetValue": {"IsDynamic": false, "FixedValue": {"Value": 5}},
                                    "ContextScope": "TargetEntity"
                                },
                                {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill08"}
                            ]
                        }
                    }
                ]),
                5,
            );
            s.execute_enemy_ai_turn("enemy").unwrap();
            assert_eq!(s.enemy_ai_states["enemy"].ai_flag, 0);
            assert_eq!(
                s.world
                    .entity_dynamics
                    .get(&("enemy".into(), dotnet_hash("AIFlag")))
                    .copied(),
                Some(0.0)
            );
            assert_eq!(s.turn_log.last().unwrap().ability_name, "ab_five");

            s.execute_enemy_ai_turn("enemy").unwrap();
            assert_eq!(s.enemy_ai_states["enemy"].ai_flag, 5);
            assert_eq!(s.turn_log.last().unwrap().ability_name, "ab_zero");
        }

        // 2. Static root: DefineDynamicValue(AIFlag) omitting ResetValue AFTER a paused selector
        //    must stay at prev_ai_flag while paused, then reset to 0 on resume (even with next_ai_flag=0).
        let selector_then_reset = json!([{
            "decision_name": "after_pause",
            "ai_flag_condition": 5,
            "next_ai_flag": 0,
            "use_skills": ["Skill07"],
            "root_task": {
                "$type": "RPG.GameCore.SequenceConfig",
                "TaskList": [
                    {
                        "$type": "RPG.GameCore.SelectAISkillTarget",
                        "SkillName": "Skill07",
                        "Selector": {
                            "$type": "RPG.GameCore.AITaskTargetTypeSelector",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "pool"}
                        }
                    },
                    {
                        "$type": "RPG.GameCore.DefineDynamicValue",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                        "DynamicKey": {"Value": "AIFlag"},
                        "ContextScope": "TargetEntity"
                    },
                    {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill07"}
                ]
            }
        }]);
        let mut direct = make_sim(selector_then_reset.clone(), 5);
        direct.execute_enemy_ai_turn("enemy").unwrap();
        let mut paused = make_sim(selector_then_reset, 5);
        paused.world.pause_retargets(true).unwrap();
        paused.execute_enemy_ai_turn("enemy").unwrap();
        assert_eq!(paused.enemy_ai_states["enemy"].ai_flag, 5);
        let p = paused.world.pending_random().unwrap();
        paused.resume_strict(&p.id, None).unwrap();
        assert_eq!(paused.enemy_ai_states["enemy"].ai_flag, 0);
        assert_eq!(paused.world.task_count, direct.world.task_count);
        assert_eq!(paused.world.random_events(), direct.world.random_events());

        // 3. Static root: dynamic expression in SetDynamicValue(AIFlag) + foreign target isolation.
        let mut dyn_expr = make_sim(
            json!([{
                "decision_name": "expr_and_foreign",
                "ai_flag_condition": 2,
                "use_skills": ["Skill07"],
                "root_task": {
                    "$type": "RPG.GameCore.SequenceConfig",
                    "TaskList": [
                        {
                            "$type": "RPG.GameCore.SetDynamicValue",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                            "DynamicKey": {"Value": "AIFlag"},
                            "ContextScope": "TargetEntity",
                            "Value": {
                                "IsDynamic": true,
                                "PostfixExpr": {
                                    "OpCodes": "AQAAAAIR",
                                    "FixedValues": [{"Value": 3.0}],
                                    "DynamicHashes": [dotnet_hash("AIFlag")]
                                }
                            }
                        },
                        {
                            "$type": "RPG.GameCore.DefineDynamicValue",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "LevelEntity"},
                            "DynamicKey": {"Value": "AIFlag"},
                            "ContextScope": "TargetEntity"
                        },
                        {
                            "$type": "RPG.GameCore.DefineDynamicValue",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                            "DynamicKey": {"Value": "AIFlag"},
                            "ContextScope": "ContextTaskTemplate"
                        },
                        {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill07"}
                    ]
                }
            }]),
            2,
        );
        dyn_expr.execute_enemy_ai_turn("enemy").unwrap();
        assert_eq!(dyn_expr.enemy_ai_states["enemy"].ai_flag, 5);
        assert_eq!(
            dyn_expr
                .world
                .entity_dynamics
                .get(&("__LEVEL__".into(), dotnet_hash("AIFlag")))
                .copied(),
            Some(0.0)
        );

        // 4. Legacy decision without root_task: next_ai_flag=0 updates both state and entity_dynamics.
        let mut legacy = make_sim(
            json!([
                {
                    "decision_name": "at_five",
                    "ai_flag_condition": 5,
                    "next_ai_flag": 0,
                    "use_skills": ["Skill07"]
                },
                {
                    "decision_name": "at_zero",
                    "ai_flag_condition": 0,
                    "next_ai_flag": 5,
                    "use_skills": ["Skill08"]
                }
            ]),
            5,
        );
        legacy.execute_enemy_ai_turn("enemy").unwrap();
        assert_eq!(legacy.enemy_ai_states["enemy"].ai_flag, 0);
        assert_eq!(
            legacy
                .world
                .entity_dynamics
                .get(&("enemy".into(), dotnet_hash("AIFlag")))
                .copied(),
            Some(0.0)
        );
        legacy.execute_enemy_ai_turn("enemy").unwrap();
        assert_eq!(legacy.enemy_ai_states["enemy"].ai_flag, 5);
        assert_eq!(legacy.turn_log.last().unwrap().ability_name, "ab_zero");

        // 5. Dynamic root (PredicateTaskList, Pollux pattern): FailedTaskList omits ResetValue -> 0.
        let mut pred_reset = make_sim(
            json!([{
                "decision_name": "pollux_pred",
                "ai_flag_condition": 7,
                "root_task": {
                    "$type": "RPG.GameCore.SequenceConfig",
                    "TaskList": [{
                        "$type": "RPG.GameCore.PredicateTaskList",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByCompareDynamicValue",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                            "DynamicKey": {"Value": "_EnergyValue"},
                            "ContextScope": "TargetEntity",
                            "CompareType": "Greater",
                            "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 0}}
                        },
                        "SuccessTaskList": [
                            {
                                "$type": "RPG.GameCore.DefineDynamicValue",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                                "DynamicKey": {"Value": "AIFlag"},
                                "ResetValue": {"IsDynamic": false, "FixedValue": {"Value": -1}},
                                "ContextScope": "TargetEntity"
                            },
                            {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill08"}
                        ],
                        "FailedTaskList": [
                            {
                                "$type": "RPG.GameCore.DefineDynamicValue",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                                "DynamicKey": {"Value": "AIFlag"},
                                "ContextScope": "TargetEntity"
                            },
                            {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill07"}
                        ]
                    }]
                }
            }]),
            7,
        );
        pred_reset.execute_enemy_ai_turn("enemy").unwrap();
        assert_eq!(pred_reset.enemy_ai_states["enemy"].ai_flag, 0);
        assert_eq!(
            pred_reset
                .world
                .entity_dynamics
                .get(&("enemy".into(), dotnet_hash("AIFlag")))
                .copied(),
            Some(0.0)
        );

        // 6. Non-entity scopes (ContextAbility with Caster/omitted TargetType and ContextModifier)
        //    must NOT corrupt state.ai_flag or entity_dynamics[(actor, AIFlag)] in static or dynamic roots.
        let non_entity_writes = json!([
            {
                "$type": "RPG.GameCore.DefineDynamicValue",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                "DynamicKey": {"Value": "AIFlag"},
                "ContextScope": "ContextAbility"
            },
            {
                "$type": "RPG.GameCore.SetDynamicValue",
                "DynamicKey": {"Value": "AIFlag"},
                "Value": {"IsDynamic": false, "FixedValue": {"Value": 9}},
                "ContextScope": "ContextAbility"
            },
            {
                "$type": "RPG.GameCore.DefineDynamicValue",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                "DynamicKey": {"Value": "AIFlag"},
                "ContextScope": "ContextModifier"
            },
            {
                "$type": "RPG.GameCore.SetDynamicValue",
                "DynamicKey": {"Value": "AIFlag"},
                "Value": {"IsDynamic": false, "FixedValue": {"Value": 8}},
                "ContextScope": "Modifier"
            },
            {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill07"}
        ]);
        for (label, root_task) in [
            (
                "static",
                json!({
                    "$type": "RPG.GameCore.SequenceConfig",
                    "TaskList": non_entity_writes
                }),
            ),
            (
                "dynamic",
                json!({
                    "$type": "RPG.GameCore.SequenceConfig",
                    "TaskList": [{
                        "$type": "RPG.GameCore.PredicateTaskList",
                        "SuccessTaskList": non_entity_writes
                    }]
                }),
            ),
        ] {
            let mut s = make_sim(
                json!([{
                    "decision_name": "scope_isolation",
                    "ai_flag_condition": 5,
                    "use_skills": ["Skill07"],
                    "root_task": root_task
                }]),
                5,
            );
            s.execute_enemy_ai_turn("enemy").unwrap();
            assert_eq!(
                s.enemy_ai_states["enemy"].ai_flag, 5,
                "{label}: non-entity scope must not corrupt state.ai_flag"
            );
            assert_eq!(
                s.world
                    .entity_dynamics
                    .get(&("enemy".into(), dotnet_hash("AIFlag")))
                    .copied(),
                Some(5.0),
                "{label}: non-entity scope must not corrupt entity_dynamics[(actor, AIFlag)]"
            );
        }
    }
}
