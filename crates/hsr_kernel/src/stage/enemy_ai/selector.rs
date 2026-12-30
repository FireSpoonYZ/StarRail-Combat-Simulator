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
        let mut evaluate = |sim:&mut Self, ctx:&mut ExecutionContext, task:&Value, keys:&mut Vec<String>| sim.eval_ai_root_task(actor, task, &state.spec.skills_by_key, ctx, keys, &mut cursor.can_one_more, &mut cursor.next_turn_one_more, &mut state.ai_flag, &mut state.ai_selected_targets);
        if dynamic { return evaluate(self, ctx, nodes, keys); }
        let Some(tasks) = nodes.as_array() else { return Ok(None) };
        for (i, task) in tasks.iter().enumerate() {
            let tt = task["$type"].as_str().unwrap_or_default();
            match tt {
                "RPG.GameCore.AddModifier" | "RPG.GameCore.RemoveModifier" | "RPG.GameCore.SelectAISkillTarget" => {
                    if let Some(mut pending) = evaluate(self, ctx, task, &mut Vec::new())? {
                        pending.rest.extend_from_slice(&tasks[i + 1..]);
                        return Ok(Some(pending));
                    }
                }
                "RPG.GameCore.DefineDynamicValue" | "RPG.GameCore.SetDynamicValue" => {
                    let key = task["DynamicKey"]["Value"].as_str().or_else(|| task["DynamicKey"].as_str());
                    if key != Some("AIFlag") { self.world.execute_task(task, ctx)?; }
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
