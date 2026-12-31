//! Player-controlled TurnInsertAction: an event skill can open a fresh control
//! choice via UseSkillOneMore without ending the insert or the enclosing turn.
use super::{ActionKind, TurnSimulator};
use crate::entity::Entity;
use crate::vm::world::BattleEventSkillMeta;

impl TurnSimulator {
    pub(super) fn is_event_selection(&self, actor: &str) -> bool {
        let Some(action) = self.paused_insert_action.as_ref() else {
            return false;
        };
        if action.actor_id != actor || action.override_ability.is_some() {
            return false;
        }
        self.world.get_entity(actor).is_some_and(|e| {
            e.is_battle_event
                && e.is_player_controlled
                && !e.is_enemy
                && (action.custom_tags.iter().any(|tag| tag == "AvatarSelect")
                    || (e.battle_event_sub_type == "SelectAvatar"
                        && action.action_kind == ActionKind::Ultimate))
        })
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

#[cfg(test)]
mod tests {
    use super::super::{Advance, Command, Reject, Window};
    use super::*;
    use crate::entity::{Entity, EntityId};
    use crate::priority_table::ActionScheduleCategory;
    use crate::simulator::ActorSkillSet;
    use crate::vm::target_alias::ExecutionContext;
    use crate::vm::world::PendingInsertAction;
    use serde_json::{json, Value};

    fn strict_fixture() -> TurnSimulator {
        let mut sim = TurnSimulator::new();
        sim.world.set_free_run_rng_seed(Some(42));
        for ability in ["attack", "boost", "burst"] {
            sim.world
                .bundle_mut()
                .load_ability_json(ability, r#"{"OnStart":[]}"#)
                .unwrap();
        }
        let ally_skills = || {
            let mut ss = ActorSkillSet::ally("attack", "boost", "burst");
            for (key, ty) in [
                ("Skill01", "EnemySelect"),
                ("Skill02", "Caster"),
                ("Skill03", "AllEnemy"),
            ] {
                ss.skill_target_infos
                    .insert(key.into(), json!({"TargetType": ty}));
            }
            ss
        };
        for (id, name, spd) in [(1, "hero_a", 150.0), (2, "hero_b", 120.0)] {
            let mut ally = Entity::new(EntityId(id), name, spd, 1000.0, false);
            ally.energy = 100.0;
            ally.max_energy = 100.0;
            sim.add_entity(ally, ally_skills());
        }
        let mut sprite = Entity::new(EntityId(3), "sprite_a", 110.0, 500.0, false);
        sprite.is_memosprite = true;
        sim.add_entity(sprite, ally_skills());

        let mut departed = Entity::new(EntityId(4), "departed_c", 100.0, 1000.0, false);
        departed.is_departed = true;
        sim.add_entity(departed, ally_skills());

        let mut hidden = Entity::new(EntityId(5), "hidden_d", 100.0, 1000.0, false);
        hidden.is_unselectable = true;
        sim.add_entity(hidden, ally_skills());

        sim.add_entity(
            Entity::new(EntityId(10), "boss", 90.0, 5000.0, true),
            ActorSkillSet::enemy(vec![]),
        );
        sim
    }

    fn add_select_event(
        sim: &mut TurnSimulator,
        id: u32,
        sub_type: &str,
        player_controlled: bool,
        is_enemy: bool,
        target_info: Value,
    ) -> String {
        let name = format!("BattleEvent_{id}");
        sim.world.bundle_mut().load_ability_value(
            "pick_avatar_phase01",
            &json!({
                "TargetInfo": {"TargetType": "SkillTargetEntityList"},
                "OnStart": [{
                    "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                    "TargetType": {"Alias": "AbilityTargetEntity"},
                    "DynamicKey": {"Hash": 920023},
                    "AddValue": 1
                }]
            }),
        );
        let mut ent = Entity::new(EntityId(id), name.clone(), 1.0, 100.0, is_enemy);
        ent.avatar_id = id;
        ent.is_battle_event = true;
        ent.is_countdown = true;
        ent.have_action_delay = false;
        ent.distance_remaining = 1e12;
        ent.is_player_controlled = player_controlled;
        ent.battle_event_sub_type = sub_type.into();
        sim.world.add_entity(ent);
        sim.world.battle_event_skills.insert(
            name.clone(),
            [(
                "Skill03".to_string(),
                BattleEventSkillMeta {
                    skill_id: (id * 100 + 1) as i32,
                    entry_ability: "pick_avatar_phase01".into(),
                    skill_type: "Ultra".into(),
                    attack_type: "Ultra".into(),
                    use_type: "SelectEntity".into(),
                    target_info: Some(target_info),
                    always_auto_lock: false,
                    sp_need: 0.0,
                },
            )]
            .into_iter()
            .collect(),
        );
        name
    }

    fn enqueue_select_insert(
        sim: &mut TurnSimulator,
        event_name: &str,
        skill_type: &str,
        custom_tags: Value,
    ) {
        let mut task = json!({
            "$type": "RPG.GameCore.TurnInsertAction",
            "TargetType": {
                "$type": "RPG.GameCore.TargetFetchUniqueNameEntity",
                "UniqueName": "SelectTarget"
            },
            "SkillType": skill_type
        });
        if !custom_tags.is_null() {
            task["CustomTags"] = custom_tags;
        }
        let tasks = [
            json!({
                "$type": "RPG.GameCore.SetTargetUniqueName",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                "UniqueName": {"RawString": "SelectTarget"}
            }),
            task,
        ];
        let mut ctx = ExecutionContext::new("boss", "boss_trigger_select");
        ctx.param_entity_id = Some(event_name.into());
        sim.world.execute_tasks(&tasks, &mut ctx).unwrap();
    }

    #[test]
    fn untagged_select_avatar_light_select_opens_legal_menu_and_executes() {
        let mut sim = strict_fixture();
        let be = add_select_event(
            &mut sim,
            20023,
            "SelectAvatar",
            true,
            false,
            json!({
                "TargetType": "LightSelect",
                "TargetFilter": {
                    "$type": "RPG.GameCore.TargetAlias",
                    "Alias": "AllLightTeamIgnoreServant.RemoveCharacterChangeTarget"
                }
            }),
        );
        enqueue_select_insert(&mut sim, &be, "ControlSkill03", Value::Null);

        let Advance::Decision(menu) = sim.advance_strict(5).unwrap() else {
            panic!("expected BattleEvent_20023 Insert decision");
        };
        assert_eq!(menu.anchor.actor, be);
        assert_eq!(menu.anchor.window, Window::Insert);
        assert_eq!(
            menu.legal,
            vec![
                Command::Cast {
                    actor: be.clone(),
                    kind: ActionKind::Ultimate,
                    skill_key: "Skill03".into(),
                    targets: vec!["hero_a".into()],
                },
                Command::Cast {
                    actor: be.clone(),
                    kind: ActionKind::Ultimate,
                    skill_key: "Skill03".into(),
                    targets: vec!["hero_b".into()],
                },
            ]
        );

        // Enemy, memosprite, departed, unselectable, and self targets must be rejected.
        for bad_target in [
            "boss",
            "sprite_a",
            "departed_c",
            "hidden_d",
            "BattleEvent_20023",
        ] {
            let err = sim
                .submit_strict(
                    &menu.anchor,
                    &Command::Cast {
                        actor: be.clone(),
                        kind: ActionKind::Ultimate,
                        skill_key: "Skill03".into(),
                        targets: vec![bad_target.into()],
                    },
                )
                .unwrap_err();
            assert!(matches!(err, Reject::Illegal(_)), "{bad_target}: {err:?}");
        }

        let receipt = sim
            .submit_strict(&menu.anchor, &menu.legal[1])
            .expect("selecting hero_b must succeed");
        assert_eq!(receipt.ability.as_deref(), Some("pick_avatar_phase01"));
        assert_eq!(receipt.executed_targets, Some(vec!["hero_b".to_string()]));
        assert_eq!(receipt.bp_spent, 0);
        assert_eq!(
            sim.world.entity_dynamics.get_str("hero_b", 920023),
            Some(1.0)
        );
        assert_eq!(sim.world.entity_dynamics.get_str("hero_a", 920023), None);

        // Battle resumes cleanly into Opening and then hero_a Primary.
        let Advance::Decision(open) = sim.advance_strict(5).unwrap() else {
            panic!("expected Opening decision after select insert");
        };
        assert_eq!(open.anchor.window, Window::Opening);
        sim.submit_strict(&open.anchor, &Command::Wait).unwrap();
        let Advance::Decision(primary) = sim.advance_strict(5).unwrap() else {
            panic!("expected hero_a Primary decision");
        };
        assert_eq!(primary.anchor.actor, "hero_a");
        assert_eq!(primary.anchor.window, Window::Primary);
    }

    #[test]
    fn select_avatar_light_select_honors_forbid_servant_even_when_all_enemies_unselectable() {
        let mut sim = strict_fixture();
        sim.world.get_entity_mut("boss").unwrap().is_unselectable = true;
        let be = add_select_event(
            &mut sim,
            20018,
            "SelectAvatar",
            true,
            false,
            json!({
                "TargetType": "LightSelect",
                "AvoidSelf": true,
                "AllowFriendServant": "Forbidden"
            }),
        );
        enqueue_select_insert(&mut sim, &be, "ControlSkill03", Value::Null);

        let Advance::Decision(menu) = sim.advance_strict(5).unwrap() else {
            panic!("SelectAvatar with LightSelect must not abort when enemies are unselectable");
        };
        assert_eq!(menu.anchor.actor, be);
        assert_eq!(menu.anchor.window, Window::Insert);
        assert_eq!(menu.legal.len(), 2);
        sim.submit_strict(&menu.anchor, &menu.legal[0]).unwrap();
        assert_eq!(
            sim.world.entity_dynamics.get_str("hero_a", 920023),
            Some(1.0)
        );
    }

    #[test]
    fn event_selection_stays_fail_closed_on_unsupported_events_and_controls() {
        let make_insert =
            |actor: &str, kind: ActionKind, tags: Vec<&str>, override_ab: Option<&str>| {
                PendingInsertAction {
                    actor_id: actor.into(),
                    name: format!("{actor}_ins"),
                    action_kind: kind,
                    category: ActionScheduleCategory::ImmediateExtraTurn,
                    target_ids: Vec::new(),
                    custom_tags: tags.into_iter().map(str::to_owned).collect(),
                    active_predicate: None,
                    on_insert_abort: None,
                    pred_ctx: ExecutionContext::new(actor, ""),
                    abort_on_wave_clear: false,
                    emit_insert_events: true,
                    can_insert_ultra_skill: false,
                    override_ability: override_ab.map(|ab| (ab.into(), "Ultra".into())),
                    abort_behavior_flags: Vec::new(),
                    dynamic_values: Default::default(),
                    custom_strings: Default::default(),
                }
            };

        let mut sim = strict_fixture();
        sim.set_manual_assist_ultra(true).unwrap();
        let assist = add_select_event(
            &mut sim,
            60051,
            "AssistEvent",
            true,
            false,
            json!({"TargetType": "AllEnemy"}),
        );
        {
            let e = sim.world.get_entity_mut(&assist).unwrap();
            e.is_countdown = false;
            e.max_energy = 100.0;
            sim.world
                .battle_event_skills
                .get_mut(&assist)
                .unwrap()
                .get_mut("Skill03")
                .unwrap()
                .sp_need = 100.0;
        }
        let npc_select = add_select_event(
            &mut sim,
            20091,
            "SelectAvatar",
            false,
            false,
            json!({"TargetType": "LightSelect"}),
        );
        let enemy_select = add_select_event(
            &mut sim,
            20092,
            "SelectAvatar",
            true,
            true,
            json!({"TargetType": "LightSelect"}),
        );
        let valid_select = add_select_event(
            &mut sim,
            20023,
            "SelectAvatar",
            true,
            false,
            json!({"TargetType": "LightSelect"}),
        );

        // Manual assist ultra remains distinct from SelectAvatar.
        assert!(sim.is_manual_assist_ultra(&assist));
        assert!(!sim.is_manual_assist_ultra(&valid_select));

        // Untagged AssistEvent, non-player-controlled, enemy, wrong control kind, and prescribed override all fail closed.
        sim.paused_insert_action = Some(make_insert(&assist, ActionKind::Ultimate, vec![], None));
        assert!(!sim.is_event_selection(&assist));

        sim.paused_insert_action =
            Some(make_insert(&npc_select, ActionKind::Ultimate, vec![], None));
        assert!(!sim.is_event_selection(&npc_select));

        sim.paused_insert_action = Some(make_insert(
            &enemy_select,
            ActionKind::Ultimate,
            vec![],
            None,
        ));
        assert!(!sim.is_event_selection(&enemy_select));

        sim.paused_insert_action =
            Some(make_insert(&valid_select, ActionKind::Basic, vec![], None));
        assert!(!sim.is_event_selection(&valid_select));

        sim.paused_insert_action = Some(make_insert(
            &valid_select,
            ActionKind::Ultimate,
            vec![],
            Some("pick_avatar_phase01"),
        ));
        assert!(!sim.is_event_selection(&valid_select));

        // Valid untagged SelectAvatar ControlSkill03 AND legacy AvatarSelect-tagged insert both succeed.
        sim.paused_insert_action = Some(make_insert(
            &valid_select,
            ActionKind::Ultimate,
            vec![],
            None,
        ));
        assert!(sim.is_event_selection(&valid_select));

        sim.paused_insert_action = Some(make_insert(
            &assist,
            ActionKind::Ultimate,
            vec!["AvatarSelect"],
            None,
        ));
        assert!(sim.is_event_selection(&assist));

        // End-to-end strict advance on an untagged AssistEvent insert fails closed with missing ActorSkillSet.
        let mut fail_sim = strict_fixture();
        let bad_assist = add_select_event(
            &mut fail_sim,
            60051,
            "AssistEvent",
            true,
            false,
            json!({"TargetType": "AllEnemy"}),
        );
        enqueue_select_insert(&mut fail_sim, &bad_assist, "ControlSkill03", Value::Null);
        let err = fail_sim.advance_strict(5).unwrap_err();
        assert!(
            err.contains("missing ActorSkillSet for BattleEvent_60051"),
            "unexpected error: {err}"
        );
    }
}
