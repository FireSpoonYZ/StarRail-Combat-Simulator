//! Player-controlled TurnInsertAction: an event skill can open a fresh control
//! choice via UseSkillOneMore without ending the insert or the enclosing turn.
use super::{ActionKind, TurnSimulator};
use crate::entity::Entity;
use crate::vm::world::BattleEventSkillMeta;

impl TurnSimulator {
    pub(super) fn is_event_selection(&self, actor: &str) -> bool {
        self.paused_insert_action.as_ref().is_some_and(|action| {
            action.actor_id == actor && action.custom_tags.iter().any(|tag| tag == "AvatarSelect")
        }) && self
            .world
            .get_entity(actor)
            .is_some_and(|e| e.is_battle_event && e.is_player_controlled && !e.is_enemy)
    }

    pub(crate) fn is_manual_assist_ultra_entity(&self, e: &Entity) -> bool {
        if !self.strict.manual_assist_ultra
            || !e.is_battle_event
            || e.is_enemy
            || e.is_countdown
            || e.is_dummy
            || e.is_stage_controller
            || e.have_action_delay
            || !e.is_player_controlled
            || e.battle_event_sub_type != "AssistEvent"
            || e.max_energy <= 0.0
        {
            return false;
        }
        let key = self
            .world
            .control_skill_mapping
            .get(&(e.name.clone(), "ControlSkill03".into()))
            .map(String::as_str)
            .unwrap_or("Skill03");
        self.world
            .battle_event_skills
            .get(&e.name)
            .and_then(|skills| skills.get(key))
            .is_some_and(|meta| {
                meta.skill_type == "Ultra"
                    && !meta.entry_ability.is_empty()
                    && matches!(meta.use_type.as_str(), "SelectEntity" | "UIButtonClick")
                    && (meta.sp_need > 0.0 || self.ultimate_energy_required(&e.name) > 0.0)
            })
    }

    pub(crate) fn is_manual_assist_ultra(&self, actor: &str) -> bool {
        self.world
            .get_entity(actor)
            .is_some_and(|e| self.is_manual_assist_ultra_entity(e))
    }

    pub(super) fn event_skill(
        &self,
        actor: &str,
        kind: ActionKind,
    ) -> Result<(String, &BattleEventSkillMeta), String> {
        let (control, default) = match kind {
            ActionKind::Basic => ("ControlSkill01", "Skill01"),
            ActionKind::Skill => ("ControlSkill02", "Skill02"),
            ActionKind::Ultimate => ("ControlSkill03", "Skill03"),
            _ => return Err(format!("{actor}: unsupported event control {kind:?}")),
        };
        let key = self
            .world
            .control_skill_mapping
            .get(&(actor.into(), control.into()))
            .map(String::as_str)
            .unwrap_or(default);
        let meta = self
            .world
            .battle_event_skills
            .get(actor)
            .and_then(|skills| skills.get(key))
            .ok_or_else(|| format!("missing event skill {actor}/{control} -> {key}"))?;
        if !self
            .world
            .bundle
            .abilities
            .contains_key(&meta.entry_ability)
        {
            return Err(format!(
                "missing event ability {actor}/{key}: {}",
                meta.entry_ability
            ));
        }
        Ok((key.to_owned(), meta))
    }

    pub(super) fn start_automatic_event_skill(
        &mut self,
        actor: &str,
        kind: ActionKind,
    ) -> Result<bool, String> {
        if !self.is_event_selection(actor) || self.paused_insert_in_hold {
            return Ok(false);
        }
        let (key, meta) = self.event_skill(actor, kind)?;
        if meta.use_type != "AutoUse" {
            return Ok(false);
        }
        // The wrapper's own TargetInfo is authoritative, not the next button's target.
        if self.world.bundle.abilities[&meta.entry_ability].target_info_type != "Caster" {
            return Err(format!("{actor}/{key}: unresolved automatic event targets"));
        }
        self.resume_paused_insert_action(kind, Some(vec![actor.into()]))
    }

    pub(crate) fn event_choice_pending(&self, actor: &str) -> Result<bool, String> {
        if !self.strict.active
            || !self.world.in_insert_action
            || !self.world.scheduler.continuous_action_hold()
            || !self
                .world
                .get_entity(actor)
                .is_some_and(|e| e.is_battle_event && e.is_player_controlled)
        {
            return Ok(false);
        }
        let Some((control, child, true)) = self
            .world
            .pending_use_skill_one_more
            .get(actor)
            .and_then(|queue| queue.first())
        else {
            return Ok(false);
        };
        let kind = match (control.as_str(), child) {
            ("ControlSkill01", None) => ActionKind::Basic,
            ("ControlSkill02", None) => ActionKind::Skill,
            _ => {
                return Err(format!(
                    "{actor}: unsupported refreshed event control {control}/{child:?}"
                ))
            }
        };
        Ok(self.event_skill(actor, kind)?.1.use_type != "AutoUse")
    }

    pub(super) fn submit_event_selection(
        &mut self,
        actor: &str,
        kind: ActionKind,
        targets: &[String],
    ) -> Result<bool, String> {
        if self.paused_insert_in_hold {
            if !self.event_choice_pending(actor)? {
                return Err(format!("{actor}: missing refreshed event action"));
            }
            self.world
                .pending_use_skill_one_more
                .get_mut(actor)
                .unwrap()
                .remove(0);
            self.world.scheduler.release_continuous_action_hold();
        }
        self.resume_paused_insert_action(kind, Some(targets.to_vec()))
    }
}
