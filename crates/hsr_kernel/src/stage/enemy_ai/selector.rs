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
        key: String,
        ctx: Box<ExecutionContext>,
        pending: Box<TargetResolution>,
        pool: Vec<String>,
        inverse: bool,
    },
    Predicate {
        tests: crate::vm::executor::PredicateCursor,
        task: Value,
    },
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
            EnemyDraw::UseSkill(_, skill) => point.id.kind == RandomKind::EnemyTarget && point.id.ability == skill.entry_ability,
            EnemyDraw::Selector(tail) => match &tail.selector.draw {
                Selection::Target { ctx, pending, .. } =>
                    ctx.ability_name == point.id.ability && pending.valid_checkpoint(point),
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
        &self, key:&str, selector:&Value, pool:Vec<String>, ctx:ExecutionContext,
        selected:&mut FxHashMap<String, Vec<String>>,
    ) -> Result<Option<Box<Selector>>, String> {
        let inverse = selector["InverseResultFlag"] == true;
        match self.world.resolve_targets_at_draw(selector.get("TargetType"), &ctx, self.strict.active) {
            Err(TargetStop::Error(err)) => Err(err),
            Err(TargetStop::Paused(pending)) => Ok(Some(Box::new(Selector {
                draw: Selection::Target { key: key.into(), ctx: Box::new(ctx), pending, pool, inverse },
                rest: Vec::new(),
            }))),
            Ok(ids) => {
                self.finish_selector(key, &ctx, pool, inverse, &ids, selected)?;
                Ok(None)
            }
        }
    }

    fn finish_selector(&self, key:&str, ctx:&ExecutionContext, mut pool:Vec<String>, inverse:bool, ids:&[String], selected:&mut FxHashMap<String, Vec<String>>) -> Result<(),String> {
        // 4.8 0x18D1136BC..77C: filter the original candidate order by entity ID.
        pool.retain(|name| ids.contains(name) != inverse);
        if pool.len() != 1 {
            return Err(self.world.random_gap(ctx, RandomKind::EnemyTarget, &format!("unresolved shuffled selector for {key}: {pool:?}")));
        }
        selected.insert(key.into(), pool);
        Ok(())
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
                Selection::Target { key, ctx: target, pending, pool, inverse } => {
                    let ids = match pending.resume(&self.world, &target, index) {
                        Err(TargetStop::Error(err)) => return Err(err),
                        Err(TargetStop::Paused(pending)) => {
                            let draw = Selection::Target { key, ctx: target, pending, pool, inverse };
                            self.pause_selector(&actor, cursor, Box::new(Selector { draw, rest }), ctx, dynamic, name);
                            return Ok(());
                        }
                        Ok(ids) => ids,
                    };
                    self.finish_selector(&key, &target, pool, inverse, &ids, &mut state.ai_selected_targets)?;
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
