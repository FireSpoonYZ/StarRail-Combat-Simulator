//! Player-driven execution. Only the advancing side may touch the VM or scheduler;
//! querying a decision borrows the exact menu that submission will validate.
use super::{ActionKind, ExecutionContext, FxHashMap, TurnSimulator};
use crate::scheduler::InsertSource;
use crate::stage::enemy_ai::EnemyTargetTail;
use crate::stage::runner::{ControlTail, SuspendedSkill, UltimateTail};
use crate::vm::random::{RandomId, RandomPoint};
use serde::{Deserialize, Serialize};

mod battle_event;
mod menu;
pub(crate) mod scheduled;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Window {
    Opening,
    BeforeAction,
    BetweenEnemyActions,
    Primary,
    Insert,
    Continuous,
    Confirm,
    AfterAction,
    AfterTurn,
}

/// Inserts retain their enqueue site throughout the action. Child positions are
/// relative to this parent, never to the resulting item, target or mapped skill.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum SourceAnchor {
    Turn,
    Insert(Box<InsertSource>),
    Continuous {
        insert: Option<Box<InsertSource>>,
        step: u64,
    },
    Confirm {
        insert: Option<Box<InsertSource>>,
        step: u64,
        press: usize,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Anchor {
    pub wave: i32,
    pub turn: i64,
    pub actor: String,
    pub spawn: usize,
    pub action: u64,
    pub window: Window,
    pub occurrence: u64,
    /// Absent only when decoding pre-source recordings, never valid for submission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceAnchor>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Command {
    Wait,
    Confirm,
    Cast {
        actor: String,
        kind: ActionKind,
        skill_key: String,
        targets: Vec<String>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Unavailable {
    pub actor: String,
    pub kind: ActionKind,
    pub skill_key: String,
    pub reason: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    pub anchor: Anchor,
    pub legal: Vec<Command>,
    /// A mandatory button's current mapping and automatic targets, not a choice.
    pub confirmation: Option<Command>,
    pub unavailable: Vec<Unavailable>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ReceiptPhase {
    Wait,
    /// A BP listener is suspended; the requested skill has not started yet.
    BeforeSkill,
    InSkill,
    /// This input is complete, but the parent action still needs a button press.
    AwaitConfirm,
    Resolved,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Receipt {
    pub command: Command,
    pub confirmation: Option<Command>,
    pub phase: ReceiptPhase,
    /// Actual skill entry and its primary targets, not splash hits or later retargets.
    pub ability: Option<String>,
    pub executed_targets: Option<Vec<String>>,
    /// This input's immediate damage (including listeners), up to the current stop.
    pub dmg_log_start: usize,
    pub dmg_log_end: usize,
    /// Gross payment for the input itself, not the net change after skill effects.
    pub bp_spent: i32,
    pub boost_spent: i32,
    pub energy_spent: f64,
    pub bp_before: i32,
    pub bp_after: i32,
    pub energy_before: Option<f64>,
    pub energy_after: Option<f64>,
    pub action: u64,
    /// This input's VM frame finished; the same action can still need another input.
    pub completed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Reject {
    WrongAnchor,
    Illegal(String),
    Gap(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Advance {
    Decision(Decision),
    Chance(RandomPoint),
    SideEnded,
    Truncated,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
enum Phase {
    #[default]
    Start,
    ReadyEvents,
    NextEvent,
    ResetEvent,
    Opening,
    NextTurn,
    BeginAction,
    AllowAction,
    Act,
    Automatic,
    AfterAction,
    EndTurn,
    ResetTurn,
    AfterTurn,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct StrictState {
    pub(crate) active: bool,
    pub(crate) draining: bool,
    #[serde(default)]
    pub(crate) manual_assist_ultra: bool,
    phase: Phase,
    decision: Option<Decision>,
    pub(crate) skill: Option<Box<SuspendedSkill>>,
    pub(crate) enemy_target: Option<Box<EnemyTargetTail>>,
    pub(crate) confirm: Option<Box<ControlTail>>,
    pub(crate) ultimate: Option<Box<UltimateTail>>,
    pub(crate) receipt: Option<Box<Receipt>>,
    occurrence: u64,
    pub(super) insert_source: Option<(Box<InsertSource>, u64)>,
    turn_step: u64,
    actor: String,
    turn_begin: Option<Box<ExecutionContext>>,
    enemy: bool,
    ready_events: Vec<String>,
    countdown_ticks: FxHashMap<String, u64>,
    pub(crate) use_types: crate::vm::executor::Shared<FxHashMap<String, FxHashMap<String, String>>>,
    held_target: FxHashMap<String, (String, usize)>,
    gap: Option<String>,
}

impl StrictState {
    pub(crate) fn control_paused(&self) -> bool {
        self.skill.is_some() || self.confirm.is_some() || self.ultimate.is_some()
    }

    pub(super) fn begin_turn(&mut self, ctx: ExecutionContext, enemy: bool) {
        self.turn_step = 0;
        self.actor = ctx.caster_id.clone();
        self.turn_begin = Some(Box::new(ctx));
        self.enemy = enemy;
        self.draining = !enemy;
        self.phase = Phase::BeginAction;
    }

    pub(crate) fn clear_held_target(&mut self, actor: &str) {
        self.held_target.remove(actor);
    }
}

impl TurnSimulator {
    pub(crate) fn automatic_insert(
        &self,
        action: &crate::vm::world::PendingInsertAction,
    ) -> Result<Option<(ActionKind, Option<Vec<String>>)>, String> {
        let Some((entry, _)) = &action.override_ability else {
            return Ok(None);
        };
        let Some(skills) = self.world.battle_event_skills.get(&action.actor_id) else {
            return Ok(None);
        };
        let meta = skills
            .values()
            .find(|m| m.entry_ability == *entry)
            .ok_or_else(|| {
                format!(
                    "{}: missing BattleEventSkillMeta for {entry}",
                    action.actor_id
                )
            })?;
        if meta.use_type != "AutoUse" {
            return Ok(None);
        }
        let ty = meta
            .target_info
            .as_ref()
            .and_then(|info| info["TargetType"].as_str());
        let targets = match ty {
            Some("Caster") => vec![action.actor_id.clone()],
            _ if !action.target_ids.is_empty() => action.target_ids.clone(),
            _ => {
                return Err(format!(
                    "{}: unresolved AutoUse targets {ty:?} for {entry}",
                    action.actor_id
                ))
            }
        };
        Ok(Some((action.action_kind, Some(targets))))
    }

    pub fn manual_assist_ultra(&self) -> bool {
        self.strict.manual_assist_ultra
    }

    pub fn set_manual_assist_ultra(&mut self, enabled: bool) -> Result<(), String> {
        if self.strict.active {
            return Err("manual_assist_ultra must be configured before strict execution starts".into());
        }
        self.strict.manual_assist_ultra = enabled;
        Ok(())
    }

    pub(crate) fn set_skill_use_type(&mut self, actor: &str, key: &str, use_type: &str) {
        self.strict
            .use_types
            .entry(actor.into())
            .or_default()
            .insert(key.into(), use_type.into());
    }

    fn source_anchor(&self, window: Window) -> Result<SourceAnchor, String> {
        let (insert, step) = if let Some(action) = &self.paused_insert_action {
            let (source, step) = self
                .strict
                .insert_source
                .as_ref()
                .ok_or("missing insert source")?;
            let recipient = &source.site.recipient;
            if recipient.0 != action.actor_id
                || recipient.1.is_none()
                || self.world.get_entity(&action.actor_id).map(|e| e.spawn_seq) != recipient.1
            {
                return Err(format!("{}: insert recipient changed", action.actor_id));
            }
            (Some(source.clone()), *step)
        } else {
            (None, self.strict.turn_step)
        };
        Ok(match window {
            Window::Insert => SourceAnchor::Insert(insert.ok_or("missing insert parent")?),
            Window::Continuous => SourceAnchor::Continuous { insert, step },
            Window::Confirm if self.strict.ultimate.is_some() => SourceAnchor::Confirm {
                insert,
                step,
                press: self.strict.ultimate.as_ref().unwrap().one_more_steps + 1,
            },
            Window::Confirm => SourceAnchor::Confirm {
                insert,
                step: step.checked_sub(1).ok_or("missing confirmation parent")?,
                press: self
                    .strict
                    .confirm
                    .as_ref()
                    .ok_or("missing confirmation tail")?
                    .one_more_steps
                    + 1,
            },
            _ => SourceAnchor::Turn,
        })
    }

    pub fn decision(&self) -> Option<&Decision> {
        self.strict.decision.as_ref()
    }

    pub fn countdown_ticks(&self, actor: &str) -> u64 {
        self.strict.countdown_ticks.get(actor).copied().unwrap_or(0)
    }

    pub(super) fn record_countdown_tick(&mut self, actor: &str) {
        if self.strict.active {
            *self.strict.countdown_ticks.entry(actor.into()).or_default() += 1;
        }
    }

    /// Use a fresh simulation built with `defer_opening_drain` for strict execution.
    /// `max_turns` is an absolute guard, not a victory or defeat rule.
    pub fn advance_strict(&mut self, max_turns: usize) -> Result<Advance, String> {
        self.advance_strict_until(max_turns, |_| false)?
            .ok_or_else(|| "unexpected stop without a mode callback".into())
    }

    /// `None` means the caller stopped at a settled event boundary. The next
    /// phase, including an interrupted scheduler drain, is already in the clone.
    pub fn advance_strict_until(
        &mut self,
        max_turns: usize,
        mut stop: impl FnMut(&TurnSimulator) -> bool,
    ) -> Result<Option<Advance>, String> {
        loop {
            if let Some(err) = self.strict_error() {
                return Err(err);
            }
            // A suspended OnPhase1 may have advanced the level counter but not yet finished its actor tick.
            if let Some(point) = self.world.pending_random() {
                return Ok(Some(Advance::Chance(point)));
            }
            if stop(self) {
                return Ok(None);
            }
            if let Some(menu) = self.decision() {
                return Ok(Some(Advance::Decision(menu.clone())));
            }
            match self.strict_step(max_turns) {
                Ok(Some(outcome)) => return Ok(Some(outcome)),
                Ok(None) => (),
                Err(err) => {
                    let err = self.strict_error().unwrap_or(err);
                    self.strict.gap = Some(err.clone());
                    return Err(err);
                }
            }
        }
    }

    fn actor_can_act(&self, actor: &str) -> bool {
        let Some(e) = self.world.get_entity(actor) else {
            return false;
        };
        if e.removed_from_battle
            || e.is_departed
            || e.death_state() != crate::entity::DeathState::Alive
        {
            return false;
        }
        !["DisableAction", "STAT_CTRL", "Charm"].iter().any(|flag| {
            self.world
                .modifier_engine
                .has_behavior_flag(actor, flag, None)
        })
    }

    fn skill_allows_limbo(&self, actor: &str, key: &str) -> bool {
        self.skill_sets
            .get(actor)
            .and_then(|ss| ss.skill_target_infos.get(key))
            .and_then(|info| info.get("AliveState"))
            .and_then(serde_json::Value::as_str)
            == Some("AliveOrLimbo")
    }

    fn skill_is_castable(
        &self,
        actor: &str,
        kind: ActionKind,
        key: &str,
        ability: &str,
    ) -> Result<bool, String> {
        match self.check_cast(actor, kind, key, ability, &[]) {
            Ok(()) => Ok(true),
            Err(Reject::Gap(err)) => Err(err),
            Err(Reject::Illegal(reason))
                if reason == format!("invalid targets for {actor}/{key}") =>
            {
                Ok(!self.player_targets(actor, key, ability)?.is_empty())
            }
            Err(Reject::Illegal(_)) => Ok(false),
            Err(Reject::WrongAnchor) => unreachable!("check_cast never returns WrongAnchor"),
        }
    }

    pub(super) fn can_cast_paused_insert(
        &self,
        actor: &str,
        action_kind: ActionKind,
    ) -> Result<bool, String> {
        if !self.actor_can_act(actor) {
            return Ok(false);
        }
        if self.is_event_selection(actor) && !self.paused_insert_in_hold {
            let (key, meta) = self.event_skill(actor, action_kind)?;
            if meta.use_type == "AutoUse" {
                return Ok(true);
            }
            return self.skill_is_castable(actor, action_kind, &key, &meta.entry_ability);
        }
        for kind in [ActionKind::Basic, ActionKind::Skill] {
            let (key, ability) = self.skill_binding(actor, kind)?;
            if self.skill_is_castable(actor, kind, &key, &ability)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn should_abort_confirm(&self, actor: &str) -> Result<bool, String> {
        if !self.has_living_side(true) || !self.has_living_side(false) || !self.actor_can_act(actor)
        {
            return Ok(true);
        }
        if self.strict.ultimate.is_some() {
            let buttons = self.ultimate_buttons(actor)?;
            let mut any_limbo = false;
            for key in &buttons {
                let (key, ability) = self.ultimate_binding(actor, key)?;
                any_limbo |= self.skill_allows_limbo(actor, &key);
                if self.skill_is_castable(actor, ActionKind::Ultimate, &key, &ability)? {
                    return Ok(false);
                }
            }
            return Ok(!self.has_selectable_enemy(any_limbo));
        }
        let (key, ability) = self.skill_binding(actor, ActionKind::Basic)?;
        if self.skill_is_castable(actor, ActionKind::Basic, &key, &ability)? {
            return Ok(false);
        }
        Ok(!self.has_selectable_enemy(self.skill_allows_limbo(actor, &key)))
    }

    fn abort_confirm(&mut self) -> Result<(), String> {
        if let Some(tail) = self.strict.ultimate.take() {
            self.abort_ultimate_confirm(*tail)?;
        } else if let Some(tail) = self.strict.confirm.take() {
            self.abort_control_confirm(*tail)?;
        } else {
            return Ok(());
        }
        self.strict.draining = true;
        Ok(())
    }

    fn should_exit_continuous_turn(&self, actor: &str) -> Result<bool, String> {
        if !self.has_living_side(true) || !self.has_living_side(false) || !self.actor_can_act(actor)
        {
            return Ok(true);
        }
        if self.has_selectable_enemy(false) {
            return Ok(false);
        }
        for kind in [ActionKind::Basic, ActionKind::Skill] {
            let (key, ability) = self.skill_binding(actor, kind)?;
            if self.skill_is_castable(actor, kind, &key, &ability)? {
                return Ok(false);
            }
        }
        if !self.world.scheduler.fake_skill_pending_ultra {
            for e in &self.world.entities {
                let eligible = (!e.is_enemy
                    && !e.is_battle_event
                    && !e.is_countdown
                    && !e.is_stage_controller
                    && !e.is_dummy
                    && (!e.is_memosprite || e.is_player_controlled))
                    || self.is_manual_assist_ultra_entity(e);
                if !eligible {
                    continue;
                }
                let (key, ability) = self.skill_binding(&e.name, ActionKind::Ultimate)?;
                if self.skill_is_castable(&e.name, ActionKind::Ultimate, &key, &ability)? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    fn exit_continuous_turn(&mut self, actor: &str) -> Result<(), String> {
        while self.world.scheduler.continuous_action_hold() {
            self.world.scheduler.release_continuous_action_hold();
        }
        if self.world.merged_attack_scope_active {
            self.world.merged_attack_scope_active = false;
            self.world.settle_attack_boundary()?;
        }
        self.world.pending_use_skill_one_more.remove(actor);
        self.strict.held_target.remove(actor);
        self.strict.phase = Phase::EndTurn;
        self.strict.draining = true;
        Ok(())
    }

    fn should_abort_paused_insert(
        &self,
        actor: &str,
        action_kind: ActionKind,
    ) -> Result<bool, String> {
        if !self.has_living_side(true) || !self.has_living_side(false) || !self.actor_can_act(actor)
        {
            return Ok(true);
        }
        if self.has_selectable_enemy(false) {
            return Ok(false);
        }
        Ok(!self.can_cast_paused_insert(actor, action_kind)?)
    }

    fn abort_paused_insert(&mut self) -> Result<(), String> {
        let Some(action) = self.paused_insert_action.take() else {
            return Ok(());
        };
        let was_in_hold = self.paused_insert_in_hold;
        self.paused_insert_in_hold = false;
        if was_in_hold {
            while self.world.scheduler.continuous_action_hold() {
                self.world.scheduler.release_continuous_action_hold();
            }
            self.world.in_insert_action = self.paused_insert_prev_in_insert;
        }
        if self.world.merged_attack_scope_active && !self.world.scheduler.continuous_action_hold() {
            self.world.merged_attack_scope_active = false;
            self.world.settle_attack_boundary()?;
        }
        self.strict.insert_source = None;
        self.strict.held_target.remove(&action.actor_id);
        self.world
            .pending_use_skill_one_more
            .remove(&action.actor_id);
        if !was_in_hold {
            if let Some(serde_json::Value::Array(arr)) = &action.on_insert_abort {
                let mut actx = action.pred_ctx.clone();
                actx.caster_id = action.actor_id.clone();
                self.world.execute_tasks(arr, &mut actx)?;
            }
        }
        if action.emit_insert_events {
            let mut ev_ctx = ExecutionContext::new(action.actor_id.clone(), String::new());
            ev_ctx.param_entity_id = Some(action.actor_id.clone());
            ev_ctx.param_strings = action.custom_tags;
            self.world.dispatch_event(
                "OnInsertActionFinish",
                Some(&action.actor_id),
                &mut ev_ctx,
            )?;
            self.world
                .dispatch_event("OnListenInsertActionFinish", None, &mut ev_ctx)?;
        }
        self.strict.draining = true;
        Ok(())
    }

    fn strict_step(&mut self, max_turns: usize) -> Result<Option<Advance>, String> {
        use Phase::*;
        if let Some(actor) = self
            .strict
            .confirm
            .as_ref()
            .map(|t| t.action.actor.clone())
            .or_else(|| self.strict.ultimate.as_ref().map(|t| t.actor.clone()))
        {
            self.world.sync_views();
            if self.should_abort_confirm(&actor)? {
                self.abort_confirm()?;
                return Ok(None);
            }
            self.open_menu(Window::Confirm, &actor, None)?;
            return Ok(None);
        }
        if let Some(insert) = &self.paused_insert_action {
            if let Some((name, _)) = &insert.override_ability {
                return Err(format!(
                    "{}: unsupported prescribed insert {name}",
                    insert.actor_id
                ));
            }
            let actor = insert.actor_id.clone();
            let action_kind = insert.action_kind;
            self.world.sync_views();
            if self.should_abort_paused_insert(&actor, action_kind)? {
                self.abort_paused_insert()?;
                return Ok(None);
            }
            if self.start_automatic_event_skill(&actor, action_kind)? {
                return Ok(None);
            }
            let window = if self.paused_insert_in_hold {
                Window::Continuous
            } else {
                Window::Insert
            };
            self.open_menu(window, &actor, None)?;
            return Ok(None);
        }
        if self.strict.draining {
            self.strict.draining = self.drain_scheduler()? > 0
                || self.paused_insert_action.is_some()
                || self.strict.skill.is_some();
            return Ok(None);
        }
        let actor = self.strict.actor.clone();
        match self.strict.phase {
            Start => {
                if self.replay_plan.is_some()
                    || !self.enemy_target_plan.is_empty()
                    || !self.battle_event_action_plan.is_empty()
                    || !self.replay_aha_plan.is_empty()
                    || !self.enemy_attack_skip_plan.is_empty()
                    || !self.enemy_windwalk_events.is_empty()
                    || !self.enemy_windwalk_names.is_empty()
                    || self.pending_replay_assist_skill_id.is_some()
                {
                    return Err(
                        "strict execution does not accept a replay or intervention plan".into(),
                    );
                }
                self.strict.active = true;
                self.manual_pause_on_insert = true;
                self.auto_ult = false;
                self.world.auto_ult = false;
                self.start_battle(false)?;
                self.strict.phase = ReadyEvents;
                self.strict.draining = true;
            }
            ReadyEvents => {
                self.strict.ready_events = self
                    .world
                    .entities
                    .iter()
                    .rev()
                    .filter(|e| e.is_countdown && !e.is_dummy && e.distance_remaining <= 1e-6)
                    .map(|e| e.name.clone())
                    .collect();
                self.strict.phase = NextEvent;
            }
            NextEvent => {
                if let Some(name) = self.strict.ready_events.pop() {
                    let mut ctx = ExecutionContext::new(&name, "");
                    ctx.param_entity_id = Some(name.clone());
                    self.world
                        .dispatch_event("OnPhase1", Some(&name), &mut ctx)?;
                    self.record_countdown_tick(&name);
                    self.strict.actor = name;
                    self.strict.phase = ResetEvent;
                    self.strict.draining = true;
                } else {
                    self.strict.phase = Opening;
                }
            }
            ResetEvent => {
                if let Some(e) = self.world.get_entity_mut(&actor) {
                    e.distance_remaining = 10000.0;
                }
                self.strict.phase = NextEvent;
            }
            Opening => self.open_menu(Window::Opening, "__LEVEL__", Some(NextTurn))?,
            NextTurn => {
                if self.can_transition_wave() {
                    // Only this root can yield without dropping an enclosing scheduler drain.
                    self.begin_next_wave(true)?;
                    return Ok(None);
                }
                if !self.has_living_side(true) || !self.has_living_side(false) {
                    return Ok(Some(Advance::SideEnded));
                }
                if self.world.current_turn_id.max(0) as usize >= max_turns {
                    return Ok(Some(Advance::Truncated));
                }
                let before = (self.world.current_turn_id, self.world.current_av);
                self.advance_to_next_turn()?;
                if (self.world.current_turn_id, self.world.current_av) == before {
                    return Err("no advancing actor while both sides are alive".into());
                }
            }
            BeginAction => {
                let mut ctx = self
                    .strict
                    .turn_begin
                    .take()
                    .ok_or("missing turn-begin context")?;
                self.begin_action_phase(&actor, &mut ctx)?;
                self.strict.turn_begin = Some(ctx);
                self.strict.draining = !self.strict.enemy;
                self.strict.phase = AllowAction;
            }
            AllowAction => {
                let mut ctx = self
                    .strict
                    .turn_begin
                    .take()
                    .ok_or("missing action-phase context")?;
                self.allow_turn_action(&actor, &mut ctx)?;
                self.strict.draining = !self.strict.enemy;
                self.strict.phase = Act;
            }
            Act => {
                if self.world.current_turn_entity.is_none() {
                    self.strict.phase = NextTurn;
                    return Ok(None);
                }
                let e = self
                    .world
                    .get_entity(&actor)
                    .ok_or_else(|| format!("missing actor {actor}"))?;
                let actor_alive_on_field = e.death_state() == crate::entity::DeathState::Alive
                    && !e.is_departed
                    && !e.removed_from_battle;
                let forced = e.is_enemy
                    || e.is_countdown
                    || e.is_dummy
                    || e.is_battle_event
                    || (e.is_memosprite && !e.is_player_controlled)
                    || e.skip_current_turn
                    || !actor_alive_on_field
                    || self
                        .world
                        .modifier_engine
                        .has_behavior_flag(&actor, "DisableAction", None)
                    || self
                        .world
                        .modifier_engine
                        .has_behavior_flag(&actor, "Charm", None)
                    || self
                        .world
                        .modifier_engine
                        .has_behavior_flag(&actor, "STAT_Crazy", None)
                    || !self.has_living_side(true);
                if forced {
                    if self.world.scheduler.continuous_action_hold()
                        && (!self.has_living_side(true)
                            || !self.has_living_side(false)
                            || !actor_alive_on_field
                            || (!self.world.modifier_engine.has_behavior_flag(
                                &actor,
                                "STAT_Crazy",
                                None,
                            ) && !self.actor_can_act(&actor)))
                    {
                        self.exit_continuous_turn(&actor)?;
                        return Ok(None);
                    }
                    self.open_menu(Window::BeforeAction, &actor, Some(Automatic))?;
                } else if self.world.scheduler.continuous_action_hold() {
                    self.world.sync_views();
                    if self.should_exit_continuous_turn(&actor)? {
                        self.exit_continuous_turn(&actor)?;
                        return Ok(None);
                    }
                    self.open_menu(Window::Continuous, &actor, None)?;
                } else {
                    self.open_menu(Window::Primary, &actor, None)?;
                }
            }
            Automatic => {
                if self
                    .world
                    .modifier_engine
                    .has_behavior_flag(&actor, "STAT_Crazy", None)
                {
                    self.unresolved_forced_attack(&actor)?;
                }
                self.execute_current_turn(None, None)?;
                self.strict.phase = AfterAction;
                self.strict.draining = true;
            }
            AfterAction => {
                if self.enemy_sub_action_pending(&actor) {
                    self.open_menu(Window::BetweenEnemyActions, &actor, Some(Automatic))?;
                } else if self.world.scheduler.continuous_action_hold() {
                    self.strict.phase = Act;
                } else {
                    self.open_menu(Window::AfterAction, &actor, Some(EndTurn))?;
                }
            }
            EndTurn => {
                self.strict.draining = self.begin_turn_end(&actor, true)?;
                self.strict.phase = ResetTurn;
            }
            ResetTurn => {
                self.finish_turn_end(&actor)?;
                if !self.world.scheduler.continuous_action_hold() {
                    self.trigger_auto_use_ultra_skills()?;
                    self.strict.draining = true;
                }
                self.strict.phase = AfterTurn;
            }
            AfterTurn => self.open_menu(Window::AfterTurn, &actor, Some(NextTurn))?,
        }
        Ok(None)
    }

    fn unresolved_forced_attack(&self, actor: &str) -> Result<(), String> {
        use crate::vm::target_alias::resolve_target_alias;
        use serde_json::json;

        let engine = &self.world.modifier_engine;
        let sources: Vec<_> = engine
            .owner_modifier_uids_slice(actor, None)
            .iter()
            .filter_map(|&uid| engine.get_modifier(uid))
            .filter(|m| !m.destroyed && m.behavior_flags.contains("STAT_Crazy"))
            .map(|m| json!({"modifier":m.name,"caster":m.caster_id,"ability":m.ability_name}))
            .collect();
        let bindings = [ActionKind::Basic, ActionKind::Skill].map(|kind| {
            match self.skill_binding(actor, kind) {
                Ok((key, ability)) => json!({"kind":kind,"skill":key,"ability":ability,
                    "target_info":self.skill_sets.get(actor).and_then(|s| s.skill_target_infos.get(&key))}),
                Err(error) => json!({"kind":kind,"error":error}),
            }
        });
        // 4.8 StatusConfig 30020029 says random enemy, not which skill or weighting.
        let ctx = ExecutionContext::new(actor, "");
        let pool = resolve_target_alias(&self.world, "AllEnemy", &ctx);
        let candidates = self.world.target_candidates(&ctx, &pool)?;
        Err(self.world.unresolved_ai_target(
            &ctx, "", "STAT_Crazy", &json!({"sources":sources,"bindings":bindings,"initial_pool":"AllEnemy"}),
            candidates, "forced attack skill selection, final target eligibility and random target distribution",
        ))
    }

    fn strict_error(&self) -> Option<String> {
        self.world
            .first_task_error()
            .map(str::to_owned)
            .or_else(|| self.strict.gap.clone())
            .or_else(|| self.world.random_error())
    }

    pub fn submit_strict(&mut self, anchor: &Anchor, command: &Command) -> Result<Receipt, Reject> {
        if let Some(err) = self.strict_error() {
            return Err(Reject::Gap(err));
        }
        let decision = self.decision().ok_or(Reject::WrongAnchor)?;
        if anchor.source.is_none() || &decision.anchor != anchor {
            return Err(Reject::WrongAnchor);
        }
        if !decision.legal.contains(command) {
            return Err(Reject::Illegal(decision.explain(command)));
        }
        let confirmation = decision.confirmation.clone();
        let mut receipt = Receipt {
            command: command.clone(),
            confirmation: confirmation.clone(),
            phase: ReceiptPhase::Wait,
            ability: None,
            executed_targets: None,
            dmg_log_start: self.world.damage_log.len(),
            dmg_log_end: self.world.damage_log.len(),
            bp_spent: 0,
            boost_spent: 0,
            energy_spent: 0.,
            bp_before: self.world.sp.current_sp,
            bp_after: self.world.sp.current_sp,
            energy_before: None,
            energy_after: None,
            action: self.action_seq,
            completed: true,
        };
        if let Command::Cast {
            actor,
            kind,
            skill_key,
            targets,
        } = confirmation.as_ref().unwrap_or(command)
        {
            let (key, ability) = if self.strict.ultimate.is_some() {
                self.ultimate_binding(actor, skill_key).map_err(Reject::Gap)?
            } else {
                self.skill_binding(actor, *kind).map_err(Reject::Gap)?
            };
            if key != *skill_key {
                return Err(Reject::Illegal(format!("skill mapping changed to {key}")));
            }
            self.check_cast(actor, *kind, &key, &ability, targets)?;
            if anchor.window != Window::Confirm
                && (*kind != ActionKind::Ultimate || self.is_event_selection(actor))
            {
                if let Some((_, step)) = &mut self.strict.insert_source {
                    *step += 1;
                } else {
                    self.strict.turn_step += 1;
                }
                if *kind != ActionKind::Ultimate {
                    self.remember_control_target(actor, &key, targets);
                }
            }
            receipt.energy_before = self.world.get_entity(actor).map(|e| e.energy);
            self.strict.receipt = Some(Box::new(receipt));
            let result = if self.strict.ultimate.is_some() {
                self.confirm_ultimate_skill(actor, &key, &ability, targets)
            } else if anchor.window == Window::Confirm {
                self.confirm_control_skill(actor, &key, &ability, targets)
            } else if self.is_event_selection(actor) {
                self.submit_event_selection(actor, *kind, targets)
            } else if *kind == ActionKind::Ultimate {
                self.execute_validated_ultimate(actor, Some(targets.clone()))
            } else if self.paused_insert_action.is_some() {
                self.resume_paused_insert_action(*kind, Some(targets.clone()))
            } else {
                self.strict.phase = Phase::AfterAction;
                self.execute_strict_primary(actor, *kind, targets.clone())
            };
            let err = self.strict_error().or_else(|| match result {
                Err(err) => Some(err),
                Ok(false) => Some(format!("{actor}/{key} was not executed")),
                Ok(true) => None,
            });
            if let Some(err) = err {
                self.strict.gap = Some(err.clone());
                self.strict.decision = None;
                self.strict.receipt = None;
                return Err(Reject::Gap(err));
            }
            self.strict.draining = true;
            receipt = self.update_receipt().expect("accepted player input");
        } else {
            self.strict.phase = match anchor.window {
                Window::Opening | Window::AfterTurn => Phase::NextTurn,
                Window::BeforeAction | Window::BetweenEnemyActions => Phase::Automatic,
                Window::AfterAction => Phase::EndTurn,
                _ => return Err(Reject::Illegal("required action cannot wait".into())),
            };
        }
        self.strict.decision = None;
        Ok(receipt)
    }

    /// Continue the live VM and skill tails. `None` chooses the natural branch;
    /// automatic actions have no associated player receipt.
    pub fn resume_strict(
        &mut self,
        id: &RandomId,
        choice: Option<&str>,
    ) -> Result<Option<Receipt>, Reject> {
        if let Some(err) = self.strict_error() {
            return Err(Reject::Gap(err));
        }
        let point = self.world.pending_random().ok_or(Reject::WrongAnchor)?;
        if &point.id != id {
            return Err(Reject::WrongAnchor);
        }
        let result = if self.strict.enemy_target.as_deref().is_some_and(EnemyTargetTail::is_selector) {
            let index = self.world.resolve_random(id, choice).map_err(Reject::Illegal)?;
            let tail = self.strict.enemy_target.take().unwrap();
            self.resume_enemy_selector(*tail, index)
        } else if self.strict.enemy_target.is_some() {
            let targets = self
                .world
                .resolve_enemy_target(id, choice)
                .map_err(Reject::Illegal)?;
            let tail = self.strict.enemy_target.take().unwrap();
            self.resume_enemy_target(*tail, targets)
        } else {
            let mut skill = self
                .strict
                .skill
                .take()
                .ok_or_else(|| Reject::Gap("missing suspended skill".into()))?;
            let result = self.world.resume_with_context(&mut skill.ability, id, choice);
            if skill.ability.is_some() {
                self.strict.skill = Some(skill);
                result.map_err(Reject::Illegal)?;
                Ok(())
            } else {
                self.finish_suspended_skill(*skill, result)
            }
        };
        if let Err(err) = result {
            let err = self.strict_error().unwrap_or(err);
            self.strict.gap = Some(err.clone());
            return Err(Reject::Gap(err));
        }
        if let Some(err) = self.strict_error() {
            return Err(Reject::Gap(err));
        }
        Ok(self.update_receipt())
    }

    fn update_receipt(&mut self) -> Option<Receipt> {
        let mut receipt = self.strict.receipt.take()?;
        if let Command::Cast { actor, .. } =
            receipt.confirmation.as_ref().unwrap_or(&receipt.command)
        {
            receipt.energy_after = self.world.get_entity(actor).map(|e| e.energy);
        }
        receipt.bp_after = self.world.sp.current_sp;
        receipt.dmg_log_end = self.world.damage_log.len();
        receipt.action = self.action_seq;
        receipt.completed = self.strict.skill.is_none();
        receipt.phase = if !receipt.completed {
            if receipt.ability.is_none() {
                ReceiptPhase::BeforeSkill
            } else {
                ReceiptPhase::InSkill
            }
        } else if self.strict.confirm.is_some() || self.strict.ultimate.is_some() {
            ReceiptPhase::AwaitConfirm
        } else {
            ReceiptPhase::Resolved
        };
        if !receipt.completed {
            self.strict.receipt = Some(receipt.clone());
        }
        Some(*receipt)
    }
}

#[cfg(test)]
mod tests;
