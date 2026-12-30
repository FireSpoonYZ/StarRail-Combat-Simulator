//! A target draw owns the current permutation and the still-unvisited expression tails.
//! No task, predicate, selector or alias before that position is replayed.
use super::{
    apply_suffix, dedup_preserve, resolve_alias, resolve_inner, ExecutionContext,
    LimboOverrideWorld, TargetWorld,
};
use crate::vm::{
    executor::PredicateCursor,
    ir::pred_contains_random_chance,
    random::{RandomKind, RetargetDraw, RetargetMatches},
    world::BattleWorld,
};
use rustc_hash::FxHashSet;
use serde_json::Value;
use std::{collections::VecDeque, sync::Arc};

pub(super) type Targets = Vec<String>;
pub(super) type TargetResult = Result<Targets, TargetStop>;

#[derive(Debug)]
pub(crate) enum TargetStop {
    Paused(Box<TargetResolution>),
    Error(String),
}

impl From<String> for TargetStop {
    fn from(error: String) -> Self {
        Self::Error(error)
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct TargetResolution {
    pending: TargetDraw,
    rest: VecDeque<TargetFrame>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
enum TargetDraw {
    Shuffle {
        draw: RetargetDraw,
        retarget_limit: Option<usize>,
    },
    Predicate {
        cursor: PredicateCursor,
        sub: Box<ExecutionContext>,
        then: AfterPredicate,
    },
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
enum AfterPredicate {
    Filter {
        predicate: Arc<Value>,
        current: String,
        matched: Targets,
        rest: Targets,
    },
    Select(Arc<Value>),
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(super) enum TargetFrame {
    Sequence {
        spec: Arc<Value>,
        next: usize,
        limbo: bool,
        phase_limbo: bool,
    },
    Suffix {
        modifiers: Vec<String>,
    },
    Alias {
        result: Targets,
        op: char,
        rest: String,
    },
    Combine {
        result: Option<Targets>,
        op: Combine,
        rest: Vec<Value>,
    },
    Exclude {
        cur: Targets,
        #[serde(with = "crate::vm::checkpoint_option")]
        include: Option<Arc<Value>>,
    },
    Include(Targets),
    Weakness {
        cur: Targets,
        match_first: bool,
    },
    Sort {
        cur: Targets,
        steps: Arc<[Value]>,
        weaknesses: Vec<FxHashSet<String>>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) enum Combine {
    Union,
    Minus,
    Intersect,
    First,
}

impl Combine {
    pub(super) fn alias(op: char) -> Self {
        match op {
            '-' => Self::Minus,
            '|' => Self::First,
            _ => Self::Union,
        }
    }

    pub(super) fn merge(self, mut left: Targets, right: Targets) -> Targets {
        match self {
            Self::Union => {
                left.extend(right);
                dedup_preserve(left)
            }
            Self::First if left.is_empty() => dedup_preserve(right),
            Self::First => left,
            Self::Minus | Self::Intersect => {
                left.retain(|id| right.contains(id) == (self == Self::Intersect));
                left
            }
        }
    }
}

impl TargetStop {
    pub(super) fn then(mut self, tail: impl FnOnce() -> TargetFrame) -> Self {
        if let Self::Paused(pause) = &mut self {
            pause.rest.push_back(tail());
        }
        self
    }
}

pub(super) fn after(result: TargetResult, tail: impl FnOnce() -> TargetFrame) -> TargetResult {
    result.map_err(|stop| stop.then(tail))
}

impl BattleWorld {
    pub(crate) fn resolve_targets_at_draw(
        &self,
        spec: Option<&Value>,
        ctx: &ExecutionContext,
        can_suspend: bool,
    ) -> TargetResult {
        let native = (can_suspend && self.free_run_rng_seed.is_some()).then_some(self);
        let targets = resolve_inner(self, spec, ctx, native, None)?;
        if let Some(error) = self.random_error() {
            return Err(TargetStop::Error(error));
        }
        Ok(targets)
    }

    pub(in crate::vm) fn pick_random_enemy_alias(
        &self,
        ctx: &ExecutionContext,
        pool: Targets,
        can_suspend: bool,
    ) -> TargetResult {
        if self.free_run_rng_seed.is_none() {
            return Ok(pool);
        }
        self.check_random_enemy_alias(ctx, &pool)?;
        shuffle(self, ctx, pool, can_suspend, Some(1))
    }

    pub(in crate::vm) fn check_random_enemy_alias(&self, ctx: &ExecutionContext, pool: &[String]) -> Result<(), String> {
        // 4.8 alias step 67 (flags=2, false), 0x18C2A1C02..C7B: no aggro weighting.
        // The taunt/forced branch precedes the shuffle and is not interchangeable with it.
        if self.in_charm_action
            || self.charm_target_override.is_some()
            || self.charm_active_target.is_some()
            || self.pending_charm_skill.is_some()
            || self.target_restricted(&ctx.caster_id)
            || pool.iter().any(|name| self.target_restricted(name))
        {
            return Err(self.random_gap(
                ctx,
                RandomKind::Retarget,
                "unresolved TauntOrRandomEnemy target override",
            ));
        }
        Ok(())
    }
}

pub(in crate::vm) fn shuffle(
    world: &BattleWorld,
    ctx: &ExecutionContext,
    pool: Targets,
    can_suspend: bool,
    retarget_limit: Option<usize>,
) -> TargetResult {
    draw(world, ctx, RetargetDraw::shuffle(pool), can_suspend, retarget_limit)
}

fn draw(
    world: &BattleWorld,
    ctx: &ExecutionContext,
    draw: RetargetDraw,
    can_suspend: bool,
    retarget_limit: Option<usize>,
) -> TargetResult {
    let kind = if retarget_limit.is_some() {
        RandomKind::Retarget
    } else {
        RandomKind::TargetShuffle
    };
    match world.draw_retarget(ctx, kind, draw, can_suspend)? {
        RetargetMatches::Ready(mut targets) => {
            if let Some(limit) = retarget_limit {
                targets.truncate(limit);
            }
            Ok(targets)
        }
        RetargetMatches::Paused(draw) => Err(TargetStop::Paused(Box::new(TargetResolution {
            pending: TargetDraw::Shuffle { draw, retarget_limit },
            rest: VecDeque::new(),
        }))),
    }
}

impl TargetResolution {
    pub(crate) fn valid_checkpoint(&self, point: &crate::vm::random::RandomPoint) -> bool {
        self.rest.iter().all(|frame| match frame {
            TargetFrame::Sequence { spec, next, .. } => spec["$type"] == "RPG.GameCore.TargetSequence"
                && spec["Sequence"].as_array().is_some_and(|steps| *next > 0 && *next <= steps.len()),
            TargetFrame::Sort { steps, weaknesses, .. } => weaknesses.len() < steps.len(),
            TargetFrame::Alias { op, .. } => matches!(op, '+' | '-' | '|'),
            _ => true,
        }) && match &self.pending {
            TargetDraw::Shuffle { draw, retarget_limit } => {
                let expected = if retarget_limit.is_some() { RandomKind::Retarget } else { RandomKind::TargetShuffle };
                point.id.kind == expected && draw.valid_checkpoint(point)
            }
            TargetDraw::Predicate { .. } => point.id.kind == RandomKind::ByRandomChance,
        }
    }

    pub(crate) fn resume(
        self,
        world: &BattleWorld,
        ctx: &ExecutionContext,
        index: usize,
    ) -> TargetResult {
        let Self { pending, mut rest } = self;
        let mut result = match pending {
            TargetDraw::Shuffle {
                draw: mut pending,
                retarget_limit,
            } => {
                pending.accept(index)?;
                draw(world, ctx, pending, true, retarget_limit)
            }
            TargetDraw::Predicate {
                mut cursor,
                mut sub,
                then,
            } => match cursor.eval(world, &mut sub, index == 0)? {
                None => paused_predicate(cursor, *sub, then),
                Some(passed) => match then {
                    AfterPredicate::Filter {
                        predicate,
                        current,
                        mut matched,
                        rest,
                    } => {
                        if passed {
                            matched.push(current);
                        }
                        filter(world, ctx, &predicate, matched, rest)
                    }
                    AfterPredicate::Select(spec) => branch(world, ctx, Some(world), &spec, passed),
                },
            },
        };
        loop {
            match result {
                Err(TargetStop::Paused(mut next)) => {
                    next.rest.append(&mut rest);
                    return Err(TargetStop::Paused(next));
                }
                Ok(current) if !rest.is_empty() => {
                    let frame = rest.pop_front().unwrap();
                    result = frame.resume(world, ctx, current);
                }
                Ok(_) if world.random_error().is_some() => {
                    return Err(TargetStop::Error(world.random_error().unwrap()))
                }
                _ => return result,
            }
        }
    }
}

impl TargetFrame {
    fn resume(self, world: &BattleWorld, ctx: &ExecutionContext, result: Targets) -> TargetResult {
        let native = Some(world);
        match self {
            Self::Sequence { spec, next, limbo, phase_limbo } => {
                let view = LimboOverrideWorld(world, limbo, phase_limbo);
                resolve_inner(&view, Some(&spec), ctx, native, Some((next, result)))
            }
            Self::Suffix { modifiers } => apply_suffix(
                world,
                ctx,
                result,
                modifiers.iter().map(String::as_str),
                native,
            ),
            Self::Alias {
                result: left,
                op,
                rest,
            } => resolve_alias(
                world,
                &rest,
                ctx,
                native,
                Combine::alias(op).merge(left, result),
                '+',
            ),
            Self::Combine {
                result: left,
                op,
                rest,
            } => {
                let acc = merge(op, left, result);
                combine(world, ctx, native, op, Some(acc), &rest)
            }
            Self::Exclude { cur, include } => filter_types(
                world,
                ctx,
                native,
                Combine::Minus.merge(cur, result),
                None,
                include.as_deref(),
            ),
            Self::Include(cur) => Ok(Combine::Intersect.merge(cur, result)),
            Self::Weakness {
                mut cur,
                match_first,
            } => {
                sort_weakness(world, &mut cur, &result, match_first);
                Ok(cur)
            }
            Self::Sort {
                cur,
                steps,
                mut weaknesses,
            } => {
                weaknesses.push(weaknesses_of(world, &result));
                sort_sequence(world, ctx, native, cur, &steps, weaknesses)
            }
        }
    }
}

fn merge(op: Combine, acc: Option<Targets>, rhs: Targets) -> Targets {
    match acc {
        Some(left) => op.merge(left, rhs),
        None if op == Combine::First => rhs,
        None => dedup_preserve(rhs),
    }
}

pub(super) fn combine(
    world: &dyn TargetWorld,
    ctx: &ExecutionContext,
    native: Option<&BattleWorld>,
    op: Combine,
    mut acc: Option<Targets>,
    items: &[Value],
) -> TargetResult {
    for (i, sub) in items.iter().enumerate() {
        if op == Combine::First && acc.as_ref().is_some_and(|ids| !ids.is_empty()) {
            break;
        }
        let rhs = after(resolve_inner(world, Some(sub), ctx, native, None), || {
            TargetFrame::Combine {
                result: acc.clone(),
                op,
                rest: items[i + 1..].to_vec(),
            }
        })?;
        acc = Some(merge(op, acc, rhs));
    }
    Ok(acc.unwrap_or_default())
}

pub(super) fn filter_types(
    world: &dyn TargetWorld,
    ctx: &ExecutionContext,
    native: Option<&BattleWorld>,
    mut cur: Targets,
    exclude: Option<&Value>,
    include: Option<&Value>,
) -> TargetResult {
    if let Some(spec) = exclude {
        let removed = after(resolve_inner(world, Some(spec), ctx, native, None), || {
            TargetFrame::Exclude {
                cur: cur.clone(),
                include: include.cloned().map(Arc::new),
            }
        })?;
        cur = Combine::Minus.merge(cur, removed);
    }
    if let Some(spec) = include {
        let keep = after(resolve_inner(world, Some(spec), ctx, native, None), || {
            TargetFrame::Include(cur.clone())
        })?;
        cur = Combine::Intersect.merge(cur, keep);
    }
    Ok(cur)
}

fn weaknesses_of(world: &dyn TargetWorld, defenders: &[String]) -> FxHashSet<String> {
    defenders
        .iter()
        .filter_map(|id| world.get_entity(id))
        .flat_map(|e| e.weaknesses.iter().cloned())
        .collect()
}

pub(super) fn sort_weakness(
    world: &dyn TargetWorld,
    cur: &mut [String],
    defenders: &[String],
    match_first: bool,
) {
    let weaknesses = weaknesses_of(world, defenders);
    cur.sort_by_key(|id| {
        world
            .get_entity(id)
            .is_some_and(|e| weaknesses.contains(&e.element))
            != match_first
    });
}

pub(super) fn sort_sequence(
    world: &dyn TargetWorld,
    ctx: &ExecutionContext,
    native: Option<&BattleWorld>,
    mut cur: Targets,
    sort_steps: &[Value],
    mut pre_def_weaks: Vec<FxHashSet<String>>,
) -> TargetResult {
    if pre_def_weaks.len() > sort_steps.len() {
        return Err(TargetStop::Error("invalid target sort offset".into()));
    }
    for step in &sort_steps[pre_def_weaks.len()..] {
        let weaknesses = if step["$type"] == "RPG.GameCore.TargetSortByWeaknessMatch" {
            let defenders = after(
                resolve_inner(world, step.get("Defenders"), ctx, native, None),
                || TargetFrame::Sort {
                    cur: cur.clone(),
                    steps: Arc::from(sort_steps),
                    weaknesses: pre_def_weaks.clone(),
                },
            )?;
            weaknesses_of(world, &defenders)
        } else {
            FxHashSet::default()
        };
        pre_def_weaks.push(weaknesses);
    }
    cur.sort_by(|a, b| {
        for (idx, ss) in sort_steps.iter().enumerate() {
            let Some(ssm) = ss.as_object() else { continue };
            let sst = ssm.get("$type").and_then(Value::as_str).unwrap_or("");
            let ord = match sst {
                "RPG.GameCore.TargetSortByAITag" => {
                    let key = ssm.get("AITagKey").and_then(Value::as_str).unwrap_or("");
                    let kh = crate::expr::dotnet_hash(key);
                    let hi = ssm
                        .get("HighestFirst")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    let mc = ssm
                        .get("MaxClamp")
                        .map(|v| world.eval_dynamic_num(v, ctx, f64::INFINITY));
                    let mut va = world.entity_dynamic_value(a, kh);
                    let mut vb = world.entity_dynamic_value(b, kh);
                    if let Some(m) = mc {
                        va = va.min(m);
                        vb = vb.min(m);
                    }
                    let o = va.partial_cmp(&vb).unwrap_or(std::cmp::Ordering::Equal);
                    if hi {
                        o.reverse()
                    } else {
                        o
                    }
                }
                "RPG.GameCore.TargetSortByWeaknessMatch" => {
                    let mf = ssm
                        .get("MatchFirst")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    let ws = &pre_def_weaks[idx];
                    let ma = world
                        .get_entity(a)
                        .map(|e| ws.contains(&e.element))
                        .unwrap_or(false);
                    let mb = world
                        .get_entity(b)
                        .map(|e| ws.contains(&e.element))
                        .unwrap_or(false);
                    let o = ma.cmp(&mb);
                    if mf {
                        o.reverse()
                    } else {
                        o
                    }
                }
                "RPG.GameCore.TargetSortByActionOrder" => {
                    let ava = world
                        .get_entity(a)
                        .filter(|e| e.speed > 0.0)
                        .map(|e| e.remaining_av)
                        .unwrap_or(f64::INFINITY);
                    let avb = world
                        .get_entity(b)
                        .filter(|e| e.speed > 0.0)
                        .map(|e| e.remaining_av)
                        .unwrap_or(f64::INFINITY);
                    ava.partial_cmp(&avb).unwrap_or(std::cmp::Ordering::Equal)
                }
                "RPG.GameCore.TargetSortByModifierValue" => {
                    let mn = match ssm.get("ModifierName") {
                        Some(Value::String(s)) => s.as_str(),
                        Some(Value::Object(o)) => {
                            o.get("Value").and_then(Value::as_str).unwrap_or("")
                        }
                        _ => "",
                    };
                    let vt = ssm
                        .get("ValueType")
                        .and_then(Value::as_str)
                        .unwrap_or("Layer");
                    let hi = ssm
                        .get("HighestFirst")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    let va = world.modifier_value_for_entity(a, mn, vt);
                    let vb = world.modifier_value_for_entity(b, mn, vt);
                    let o = va.partial_cmp(&vb).unwrap_or(std::cmp::Ordering::Equal);
                    if hi {
                        o.reverse()
                    } else {
                        o
                    }
                }
                "RPG.GameCore.TargetSortByProperty" => {
                    let prop = ssm
                        .get("PropertyType")
                        .or_else(|| ssm.get("Property"))
                        .and_then(Value::as_str)
                        .unwrap_or("CurrentHP");
                    let hi = ssm
                        .get("HighestFirst")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let va = world.entity_property(a, prop);
                    let vb = world.entity_property(b, prop);
                    let o = va.partial_cmp(&vb).unwrap_or(std::cmp::Ordering::Equal);
                    if hi {
                        o.reverse()
                    } else {
                        o
                    }
                }
                _ => std::cmp::Ordering::Equal,
            };
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
        }
        std::cmp::Ordering::Equal
    });
    Ok(cur)
}

fn paused_predicate(
    cursor: PredicateCursor,
    sub: ExecutionContext,
    then: AfterPredicate,
) -> TargetResult {
    Err(TargetStop::Paused(Box::new(TargetResolution {
        pending: TargetDraw::Predicate {
            cursor,
            sub: Box::new(sub),
            then,
        },
        rest: VecDeque::new(),
    })))
}

pub(in crate::vm) fn filter(
    world: &BattleWorld,
    ctx: &ExecutionContext,
    predicate: &Value,
    mut matched: Targets,
    candidates: Targets,
) -> TargetResult {
    let mut candidates = candidates.into_iter();
    while let Some(current) = candidates.next() {
        let mut sub = ctx.clone_with_param(Some(current.clone()));
        let mut cursor = PredicateCursor::new(predicate);
        match cursor.eval(world, &mut sub, true)? {
            Some(true) => matched.push(current),
            Some(false) => (),
            None => {
                return paused_predicate(
                    cursor,
                    sub,
                    AfterPredicate::Filter {
                        predicate: Arc::new(predicate.clone()),
                        current,
                        matched,
                        rest: candidates.collect(),
                    },
                )
            }
        }
    }
    Ok(matched)
}

pub(super) fn select(
    world: &dyn TargetWorld,
    ctx: &ExecutionContext,
    native: Option<&BattleWorld>,
    spec: &Value,
) -> TargetResult {
    let passed = match (native, spec.get("Predicate")) {
        (Some(battle), Some(pred)) if pred_contains_random_chance(Some(pred)) => {
            let mut cursor = PredicateCursor::new(pred);
            let mut sub = ctx.clone();
            match cursor.eval(battle, &mut sub, true)? {
                Some(value) => value,
                None => {
                    return paused_predicate(
                        cursor,
                        sub,
                        AfterPredicate::Select(Arc::new(spec.clone())),
                    )
                }
            }
        }
        (_, Some(pred)) => world.eval_filter_predicate(pred, ctx),
        _ => false,
    };
    branch(world, ctx, native, spec, passed)
}

fn branch(
    world: &dyn TargetWorld,
    ctx: &ExecutionContext,
    native: Option<&BattleWorld>,
    spec: &Value,
    passed: bool,
) -> TargetResult {
    match spec.get(if passed { "SuccTarget" } else { "FailTarget" }) {
        Some(selected) => resolve_inner(world, Some(selected), ctx, native, None),
        None => Ok(Vec::new()),
    }
}
