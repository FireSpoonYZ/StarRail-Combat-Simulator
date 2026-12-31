//! A target draw owns the current permutation and the still-unvisited expression tails.
//! No task, predicate, selector or alias before that position is replayed.
use super::{
    apply_suffix, dedup_preserve, resolve_alias, resolve_inner, ExecutionContext,
    LimboOverrideWorld, TargetEntityView, TargetWorld,
};
use crate::vm::{
    executor::PredicateCursor,
    ir::pred_contains_random_chance,
    random::{RandomKind, RetargetDraw, RetargetMatches},
    world::BattleWorld,
};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value;
use std::{cell::Cell, collections::VecDeque, sync::Arc};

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
        if let Some(taunt) = self.taunt_random_enemy_override(ctx, &pool)? {
            return Ok(vec![taunt]);
        }
        shuffle(self, ctx, pool, can_suspend, Some(1))
    }

    pub(in crate::vm) fn taunt_random_enemy_override(
        &self,
        ctx: &ExecutionContext,
        pool: &[String],
    ) -> Result<Option<String>, String> {
        // 4.8 alias step 67 (flags=2, false), 0x18C2A1C02..C7B: no aggro weighting.
        // The taunt/forced branch precedes the shuffle and is not interchangeable with it.
        // Taunt / EnemySelect TargetSelectRestrict lives on the acting caster (never on
        // candidates in `pool`); TauntForAutoLock is a UI auto-lock hint only.
        let gap = || {
            self.random_gap(
                ctx,
                RandomKind::Retarget,
                "unresolved TauntOrRandomEnemy target override",
            )
        };
        if self.in_charm_action
            || self.charm_target_override.is_some()
            || self.charm_active_target.is_some()
            || self.pending_charm_skill.is_some()
            || self
                .modifier_engine
                .has_behavior_flag(&ctx.caster_id, "Charm", None)
        {
            return Err(gap());
        }
        let engine = &self.modifier_engine;
        let mut restricted: Option<String> = None;
        let mut seen_taunt_flag = false;
        for &uid in engine.owner_modifier_uids_slice(&ctx.caster_id, None) {
            let Some(m) = engine.get_modifier(uid).filter(|m| !m.destroyed) else {
                continue;
            };
            let def = self.bundle.lookup_instance_modifier(
                m.def_id,
                &m.name,
                &m.reference_mod_name,
                &m.ability_name,
            );
            let has_taunt = m.behavior_flags.contains("Taunt")
                || def.is_some_and(|d| d.behavior_flags.contains("Taunt"));
            let Some(def) = def else {
                if has_taunt {
                    return Err(gap());
                }
                continue;
            };
            match def.target_select_restrict_type.as_str() {
                "EnemySelect" => {
                    let Some(spec) = def.target_select_restrict.as_ref() else {
                        return Err(gap());
                    };
                    seen_taunt_flag |= has_taunt;
                    let mut mod_ctx = ExecutionContext::new(&m.caster_id, &m.ability_name);
                    mod_ctx.modifier_owner_id = Some(ctx.caster_id.clone());
                    mod_ctx.modifier_uid = Some(uid);
                    let ids = self
                        .probe_deterministic_targets(spec, &mod_ctx)
                        .ok_or_else(gap)?;
                    let eligible =
                        dedup_preserve(ids.into_iter().filter(|id| pool.contains(id)).collect());
                    if eligible.is_empty() {
                        continue;
                    }
                    if restricted.is_some() || eligible.len() != 1 {
                        return Err(gap());
                    }
                    restricted = eligible.into_iter().next();
                }
                "FriendSelect" => {
                    if has_taunt {
                        return Err(gap());
                    }
                }
                "" => {
                    if has_taunt || def.target_select_restrict.is_some() {
                        return Err(gap());
                    }
                }
                _ => return Err(gap()),
            }
        }
        if engine.has_behavior_flag(&ctx.caster_id, "Taunt", None) && !seen_taunt_flag {
            return Err(gap());
        }
        Ok(restricted)
    }

    fn probe_deterministic_targets(
        &self,
        spec: &Value,
        mod_ctx: &ExecutionContext,
    ) -> Option<Targets> {
        let _guard = TauntProbeGuard::enter()?;
        let probe = self.clone();
        let cursor = probe.random_cursor();
        let had_error = probe.random_error().is_some();
        let view = NoRandomTargetWorld {
            world: &probe,
            stochastic: Cell::new(false),
        };
        let ids = resolve_inner(&view, Some(spec), mod_ctx, None, None).ok()?;
        if view.stochastic.get()
            || probe.random_cursor() != cursor
            || (!had_error && probe.random_error().is_some())
        {
            return None;
        }
        Some(ids)
    }
}

std::thread_local! {
    static IN_TAUNT_PROBE: Cell<bool> = const { Cell::new(false) };
}

struct TauntProbeGuard;

impl TauntProbeGuard {
    fn enter() -> Option<Self> {
        IN_TAUNT_PROBE.with(|flag| {
            if flag.get() {
                None
            } else {
                flag.set(true);
                Some(Self)
            }
        })
    }
}

impl Drop for TauntProbeGuard {
    fn drop(&mut self) {
        IN_TAUNT_PROBE.with(|flag| flag.set(false));
    }
}

struct NoRandomTargetWorld<'a> {
    world: &'a BattleWorld,
    stochastic: Cell<bool>,
}

impl<'a> TargetWorld for NoRandomTargetWorld<'a> {
    fn entities(&self) -> &[TargetEntityView] {
        self.world.entities()
    }
    fn get_entity(&self, id: &str) -> Option<&TargetEntityView> {
        TargetWorld::get_entity(self.world, id)
    }
    fn current_turn_entity(&self) -> Option<&str> {
        self.world.current_turn_entity()
    }
    fn override_turn_action_entity(&self) -> Option<&str> {
        self.world.override_turn_action_entity()
    }
    fn current_turn_skill_targets(&self) -> &[String] {
        self.world.current_turn_skill_targets()
    }
    fn named_targets(&self, name: &str) -> Option<&[String]> {
        self.world.named_targets(name)
    }
    fn dynamic_entity_params(&self, owner_id: &str, key: &str) -> Option<&[String]> {
        self.world.dynamic_entity_params(owner_id, key)
    }
    fn modifier_caster_id(&self, mod_uid: u64) -> Option<&str> {
        self.world.modifier_caster_id(mod_uid)
    }
    fn elation_time_units(&self) -> &[String] {
        self.world.elation_time_units()
    }
    fn random_enemy_alias(&self, _ctx: &ExecutionContext, _pool: Vec<String>) -> Vec<String> {
        self.stochastic.set(true);
        Vec::new()
    }
    fn shuffle_targets(&self, _ctx: &ExecutionContext, _pool: &mut Vec<String>) -> bool {
        self.stochastic.set(true);
        true
    }
    fn entity_elation_priority(&self, entity_id: &str) -> i32 {
        self.world.entity_elation_priority(entity_id)
    }
    fn entity_property(&self, entity_id: &str, prop_name: &str) -> f64 {
        self.world.entity_property(entity_id, prop_name)
    }
    fn eval_dynamic_num(&self, spec: &Value, ctx: &ExecutionContext, default: f64) -> f64 {
        self.world.eval_dynamic_num(spec, ctx, default)
    }
    fn eval_filter_predicate(&self, pred: &Value, ctx: &ExecutionContext) -> bool {
        if pred_contains_random_chance(Some(pred)) {
            self.stochastic.set(true);
            return false;
        }
        self.world.eval_filter_predicate(pred, ctx)
    }
    fn include_limbo(&self) -> bool {
        self.world.include_limbo()
    }
    fn include_phase_limbo(&self) -> bool {
        self.world.include_phase_limbo()
    }
    fn include_pending_dead_enemies(&self) -> bool {
        self.world.include_pending_dead_enemies()
    }
    fn has_any_modifier(&self, entity_id: &str) -> bool {
        self.world.has_any_modifier(entity_id)
    }
    fn is_pending_dead_enemy(&self, entity_id: &str) -> bool {
        self.world.is_pending_dead_enemy(entity_id)
    }
    fn has_pending_deathrattle_action(&self, entity_id: &str) -> bool {
        self.world.has_pending_deathrattle_action(entity_id)
    }
    fn resolve_global_target_alias(&self, name: &str) -> Option<&Value> {
        self.world.resolve_global_target_alias(name)
    }
    fn relation_group_map(&self, rel: &str) -> Option<&FxHashMap<String, String>> {
        self.world.relation_group_map(rel)
    }
    fn modifier_value_for_entity(&self, entity_id: &str, mod_name: &str, value_type: &str) -> f64 {
        self.world
            .modifier_value_for_entity(entity_id, mod_name, value_type)
    }
    fn modifier_status_count(&self, entity_id: &str, status_type: &str) -> usize {
        self.world.modifier_status_count(entity_id, status_type)
    }
    fn entity_dynamic_value(&self, entity_id: &str, key_hash: i32) -> f64 {
        self.world.entity_dynamic_value(entity_id, key_hash)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::{Entity, EntityId};
    use serde_json::json;

    fn setup_world(seed: u64) -> BattleWorld {
        let mut world = BattleWorld::new();
        world.set_free_run_rng_seed(Some(seed));
        world.strict_unknown_tasks = true;
        for (i, (name, is_enemy)) in [
            ("storm", true),
            ("mecha", true),
            ("a", false),
            ("b", false),
            ("c", false),
            ("d", false),
        ]
        .into_iter()
        .enumerate()
        {
            let mut entity = Entity::new(EntityId(1 + i as u32), name, 100.0, 1000.0, is_enemy);
            if name == "a" {
                entity.base_aggro = 10000.0;
            }
            world.add_entity(entity);
        }
        world.bundle_mut().load_global_modifier_value(
            "MCommon_CTRL_Taunt",
            &json!({
                "TargetSelectRestrict": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                "TargetSelectRestrictType": "EnemySelect",
                "BehaviorFlagList": ["Taunt", "RemoveWhenCasterDead", "RemoveWhenCasterUnstage"],
                "Stacking": "Replace"
            }),
        );
        world.bundle_mut().load_global_modifier_value(
            "ForceAutoLock",
            &json!({"BehaviorFlagList": ["TauntForAutoLock"]}),
        );
        world.bundle_mut().load_global_modifier_value(
            "SparxieSelfLock",
            &json!({
                "TargetSelectRestrict": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllDarkTeam"},
                "TargetSelectRestrictType": "EnemySelect"
            }),
        );
        world.bundle_mut().load_global_modifier_value(
            "MCommon_MindControl",
            &json!({"BehaviorFlagList": ["STAT_CTRL", "Charm"]}),
        );
        world
            .bundle_mut()
            .load_global_modifier_value("hit", &json!({}));
        world
    }

    fn retarget_first_hit(alias: &str) -> Value {
        json!({
            "$type": "RPG.GameCore.Retarget",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": alias},
            "ByRandom": true,
            "MaxNumber": {"IsDynamic": false, "FixedValue": {"Value": 1}},
            "TaskList": [{
                "$type": "RPG.GameCore.AddModifier",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                "ModifierName": {"Value": "hit"}
            }]
        })
    }

    fn retarget_with_pred(alias: &str) -> Value {
        json!({
            "$type": "RPG.GameCore.Retarget",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": alias},
            "Predicate": {
                "$type": "RPG.GameCore.ByCompareDynamicValue",
                "DynamicKey": {"Value": "missing_key"},
                "CompareType": "Equal",
                "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 0}}
            },
            "ByRandom": true,
            "MaxNumber": {"IsDynamic": false, "FixedValue": {"Value": 1}},
            "TaskList": [{
                "$type": "RPG.GameCore.AddModifier",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                "ModifierName": {"Value": "hit"}
            }]
        })
    }

    fn direct_add_modifier(alias: &str) -> Value {
        json!({
            "$type": "RPG.GameCore.AddModifier",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": alias},
            "ModifierName": {"Value": "hit"}
        })
    }

    fn hit_targets(world: &BattleWorld, candidates: &[&str]) -> Vec<String> {
        candidates
            .iter()
            .filter(|&&name| world.modifier_engine.has_modifier(name, "hit", None))
            .map(|&name| name.to_string())
            .collect()
    }

    #[test]
    fn candidate_taunt_autolock_and_charm_do_not_block_taunt_or_random_enemy() {
        let mut base = setup_world(41);
        // Mirror MoC 30102031 Wave 2: ally enemy `mecha` taunts player `a`, while `storm`
        // casts a TauntOrRandomEnemy bounce. Also place UI auto-lock, self-lock, and Charm
        // on candidates, plus ForceAutoLock on the acting enemy itself.
        base.grant_modifier_simple("a", "mecha", "MCommon_CTRL_Taunt")
            .unwrap();
        base.grant_modifier_simple("b", "mecha", "ForceAutoLock")
            .unwrap();
        base.grant_modifier_simple("c", "c", "SparxieSelfLock")
            .unwrap();
        base.grant_modifier_simple("d", "mecha", "MCommon_MindControl")
            .unwrap();
        base.grant_modifier_simple("storm", "storm", "ForceAutoLock")
            .unwrap();

        for (label, task) in [
            (
                "equivalent_single",
                retarget_first_hit("TauntOrRandomEnemy"),
            ),
            ("direct_alias", direct_add_modifier("TauntOrRandomEnemy")),
        ] {
            let mut direct = base.clone();
            direct
                .bundle_mut()
                .load_ability_value("cast", &json!({"OnStart": [task.clone()]}));
            let ctx = ExecutionContext::new("storm", "cast");
            assert!(
                direct
                    .execute_resumable_ability("cast", ctx.clone(), "OnStart")
                    .unwrap()
                    .is_none(),
                "{label}: direct run should finish"
            );
            let direct_hits = hit_targets(&direct, &["a", "b", "c", "d"]);
            assert_eq!(direct_hits.len(), 1, "{label}: should hit one target");
            assert!(direct.random_cursor() >= 1, "{label}: expected random draw");

            let mut paused_world = base.clone();
            paused_world
                .bundle_mut()
                .load_ability_value("cast", &json!({"OnStart": [task]}));
            paused_world.pause_retargets(true).unwrap();
            let mut cont = paused_world
                .execute_resumable_ability("cast", ctx, "OnStart")
                .unwrap();
            let first = paused_world.pending_random().unwrap();
            assert_eq!(first.id.kind, RandomKind::Retarget, "{label}");
            let names: Vec<&str> = first.candidates.iter().map(|c| c.value.as_str()).collect();
            assert_eq!(names, ["a", "b", "c", "d"], "{label}: uniform full pool");
            for c in &first.candidates {
                assert_eq!(c.probability, 0.25, "{label}: no aggro weighting");
            }
            while let Some(point) = paused_world.pending_random() {
                paused_world
                    .resume_ability(&mut cont, &point.id, None)
                    .unwrap();
            }
            assert!(cont.is_none(), "{label}: resumed run should settle");
            assert_eq!(
                hit_targets(&paused_world, &["a", "b", "c", "d"]),
                direct_hits,
                "{label}: paused vs direct target parity"
            );
            assert_eq!(
                paused_world.random_events(),
                direct.random_events(),
                "{label}: paused vs direct RNG parity"
            );
        }
    }

    #[test]
    fn caster_taunt_overrides_both_equivalent_single_and_direct_alias_with_zero_rng_draws() {
        for seed in [7u64, 19, 103, 999] {
            let mut base = setup_world(seed);
            base.grant_modifier_simple("storm", "b", "MCommon_CTRL_Taunt")
                .unwrap();

            for (label, task) in [
                (
                    "equivalent_single",
                    retarget_first_hit("TauntOrRandomEnemy"),
                ),
                ("retarget_pred", retarget_with_pred("TauntOrRandomEnemy")),
                ("direct_alias", direct_add_modifier("TauntOrRandomEnemy")),
            ] {
                for pause in [false, true] {
                    let mut world = base.clone();
                    world
                        .bundle_mut()
                        .load_ability_value("cast", &json!({"OnStart": [task.clone()]}));
                    if pause {
                        world.pause_retargets(true).unwrap();
                    }
                    let cont = world
                        .execute_resumable_ability(
                            "cast",
                            ExecutionContext::new("storm", "cast"),
                            "OnStart",
                        )
                        .unwrap();
                    assert!(
                        cont.is_none(),
                        "seed={seed} {label} pause={pause}: taunt should not pause"
                    );
                    assert_eq!(
                        hit_targets(&world, &["a", "b", "c", "d"]),
                        ["b"],
                        "seed={seed} {label} pause={pause}: must hit taunter b"
                    );
                    assert_eq!(
                        world.random_cursor(),
                        0,
                        "seed={seed} {label} pause={pause}: zero RNG draws"
                    );
                    assert!(world.pending_random().is_none());
                }
            }
        }

        // Also verify named GlobalTargetAlias TargetSelectRestrict without a BehaviorFlag::Taunt
        // (and with a follow-up AllEnemy bounce hit staying uniform).
        let mut world = setup_world(55);
        world.bundle_mut().load_global_target_alias_value(
            "DuelLock",
            &json!({
                "$type": "RPG.GameCore.TargetSequence",
                "Sequence": [
                    {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllLightTeam"},
                    {
                        "$type": "RPG.GameCore.TargetFilter",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByIsContainModifier",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                            "ModifierName": {"Value": "DuelTarget"}
                        }
                    }
                ]
            }),
        );
        world
            .bundle_mut()
            .load_global_modifier_value("DuelTarget", &json!({}));
        world.bundle_mut().load_global_modifier_value(
            "DuelSelf",
            &json!({
                "TargetSelectRestrict": {"$type": "RPG.GameCore.TargetAlias", "Alias": "DuelLock"},
                "TargetSelectRestrictType": "EnemySelect",
                "BehaviorFlagList": []
            }),
        );
        world
            .grant_modifier_simple("c", "storm", "DuelTarget")
            .unwrap();
        world
            .grant_modifier_simple("storm", "storm", "DuelSelf")
            .unwrap();
        world.bundle_mut().load_ability_value(
            "cast",
            &json!({"OnStart": [
                retarget_first_hit("TauntOrRandomEnemy"),
                retarget_first_hit("AllEnemy")
            ]}),
        );
        world.pause_retargets(true).unwrap();
        let mut cont = world
            .execute_resumable_ability("cast", ExecutionContext::new("storm", "cast"), "OnStart")
            .unwrap();
        // Hit 1 (TauntOrRandomEnemy) already landed on `c` with 0 RNG draws; the first pause
        // is Hit 2 (`AllEnemy`), which remains uniform over all 4 allies.
        assert_eq!(hit_targets(&world, &["a", "b", "c", "d"]), ["c"]);
        assert_eq!(world.random_cursor(), 0);
        let point = world.pending_random().unwrap();
        let names: Vec<&str> = point.candidates.iter().map(|c| c.value.as_str()).collect();
        assert_eq!(names, ["a", "b", "c", "d"]);
        world
            .resume_ability(&mut cont, &point.id, Some("d"))
            .unwrap();
        assert!(cont.is_none());
        assert_eq!(hit_targets(&world, &["a", "b", "c", "d"]), ["c", "d"]);
        assert_eq!(world.random_cursor(), 1);
    }

    #[test]
    fn caster_taunt_falls_back_to_uniform_random_when_taunter_is_ineligible() {
        // Subcase A: memosprite taunter is valid for TauntOrRandomEnemy, but excluded by
        // TauntOrRandomEnemyWithoutServant, falling back to uniform random over avatars.
        let mut memo_world = BattleWorld::new();
        memo_world.set_free_run_rng_seed(Some(73));
        memo_world.strict_unknown_tasks = true;
        memo_world.add_entity(Entity::new(EntityId(1), "storm", 100.0, 1000.0, true));
        memo_world.add_entity(Entity::new(EntityId(2), "a", 100.0, 1000.0, false));
        memo_world.add_entity(Entity::new(EntityId(3), "b", 100.0, 1000.0, false));
        let mut memo = Entity::new(EntityId(4), "memo", 100.0, 1000.0, false);
        memo.is_memosprite = true;
        memo_world.add_entity(memo);
        memo_world.bundle_mut().load_global_modifier_value(
            "MCommon_CTRL_Taunt",
            &json!({
                "TargetSelectRestrict": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                "TargetSelectRestrictType": "EnemySelect",
                "BehaviorFlagList": ["Taunt"]
            }),
        );
        memo_world
            .bundle_mut()
            .load_global_modifier_value("hit", &json!({}));
        memo_world
            .grant_modifier_simple("storm", "memo", "MCommon_CTRL_Taunt")
            .unwrap();

        let mut with_servant = memo_world.clone();
        with_servant.bundle_mut().load_ability_value(
            "cast",
            &json!({"OnStart": [retarget_first_hit("TauntOrRandomEnemy")]}),
        );
        with_servant.pause_retargets(true).unwrap();
        assert!(with_servant
            .execute_resumable_ability("cast", ExecutionContext::new("storm", "cast"), "OnStart")
            .unwrap()
            .is_none());
        assert_eq!(hit_targets(&with_servant, &["a", "b", "memo"]), ["memo"]);
        assert_eq!(with_servant.random_cursor(), 0);

        for task in [
            retarget_first_hit("TauntOrRandomEnemyWithoutServant"),
            direct_add_modifier("TauntOrRandomEnemyWithoutServant"),
        ] {
            let mut direct = memo_world.clone();
            direct
                .bundle_mut()
                .load_ability_value("cast", &json!({"OnStart": [task.clone()]}));
            assert!(direct
                .execute_resumable_ability(
                    "cast",
                    ExecutionContext::new("storm", "cast"),
                    "OnStart"
                )
                .unwrap()
                .is_none());
            let mut paused = memo_world.clone();
            paused
                .bundle_mut()
                .load_ability_value("cast", &json!({"OnStart": [task]}));
            paused.pause_retargets(true).unwrap();
            let mut cont = paused
                .execute_resumable_ability(
                    "cast",
                    ExecutionContext::new("storm", "cast"),
                    "OnStart",
                )
                .unwrap();
            let point = paused.pending_random().unwrap();
            let names: Vec<&str> = point.candidates.iter().map(|c| c.value.as_str()).collect();
            assert_eq!(names, ["a", "b"]);
            assert!(point.candidates.iter().all(|c| c.probability == 0.5));
            paused.resume_ability(&mut cont, &point.id, None).unwrap();
            assert!(cont.is_none());
            assert_eq!(
                hit_targets(&paused, &["a", "b", "memo"]),
                hit_targets(&direct, &["a", "b", "memo"])
            );
            assert_eq!(paused.random_events(), direct.random_events());
        }

        // Subcase B: taunter is departed / unselectable / dead while modifier still present.
        for state in ["unselectable", "departed", "dead"] {
            let mut world = BattleWorld::new();
            world.set_free_run_rng_seed(Some(89));
            world.strict_unknown_tasks = true;
            world.add_entity(Entity::new(EntityId(1), "storm", 100.0, 1000.0, true));
            world.add_entity(Entity::new(EntityId(2), "a", 100.0, 1000.0, false));
            world.add_entity(Entity::new(EntityId(3), "b", 100.0, 1000.0, false));
            world.add_entity(Entity::new(EntityId(4), "c", 100.0, 1000.0, false));
            world.bundle_mut().load_global_modifier_value(
                "KeepTaunt",
                &json!({
                    "TargetSelectRestrict": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                    "TargetSelectRestrictType": "EnemySelect",
                    "BehaviorFlagList": ["Taunt"]
                }),
            );
            world
                .bundle_mut()
                .load_global_modifier_value("hit", &json!({}));
            world
                .grant_modifier_simple("storm", "b", "KeepTaunt")
                .unwrap();
            let b = world.get_entity_mut("b").unwrap();
            match state {
                "unselectable" => b.is_unselectable = true,
                "departed" => b.is_departed = true,
                "dead" => b.current_hp = 0.0,
                _ => unreachable!(),
            }
            world.bundle_mut().load_ability_value(
                "cast",
                &json!({"OnStart": [retarget_first_hit("TauntOrRandomEnemy")]}),
            );
            world.pause_retargets(true).unwrap();
            let mut cont = world
                .execute_resumable_ability(
                    "cast",
                    ExecutionContext::new("storm", "cast"),
                    "OnStart",
                )
                .unwrap();
            let point = world.pending_random().unwrap();
            let names: Vec<&str> = point.candidates.iter().map(|c| c.value.as_str()).collect();
            assert_eq!(names, ["a", "c"], "state={state}");
            world
                .resume_ability(&mut cont, &point.id, Some("c"))
                .unwrap();
            assert!(cont.is_none());
            assert_eq!(hit_targets(&world, &["a", "b", "c"]), ["c"]);
        }
    }

    #[test]
    fn charm_bare_taunt_ambiguous_and_stochastic_restrict_fail_closed() {
        let mut cases: Vec<(&str, BattleWorld)> = Vec::new();

        let mut in_charm = setup_world(11);
        in_charm.in_charm_action = true;
        cases.push(("in_charm_action", in_charm));

        let mut charm_override = setup_world(11);
        charm_override.charm_target_override = Some("b".into());
        cases.push(("charm_target_override", charm_override));

        let mut charm_active = setup_world(11);
        charm_active.charm_active_target = Some("b".into());
        cases.push(("charm_active_target", charm_active));

        let mut charm_pending = setup_world(11);
        charm_pending.pending_charm_skill = Some(("storm".into(), vec!["b".into()]));
        cases.push(("pending_charm_skill", charm_pending));

        let mut caster_charm = setup_world(11);
        caster_charm
            .grant_modifier_simple("storm", "a", "MCommon_MindControl")
            .unwrap();
        cases.push(("caster_charm_flag", caster_charm));

        let mut bare_taunt = setup_world(11);
        bare_taunt
            .bundle_mut()
            .load_global_modifier_value("BareTaunt", &json!({"BehaviorFlagList": ["Taunt"]}));
        bare_taunt
            .grant_modifier_simple("storm", "a", "BareTaunt")
            .unwrap();
        cases.push(("bare_taunt_without_restrict", bare_taunt));

        let mut missing_spec = setup_world(11);
        missing_spec.bundle_mut().load_global_modifier_value(
            "MissingSpec",
            &json!({"TargetSelectRestrictType": "EnemySelect", "BehaviorFlagList": ["Taunt"]}),
        );
        missing_spec
            .grant_modifier_simple("storm", "a", "MissingSpec")
            .unwrap();
        cases.push(("missing_target_select_restrict", missing_spec));

        let mut multi_target = setup_world(11);
        multi_target.bundle_mut().load_global_modifier_value(
            "MultiRestrict",
            &json!({
                "TargetSelectRestrict": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllLightTeam"},
                "TargetSelectRestrictType": "EnemySelect",
                "BehaviorFlagList": ["Taunt"]
            }),
        );
        multi_target
            .grant_modifier_simple("storm", "a", "MultiRestrict")
            .unwrap();
        cases.push(("multi_target_restrict", multi_target));

        let mut dual_taunt = setup_world(11);
        dual_taunt.bundle_mut().load_global_modifier_value(
            "SecondTaunt",
            &json!({
                "TargetSelectRestrict": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                "TargetSelectRestrictType": "EnemySelect",
                "BehaviorFlagList": ["Taunt"]
            }),
        );
        dual_taunt
            .grant_modifier_simple("storm", "a", "MCommon_CTRL_Taunt")
            .unwrap();
        dual_taunt
            .grant_modifier_simple("storm", "b", "SecondTaunt")
            .unwrap();
        cases.push(("two_simultaneous_taunts", dual_taunt));

        let mut recursive_stochastic = setup_world(11);
        recursive_stochastic.bundle_mut().load_global_modifier_value(
            "RecursiveStochastic",
            &json!({
                "TargetSelectRestrict": {"$type": "RPG.GameCore.TargetAlias", "Alias": "TauntOrRandomEnemy"},
                "TargetSelectRestrictType": "EnemySelect",
                "BehaviorFlagList": ["Taunt"]
            }),
        );
        recursive_stochastic
            .grant_modifier_simple("storm", "a", "RecursiveStochastic")
            .unwrap();
        cases.push(("recursive_taunt_or_random_enemy", recursive_stochastic));

        let mut shuffle_stochastic = setup_world(11);
        shuffle_stochastic.bundle_mut().load_global_modifier_value(
            "ShuffleStochastic",
            &json!({
                "TargetSelectRestrict": {
                    "$type": "RPG.GameCore.TargetSequence",
                    "Sequence": [
                        {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllLightTeam"},
                        {"$type": "RPG.GameCore.TargetShuffle"},
                        {"$type": "RPG.GameCore.TargetTake", "Count": 1}
                    ]
                },
                "TargetSelectRestrictType": "EnemySelect",
                "BehaviorFlagList": ["Taunt"]
            }),
        );
        shuffle_stochastic
            .grant_modifier_simple("storm", "a", "ShuffleStochastic")
            .unwrap();
        cases.push(("shuffle_stochastic_restrict", shuffle_stochastic));

        let mut chance_stochastic = setup_world(11);
        chance_stochastic.bundle_mut().load_global_modifier_value(
            "ChanceStochastic",
            &json!({
                "TargetSelectRestrict": {
                    "$type": "RPG.GameCore.TargetSequence",
                    "Sequence": [
                        {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllLightTeam"},
                        {
                            "$type": "RPG.GameCore.TargetFilter",
                            "Predicate": {"$type": "RPG.GameCore.ByRandomChance", "Chance": 0.5}
                        }
                    ]
                },
                "TargetSelectRestrictType": "EnemySelect",
                "BehaviorFlagList": ["Taunt"]
            }),
        );
        chance_stochastic
            .grant_modifier_simple("storm", "a", "ChanceStochastic")
            .unwrap();
        cases.push(("by_random_chance_restrict", chance_stochastic));

        let mut unknown_type = setup_world(11);
        unknown_type.bundle_mut().load_global_modifier_value(
            "UnknownRestrictType",
            &json!({
                "TargetSelectRestrict": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                "TargetSelectRestrictType": "CustomSelect"
            }),
        );
        unknown_type
            .grant_modifier_simple("storm", "a", "UnknownRestrictType")
            .unwrap();
        cases.push(("unknown_restrict_type", unknown_type));

        for (case_name, base) in cases {
            for (path_name, task) in [
                (
                    "equivalent_single",
                    retarget_first_hit("TauntOrRandomEnemy"),
                ),
                ("direct_alias", direct_add_modifier("TauntOrRandomEnemy")),
            ] {
                let mut world = base.clone();
                world
                    .bundle_mut()
                    .load_ability_value("cast", &json!({"OnStart": [task]}));
                let err = world
                    .execute_resumable_ability(
                        "cast",
                        ExecutionContext::new("storm", "cast"),
                        "OnStart",
                    )
                    .unwrap_err();
                assert!(
                    err.contains("unresolved TauntOrRandomEnemy target override"),
                    "{case_name}/{path_name}: unexpected err {err}"
                );
                assert_eq!(
                    world.random_cursor(),
                    0,
                    "{case_name}/{path_name}: must not consume RNG"
                );
                assert!(
                    hit_targets(&world, &["a", "b", "c", "d"]).is_empty(),
                    "{case_name}/{path_name}: must not apply effects"
                );
            }
        }
    }
}
