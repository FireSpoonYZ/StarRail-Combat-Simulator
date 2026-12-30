//! Boolean short-circuits and target predicates can span more than one draw.
//! Keep the unvisited operands, not a prefix to evaluate again.
use super::{
    compare_values, eval_predicate, resolve_target_type, BattleWorld, ExecutionContext, RunResult, Stop,
    TargetWorld, Tasks, Value,
};
use crate::vm::ir::pred_contains_random_chance;
use crate::vm::predicates::eval_num_fast;
use std::{collections::VecDeque, sync::Arc};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(in crate::vm) enum ConditionConsumer {
    Branch(Arc<Value>),
    Parallel(Box<super::trigger::Timeline>, Arc<Value>),
    Switch(Arc<[Value]>),
    Repeat {
        body: Arc<[Value]>,
        predicate: Arc<Value>,
        remaining: usize,
    },
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct Condition {
    tests: PredicateCursor,
    consumer: ConditionConsumer,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct PredicateCursor(Vec<Test>);

impl PredicateCursor {
    pub(crate) fn new(pred: &Value) -> Self {
        Self(vec![Test::Check(Arc::new(pred.clone()))])
    }

    pub(crate) fn eval(
        &mut self,
        world: &BattleWorld,
        ctx: &mut ExecutionContext,
        passed: bool,
    ) -> Result<Option<bool>, String> {
        world.run_condition(&mut self.0, ctx, passed)
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
enum Test {
    Check(Arc<Value>),
    Invert,
    Group {
        any: bool,
        rest: VecDeque<Value>,
    },
    Targets {
        predicate: Arc<Value>,
        rest: VecDeque<String>,
        any: Option<bool>,
        count: usize,
    },
}

impl Condition {
    pub(super) fn resume(self, world: &mut BattleWorld, ctx: &mut ExecutionContext, passed: bool) -> RunResult {
        let Self { mut tests, consumer } = self;
        let Some(passed) = tests.eval(world, ctx, passed)? else {
            return Err(Stop::pause_condition(Self { tests, consumer }, ctx));
        };
        match consumer {
            ConditionConsumer::Parallel(tail, task) => tail.resume(world, ctx, Some((&task, passed))),
            ConditionConsumer::Branch(task) => world.run_predicate_branch(&task, passed, ctx, true),
            ConditionConsumer::Switch(rest) => world.run_switch_cases(&rest, ctx, true, Some(passed)),
            ConditionConsumer::Repeat {
                body,
                predicate,
                remaining,
            } => {
                if passed {
                    world.run_loop_body(&body, Some(&predicate), remaining, ctx, true)?;
                    world.run_loop(&body, Some(&predicate), remaining, ctx, true)?;
                }
                Ok(())
            }
        }
    }
}

impl BattleWorld {
    pub(in crate::vm) fn check_condition(
        &mut self,
        pred: Option<&Value>,
        ctx: &mut ExecutionContext,
        can_suspend: bool,
        consumer: impl FnOnce() -> ConditionConsumer,
    ) -> Result<bool, Stop> {
        if !can_suspend || self.free_run_rng_seed.is_none() || !pred_contains_random_chance(pred) {
            return Ok(eval_predicate(self, pred, ctx)?);
        }
        let mut tests = PredicateCursor::new(pred.unwrap_or(&Value::Null));
        if let Some(value) = tests.eval(self, ctx, true)? {
            Ok(value)
        } else {
            Err(Stop::pause_condition(
                Condition {
                    tests,
                    consumer: consumer(),
                },
                ctx,
            ))
        }
    }

    fn run_condition(
        &self,
        tests: &mut Vec<Test>,
        ctx: &mut ExecutionContext,
        mut value: bool,
    ) -> Result<Option<bool>, String> {
        let result = (|| {
            while let Some(test) = tests.pop() {
                match test {
                    Test::Check(pred) => {
                        let name = pred["$type"].as_str().unwrap_or_default();
                        let name = name.strip_prefix("RPG.GameCore.").unwrap_or(name);
                        let inverse = pred["Inverse"].as_bool().unwrap_or_default();
                        match name {
                            "ByRandomChance" => {
                                if inverse {
                                    tests.push(Test::Invert);
                                }
                                let Some(passed) = self.pick_random_chance(ctx, pred.get("Chance"), true)?
                                else {
                                    return Ok(None);
                                };
                                value = passed;
                            }
                            "ByAnd" | "ByAny" => {
                                if inverse {
                                    tests.push(Test::Invert);
                                }
                                let any = name == "ByAny";
                                value = !any;
                                let rest = pred["PredicateList"]
                                    .as_array()
                                    .cloned()
                                    .unwrap_or_default()
                                    .into();
                                tests.push(Test::Group { any, rest });
                            }
                            "ByNot" => {
                                if !inverse {
                                    tests.push(Test::Invert);
                                }
                                tests.push(Test::Check(Arc::new(pred["Predicate"].clone())));
                            }
                            "ByTargetListAny" | "ByTargetListAll" | "ByCompareCharacterNumber" => {
                                if inverse {
                                    tests.push(Test::Invert);
                                }
                                let any = match name {
                                    "ByTargetListAny" => Some(true),
                                    "ByTargetListAll" => Some(false),
                                    _ => None,
                                };
                                let mut rest = resolve_target_type(self, pred.get("TargetType"), ctx);
                                if any.is_none() && pred["AliveOnly"].as_bool().unwrap_or(true) {
                                    rest.retain(|tid| {
                                        tid == "__LEVEL__"
                                            || TargetWorld::get_entity(self, tid)
                                                .is_some_and(|e| e.is_alive() && !e.in_deathrattle_limbo)
                                    });
                                }
                                if rest.is_empty() {
                                    value = any.is_none() && self.check_character_number(&pred, ctx, 0)?;
                                    continue;
                                }
                                let mut rest = VecDeque::from(rest);
                                ctx.param_entity_stack
                                    .push(std::mem::replace(&mut ctx.param_entity_id, rest.pop_front()));
                                let sub = pred["Predicate"].clone();
                                tests.push(Test::Targets {
                                    predicate: pred,
                                    rest,
                                    any,
                                    count: 0,
                                });
                                tests.push(Test::Check(Arc::new(sub)));
                            }
                            _ => value = eval_predicate(self, Some(&pred), ctx)?,
                        }
                    }
                    Test::Invert => value = !value,
                    Test::Group { any, mut rest } => {
                        if value != any {
                            if let Some(next) = rest.pop_front() {
                                tests.push(Test::Group { any, rest });
                                tests.push(Test::Check(Arc::new(next)));
                            }
                        }
                    }
                    Test::Targets {
                        predicate,
                        mut rest,
                        any,
                        mut count,
                    } => {
                        ctx.param_entity_id = ctx
                            .param_entity_stack
                            .pop()
                            .ok_or("missing condition target scope")?;
                        count += usize::from(value);
                        if any == Some(value) {
                            continue;
                        }
                        if let Some(next) = rest.pop_front() {
                            ctx.param_entity_stack.push(ctx.param_entity_id.replace(next));
                            let sub = predicate["Predicate"].clone();
                            tests.push(Test::Targets {
                                predicate,
                                rest,
                                any,
                                count,
                            });
                            tests.push(Test::Check(Arc::new(sub)));
                        } else if any.is_none() {
                            value = self.check_character_number(&predicate, ctx, count)?;
                        }
                    }
                }
            }
            Ok(Some(value))
        })();
        if result.is_err() {
            for test in tests.iter().rev() {
                if matches!(test, Test::Targets { .. }) {
                    ctx.param_entity_id = ctx.param_entity_stack.pop().flatten();
                }
            }
        }
        result
    }

    fn check_character_number(
        &self,
        pred: &Value,
        ctx: &ExecutionContext,
        count: usize,
    ) -> Result<bool, String> {
        let rhs = pred
            .get("CompareNumber")
            .or_else(|| pred.get("Number"))
            .or_else(|| pred.get("CompareValue"));
        compare_values(
            count as f64,
            eval_num_fast(self, rhs, ctx, 0.0),
            pred["CompareType"].as_str().unwrap_or("Equal"),
        )
    }

    pub(super) fn run_predicate_branch(
        &mut self,
        task: &Value,
        passed: bool,
        ctx: &mut ExecutionContext,
        can_suspend: bool,
    ) -> RunResult {
        let [taken, skipped] = if passed {
            ["SuccessTaskList", "FailedTaskList"]
        } else {
            ["FailedTaskList", "SuccessTaskList"]
        };
        if let Some(list) = task[taken].as_array() {
            if !self.oracle.random_config_oracle.borrow().is_empty() && !list.is_empty() {
                if let Some(skipped) = task[skipped].as_array().filter(|v| !v.is_empty()) {
                    self.check_skipped_random_config_oracle(list, skipped, &ctx.caster_id);
                }
            }
            self.run_tasks(Tasks::Raw(list), ctx, can_suspend, 0)?;
        }
        Ok(())
    }

    pub(super) fn run_switch_cases(
        &mut self,
        cases: &[Value],
        ctx: &mut ExecutionContext,
        can_suspend: bool,
        mut resumed: Option<bool>,
    ) -> RunResult {
        for (i, case) in cases.iter().enumerate() {
            let Some(case) = case.as_object() else { continue };
            let passed = match resumed.take() {
                Some(value) => value,
                None => self.check_condition(case.get("Predicate"), ctx, can_suspend, || {
                    ConditionConsumer::Switch(Arc::from(&cases[i..]))
                })?,
            };
            if passed {
                if let Some(Value::Array(tasks)) = case.get("SuccessTaskList").or_else(|| case.get("TaskList"))
                {
                    self.run_tasks(Tasks::Raw(tasks), ctx, can_suspend, 0)?;
                }
                break;
            }
        }
        Ok(())
    }
}
