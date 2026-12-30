use super::{
    ActionKind, Anchor, Command, Decision, ExecutionContext, Phase, Reject, TurnSimulator,
    Unavailable, Window,
};
use crate::entity::{DeathState, Entity};
use crate::vm::{
    predicates::eval_predicate, target_alias::resolve_target_type, world::BattleWorld,
};
use serde_json::Value;
use std::cell::RefCell;

impl Decision {
    pub(super) fn explain(&self, command: &Command) -> String {
        if self.confirmation.is_some() {
            return "UseSkillOneMore requires Confirm; the skill and targets are fixed".into();
        }
        if *command == Command::Confirm {
            return "no pending confirmation".into();
        }
        let Command::Cast {
            actor,
            kind,
            skill_key,
            ..
        } = command
        else {
            return "a primary or inserted action is required".into();
        };
        if let Some(reason) = self
            .unavailable
            .iter()
            .find(|r| r.actor == *actor && r.kind == *kind && r.skill_key == *skill_key)
        {
            return reason.reason.clone();
        }
        if self.legal.iter().any(|c| matches!(c, Command::Cast {actor:a,kind:k,skill_key:s,..} if a == actor && k == kind && s == skill_key)) {
            return format!("invalid targets for {actor}/{skill_key}");
        }
        format!(
            "{actor}/{skill_key} ({kind:?}) is not offered in {:?}",
            self.anchor.window
        )
    }
}

fn player(e: &Entity) -> bool {
    !e.is_enemy
        && !e.is_battle_event
        && !e.is_countdown
        && !e.is_stage_controller
        && !e.is_dummy
        && (!e.is_memosprite || e.is_player_controlled)
}

// Predicate and target evaluation can write through &BattleWorld. Roll back even on early exit.
struct Restore<'a, T>(&'a RefCell<T>, RefCell<T>);

impl<T> Drop for Restore<'_, T> {
    fn drop(&mut self) {
        self.0.swap(&self.1);
    }
}

impl TurnSimulator {
    fn probe_menu<T>(&self, run: impl FnOnce(&BattleWorld, u64) -> T) -> T {
        let w = &self.world;
        let cursor = w.random_cursor();
        // Only a valid seeded world excludes the mutable replay oracles.
        if w.free_run_rng_seed.is_none() || w.random_error().is_some() {
            return run(&w.clone(), cursor);
        }
        let _random = Restore(&w.random, w.random.clone());
        let _counts = Restore(&w.invasion_spawn_counts, w.invasion_spawn_counts.clone());
        let _targets = Restore(&w.invasion_target_cache, w.invasion_target_cache.clone());
        run(w, cursor)
    }

    fn probe_targets(&self, spec: &Value, ctx: &ExecutionContext) -> Option<Vec<String>> {
        self.probe_menu(|probe, cursor| {
            let ids = resolve_target_type(probe, Some(spec), ctx);
            (probe.random_cursor() == cursor && probe.random_error().is_none()).then_some(ids)
        })
    }

    pub(super) fn open_menu(
        &mut self,
        window: Window,
        actor: &str,
        wait: Option<Phase>,
    ) -> Result<(), String> {
        self.world.sync_views();
        let mut menu = Decision {
            anchor: Anchor {
                wave: self.world.current_wave,
                turn: self.world.current_turn_id,
                actor: actor.into(),
                spawn: self.world.get_entity(actor).map_or(0, |e| e.spawn_seq),
                action: self.action_seq,
                window,
                occurrence: self.strict.occurrence,
                source: Some(self.source_anchor(window)?),
            },
            legal: Vec::new(),
            confirmation: None,
            unavailable: Vec::new(),
        };
        if window == Window::Confirm {
            self.offer(&mut menu, actor, ActionKind::Basic)?;
            let select_entity = menu.legal.first().is_some_and(|command| {
                matches!(command, Command::Cast { skill_key, .. }
                    if self.strict.use_types.get(actor).and_then(|types| types.get(skill_key))
                        .is_some_and(|kind| kind == "SelectEntity"))
            });
            if !select_entity && menu.legal.len() != 1 {
                return Err(format!(
                    "{actor}: expected exactly one mapped UseSkillOneMore button: {menu:?}"
                ));
            }
            if !select_entity {
                menu.confirmation = menu.legal.pop();
                menu.legal.push(Command::Confirm);
            }
        } else if wait.is_none() {
            if self.is_event_selection(actor) && !self.paused_insert_in_hold {
                self.offer(
                    &mut menu,
                    actor,
                    self.paused_insert_action.as_ref().unwrap().action_kind,
                )?;
            } else {
                for kind in [ActionKind::Basic, ActionKind::Skill] {
                    self.offer(&mut menu, actor, kind)?;
                }
            }
        }
        if window != Window::Confirm && self.has_living_side(true) && self.has_living_side(false) {
            for e in self.world.entities.iter().filter(|e| player(e)) {
                self.offer(&mut menu, &e.name, ActionKind::Ultimate)?;
            }
        }
        if let Some(next) = wait {
            if menu.legal.is_empty() {
                self.strict.phase = next;
                return Ok(());
            }
            menu.legal.push(Command::Wait);
        } else if menu.legal.is_empty() {
            return Err(format!(
                "{actor} has no legal {window:?} action: {:?}",
                menu.unavailable
            ));
        }
        self.strict.occurrence += 1;
        self.strict.decision = Some(menu);
        Ok(())
    }

    fn offer(&self, menu: &mut Decision, actor: &str, kind: ActionKind) -> Result<(), String> {
        let (key, ability) = self.skill_binding(actor, kind)?;
        let mut reason = self.cast_blocker(actor, kind, &key, &ability)?;
        if reason.is_none() {
            let options = self.player_targets(actor, &key, &ability)?;
            if options.is_empty() {
                reason = Some(format!("no selectable target for {actor}/{key}"));
            }
            for targets in options {
                menu.legal.push(Command::Cast {
                    actor: actor.into(),
                    kind,
                    skill_key: key.clone(),
                    targets,
                });
            }
        }
        if let Some(reason) = reason {
            menu.unavailable.push(Unavailable {
                actor: actor.into(),
                kind,
                skill_key: key,
                reason,
            });
        }
        Ok(())
    }

    pub(crate) fn requires_confirmation(&self, actor: &str) -> Result<bool, String> {
        let (control, child, refresh) = self
            .world
            .pending_use_skill_one_more
            .get(actor)
            .and_then(|q| q.first())
            .ok_or_else(|| format!("{actor}: missing UseSkillOneMore"))?;
        let key = self
            .world
            .control_skill_mapping
            .get(&(actor.into(), control.clone()))
            .ok_or_else(|| format!("{actor}: missing UseSkillOneMore mapping for {control}"))?;
        let use_type = self
            .strict
            .use_types
            .get(actor)
            .and_then(|types| types.get(key))
            .map(String::as_str);
        match use_type {
            Some("AutoUse") => Ok(false),
            Some("SelectEntity") if control == "ControlSkill01" && child.is_none() && !refresh
                && self.skill_sets.get(actor).and_then(|ss| ss.skill_target_infos.get(key))
                    .is_some_and(|info| matches!(info["TargetType"].as_str(), Some("EnemySelect" | "AllEnemy"))) => Ok(true),
            Some("UIButtonClick") if control == "ControlSkill01" && child.is_none() && !refresh
                && self.skill_sets.get(actor).and_then(|ss| ss.skill_target_infos.get(key))
                    .is_some_and(|info| info["TargetType"] == "AllEnemy") => Ok(true),
            _ => Err(format!("{actor}: unresolved UseSkillOneMore {control}/{key} child={child:?} refresh={refresh} UseType={use_type:?}")),
        }
    }

    pub(super) fn skill_binding(
        &self,
        actor: &str,
        kind: ActionKind,
    ) -> Result<(String, String), String> {
        if self.is_event_selection(actor) {
            let (key, meta) = self.event_skill(actor, kind)?;
            return Ok((key, meta.entry_ability.clone()));
        }
        let Some(ss) = self.skill_sets.get(actor) else {
            return Err(format!("missing ActorSkillSet for {actor}"));
        };
        let (control, default, ability) = match kind {
            ActionKind::Basic => ("ControlSkill01", "Skill01", &ss.basic_ability),
            ActionKind::Skill => ("ControlSkill02", "Skill02", &ss.skill_ability),
            ActionKind::Ultimate => ("ControlSkill03", "Skill03", &ss.ult_ability),
            _ => return Err(format!("unsupported control {kind:?}")),
        };
        let key = self
            .world
            .control_skill_mapping
            .get(&(actor.into(), control.into()))
            .or_else(|| {
                if kind == ActionKind::Basic {
                    self.world.turn_control_skill_snapshot.get(actor)
                } else {
                    None
                }
            });
        if let Some(key) = key {
            let Some(entry) = ss.skill_abilities_by_key.get(key).filter(|s| !s.is_empty()) else {
                return Err(format!("missing {actor}/{control} -> {key} entry ability"));
            };
            return Ok((key.clone(), entry.clone()));
        }
        Ok((default.into(), ability.clone()))
    }

    fn cast_blocker(
        &self,
        actor: &str,
        kind: ActionKind,
        key: &str,
        ability: &str,
    ) -> Result<Option<String>, String> {
        let e = self
            .world
            .get_entity(actor)
            .ok_or_else(|| format!("missing actor {actor}"))?;
        if (!player(e) && !self.is_event_selection(actor))
            || e.removed_from_battle
            || e.is_departed
            || e.death_state() != DeathState::Alive
        {
            return Ok(Some(format!("{actor} is not an active player combatant")));
        }
        if ability.is_empty() {
            return Ok(Some(format!("{actor} has no {key} ability")));
        }
        for flag in ["DisableAction", "STAT_CTRL", "Charm"] {
            if self
                .world
                .modifier_engine
                .has_behavior_flag(actor, flag, None)
            {
                return Ok(Some(format!("{actor} has {flag}")));
            }
        }
        let types: &[&str] = match kind {
            ActionKind::Basic => &["Basic", "Normal", "ControlSkill01"],
            ActionKind::Skill => &["Skill", "BPSkill", "ControlSkill02"],
            ActionKind::Ultimate => &["Ultra", "ControlSkill03"],
            _ => return Err(format!("unsupported {kind:?}")),
        };
        if let Some(disabled) = types
            .iter()
            .find(|ty| self.has_disabled_skill_type(actor, ty))
        {
            return Ok(Some(format!("{actor}: {disabled} disabled")));
        }
        if let Some(allowed) = self.crazy_ai_valid_types(actor) {
            if !allowed.iter().any(|ty| types.contains(&ty.as_str())) {
                return Ok(Some(format!("{actor}: restricted to {allowed:?}")));
            }
        }
        if e.is_battle_event {
            return Ok(None);
        }
        let ss = &self.skill_sets[actor];
        if kind == ActionKind::Ultimate {
            if self
                .paused_insert_action
                .as_ref()
                .is_some_and(|p| !p.can_insert_ultra_skill)
            {
                return Ok(Some("current insert does not allow an ultimate".into()));
            }
            if self.pending_ult_actors.contains(actor) {
                return Ok(Some(format!("{actor}: ultimate already pending")));
            }
            let need = self.ultimate_energy_required(actor);
            if need <= 0.0 || e.energy < need - 1e-4 {
                return Ok(Some(format!(
                    "{actor}: energy {} / required {need}",
                    e.energy
                )));
            }
        } else {
            if kind == ActionKind::Skill
                && self
                    .world
                    .modifier_engine
                    .has_behavior_flag(actor, "DisableBPSkill", None)
            {
                return Ok(Some(format!("{actor}: DisableBPSkill")));
            }
            if kind == ActionKind::Skill
                && self.world.scheduler.continuous_action_hold()
                && self.world.should_stop_continuous_skill(actor)
            {
                return Ok(Some(format!("{actor}: continuous skill limit")));
            }
            let base = if kind == ActionKind::Basic {
                ss.basic_sp_delta
            } else {
                ss.skill_sp_delta
            };
            let cost = -self.resolve_sp_delta(actor, key, base);
            if !self.world.can_consume_sp_with_boost(actor, cost) {
                let extra = self
                    .world
                    .entity_boost_points
                    .get(actor)
                    .copied()
                    .unwrap_or_default();
                return Ok(Some(format!(
                    "{actor}: need {cost} BP, have {} BP + {extra} boost",
                    self.world.sp.current_sp
                )));
            }
        }
        if !self.world.bundle.abilities.contains_key(ability) {
            return Err(format!("missing {actor}/{key} ability {ability}"));
        }
        let Some(preds) = ss.skill_usable_conditions.get(key) else {
            return Ok(None);
        };
        self.probe_menu(|probe, cursor| {
            let mut ctx = ExecutionContext::new(actor, ability);
            ctx.modifier_owner_id = Some(actor.into());
            ctx.param_entity_id = Some(actor.into());
            for pred in preds {
                let ok = eval_predicate(probe, Some(pred), &ctx)
                    .map_err(|err| format!("{actor}/{key} UsableConditions: {err}"))?;
                if probe.random_cursor() != cursor || probe.random_error().is_some() {
                    return Err(format!(
                        "{actor}/{key}: stochastic UsableConditions require a random boundary"
                    ));
                }
                if !ok {
                    return Ok(Some(format!("{actor}/{key} condition failed: {pred}")));
                }
            }
            Ok(None)
        })
    }

    fn cast_targets(
        &self,
        actor: &str,
        key: &str,
        ability: &str,
    ) -> Result<Vec<Vec<String>>, String> {
        let info = if self.is_event_selection(actor) {
            let meta = &self.world.battle_event_skills[actor][key];
            match meta.use_type.as_str() {
                "SelectEntity" => meta.target_info.as_ref(),
                "UIButtonClick" => return Ok(vec![vec![]]),
                ty => return Err(format!("unsupported {actor}/{key} event UseType: {ty}")),
            }
        } else {
            self.skill_sets[actor].skill_target_infos.get(key)
        }
        .ok_or_else(|| format!("missing {actor}/{key} TargetInfo"))?;
        let ty = info["TargetType"].as_str().unwrap_or_default();
        let enemy = match ty {
            "DarkSelect" | "EnemySelect" | "AllEnemy" => true,
            "FriendSelect" | "AllTeamMember" => false,
            "Caster" => return Ok(vec![vec![actor.into()]]),
            _ => return Err(format!("unsupported {actor}/{key} TargetType: {ty}")),
        };
        let limbo = match info.get("AliveState").and_then(Value::as_str) {
            Some("AliveOrLimbo") => true,
            Some("Alive") | None => false,
            Some(unknown) => {
                return Err(format!("unsupported {actor}/{key} AliveState: {unknown}"))
            }
        };
        let filter = if let Some(spec) = info.get("TargetFilter") {
            let mut ctx = ExecutionContext::new(actor, ability);
            ctx.ability_target_ids.push(actor.into());
            Some(self.probe_targets(spec, &ctx).ok_or_else(|| {
                format!("{actor}/{key}: stochastic TargetFilter requires a random boundary")
            })?)
        } else {
            None
        };
        let mut targets: Vec<_> = self
            .world
            .entities
            .iter()
            .filter(|e| {
                e.is_enemy == enemy
                    && !e.is_departed
                    && !e.removed_from_battle
                    && !e.is_unselectable
                    && !e.is_stage_controller
                    && !e.is_countdown
                    && !e.is_battle_event
                    && !e.unselectable_by_teams.contains("TeamLight")
                    && (e.death_state() == DeathState::Alive || (limbo && e.is_alive_or_limbo()))
                    && (info["AvoidSelf"] != true || e.name != actor)
                    && !(e.is_memosprite && info["AllowFriendServant"] == "Forbidden")
                    && filter.as_ref().is_none_or(|ids| ids.contains(&e.name))
            })
            .collect();
        if ty == "AllEnemy" {
            targets.sort_by_key(|e| e.spawn_seq);
        }
        let names = targets.into_iter().map(|e| e.name.clone());
        Ok(if ty.ends_with("Select") || names.len() == 0 {
            names.map(|name| vec![name]).collect()
        } else {
            vec![names.collect()]
        })
    }

    pub(super) fn remember_control_target(&mut self, actor: &str, key: &str, targets: &[String]) {
        let held = self
            .world
            .entity_hold_turn_skills
            .get(actor)
            .is_some_and(|s| s.contains(key));
        if !held {
            self.strict.held_target.remove(actor);
            return;
        }
        if let [target] = targets {
            if let Some(e) = self.world.get_entity(target) {
                self.strict
                    .held_target
                    .insert(actor.into(), (target.clone(), e.spawn_seq));
            }
        }
    }

    fn player_targets(
        &self,
        actor: &str,
        key: &str,
        ability: &str,
    ) -> Result<Vec<Vec<String>>, String> {
        let mut options = self.cast_targets(actor, key, ability)?;
        let Some(info) = self
            .skill_sets
            .get(actor)
            .and_then(|ss| ss.skill_target_infos.get(key))
        else {
            // Battle events supply their own TargetInfo and selection conditions.
            return Ok(options);
        };
        let ty = info["TargetType"].as_str().unwrap_or_default();
        if !matches!(ty, "EnemySelect" | "FriendSelect") {
            return Ok(options);
        }
        let engine = &self.world.modifier_engine;
        let mut restricted = false;
        for &uid in engine.owner_modifier_uids_slice(actor, None) {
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
            if def.target_select_restrict_type != ty {
                continue;
            }
            let spec = def
                .target_select_restrict
                .as_ref()
                .ok_or_else(|| format!("{} missing TargetSelectRestrict for {ty}", m.name))?;
            let mut ctx = ExecutionContext::new(&m.caster_id, &m.ability_name);
            ctx.modifier_owner_id = Some(actor.into());
            ctx.modifier_uid = Some(uid);
            let ids = self.probe_targets(spec, &ctx).ok_or_else(|| {
                format!(
                    "{}: stochastic TargetSelectRestrict needs a random boundary",
                    m.name
                )
            })?;
            if restricted || ids.len() != 1 {
                return Err(format!(
                    "{}: ambiguous TargetSelectRestrict {spec}: {ids:?}",
                    m.name
                ));
            }
            options.retain(|ts| ts == &ids);
            restricted = true;
        }
        if self.world.scheduler.continuous_action_hold()
            && self
                .strict
                .use_types
                .get(actor)
                .and_then(|m| m.get(key))
                .is_some_and(|s| matches!(s.as_str(), "UIButtonClick" | "UIButtonPress"))
        {
            let valid = self
                .strict
                .held_target
                .get(actor)
                .is_some_and(|(target, spawn)| {
                    self.world
                        .get_entity(target)
                        .is_some_and(|e| e.spawn_seq == *spawn)
                        && options.len() == 1
                        && options[0].as_slice() == std::slice::from_ref(target)
                });
            if !restricted || !valid {
                return Err(format!("{actor}/{key}: held target invalid or TargetSelectRestrict removed; retargeting is unresolved"));
            }
        }
        Ok(options)
    }

    pub(super) fn check_cast(
        &self,
        actor: &str,
        kind: ActionKind,
        key: &str,
        ability: &str,
        targets: &[String],
    ) -> Result<(), Reject> {
        if kind != ActionKind::Ultimate
            && self
                .paused_insert_action
                .as_ref()
                .map(|a| a.actor_id.as_str())
                .or(self.world.current_turn_entity.as_deref())
                != Some(actor)
        {
            return Err(Reject::Illegal(format!("{actor} does not own this action")));
        }
        if let Some(reason) = self
            .cast_blocker(actor, kind, key, ability)
            .map_err(Reject::Gap)?
        {
            return Err(Reject::Illegal(reason));
        }
        if !self
            .player_targets(actor, key, ability)
            .map_err(Reject::Gap)?
            .iter()
            .any(|v| v == targets)
        {
            return Err(Reject::Illegal(format!(
                "invalid targets for {actor}/{key}"
            )));
        }
        Ok(())
    }
}
