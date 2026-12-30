//! Scheduler payloads have been popped by the time an ability can pause. Store
//! their unpaid energy, listener, log and elation-slot tails alongside the VM.
use crate::simulator::{TurnEventRecord, TurnSimulator};
use crate::stage::runner::SkillEnergy;
use crate::vm::executor::PendingElationUnit;
use crate::vm::target_alias::ExecutionContext;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct InsertTail {
    pub(crate) actor_name: String,
    pub(crate) ability_name: String,
    pub(crate) skill_type: String,
    pub(crate) priority_key: Option<String>,
    pub(crate) energy: SkillEnergy,
    pub(crate) dmg_before: usize,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct ElationInsert {
    pub(crate) prev_ov: f64,
    pub(crate) prev_dyns: Vec<(i32, Option<f64>)>,
    pub(crate) param_strings: Vec<String>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct ElationTail {
    pub(crate) unit: PendingElationUnit,
    dmg_before: usize,
    prev_sp_base: Option<f64>,
    insert: Option<ElationInsert>,
}

impl TurnSimulator {
    pub(crate) fn finish_insert_ability(
        &mut self,
        tail: InsertTail,
        result: Result<(), String>,
        resumable: bool,
    ) -> Result<(), String> {
        let InsertTail {
            actor_name,
            ability_name,
            skill_type,
            priority_key,
            energy,
            dmg_before,
        } = tail;
        self.finish_skill_energy(&actor_name, energy, result)?;
        self.sync_newly_summoned_enemies();
        self.sync_newly_summoned_servants();
        let mut fin_ctx = ExecutionContext::new(actor_name.clone(), ability_name.clone());
        fin_ctx.param_entity_id = Some(actor_name.clone());
        if !ability_name.is_empty() {
            fin_ctx.param_strings.push(ability_name.clone());
        }
        self.world
            .dispatch_event("OnInsertAbilityFinish", Some(&actor_name), &mut fin_ctx)?;
        self.world
            .dispatch_event("OnListenInsertAbilityFinish", None, &mut fin_ctx)?;
        self.world
            .dispatch_event("OnListenInsertActionFinish", None, &mut fin_ctx)?;
        let mut settle_ctx = ExecutionContext::new(actor_name.clone(), ability_name.clone());
        settle_ctx.param_entity_id = Some(actor_name.clone());
        settle_ctx
            .param_flags
            .push("CallBack_SettleSkillOrInsertAbility".to_string());
        self.world
            .dispatch_event("CheckParamFlagCallBack", None, &mut settle_ctx)?;
        if let Some(frame) = self.run_deathrattle_completion(&actor_name, priority_key.as_deref(), resumable)? {
            self.suspend_insert_log(frame, actor_name, ability_name, skill_type, dmg_before);
        } else {
            self.log_scheduled_action(actor_name, ability_name, skill_type, dmg_before);
        }
        Ok(())
    }

    pub(crate) fn run_elation_unit(
        &mut self,
        unit: PendingElationUnit,
        targets: Vec<String>,
        dmg_before: usize,
        insert: Option<ElationInsert>,
        resumable: bool,
    ) -> Result<(), String> {
        let prev_sp_base = self.world.active_skill_sp_base;
        if unit.sp_base > 0.0 {
            self.world.active_skill_sp_base = Some(unit.sp_base);
            self.world.skill_sp_ratio_granted = false;
            self.world.skill_sp_explicit_modify_granted = false;
        }
        let result = self.execute_skill_frame_with_ctx(
            &unit.tid,
            &unit.entry_ab,
            &unit.sk_name,
            targets,
            "Elation",
            &unit.attack_type,
            false,
            None,
            None,
            resumable,
        );
        let tail = ElationTail {
            unit,
            dmg_before,
            prev_sp_base,
            insert,
        };
        if let Ok(Some((ability, frame))) = result {
            self.suspend_elation(ability, frame, tail);
            return Ok(());
        }
        self.finish_elation_unit(tail, result.map(|_| ()))
    }

    pub(crate) fn finish_elation_unit(
        &mut self,
        tail: ElationTail,
        result: Result<(), String>,
    ) -> Result<(), String> {
        let ElationTail {
            unit,
            dmg_before,
            prev_sp_base,
            insert,
        } = tail;
        if unit.sp_base > 0.0 {
            self.world.active_skill_sp_base = prev_sp_base;
        }
        let regular = insert.is_none();
        if let Some(insert) = insert {
            self.world.elation_time_override_points = insert.prev_ov;
            for (kh, prev_opt) in insert.prev_dyns {
                if let Some(pv) = prev_opt {
                    self.world.entity_dynamics.insert_str(&unit.tid, kh, pv);
                } else {
                    self.world.entity_dynamics.remove_str(&unit.tid, kh);
                }
            }
            result?;
            let mut fin_ctx = ExecutionContext::new(unit.tid.clone(), unit.entry_ab.clone());
            fin_ctx.param_entity_id = Some(unit.tid.clone());
            fin_ctx.param_strings = insert.param_strings;
            if !unit.entry_ab.is_empty() && !fin_ctx.param_strings.contains(&unit.entry_ab) {
                fin_ctx.param_strings.push(unit.entry_ab.clone());
            }
            self.world
                .dispatch_event("OnInsertAbilityFinish", Some(&unit.tid), &mut fin_ctx)?;
            self.world
                .dispatch_event("OnInsertActionFinish", Some(&unit.tid), &mut fin_ctx)?;
            self.world
                .dispatch_event("OnListenInsertAbilityFinish", None, &mut fin_ctx)?;
            self.world
                .dispatch_event("OnListenInsertActionFinish", None, &mut fin_ctx)?;
            let mut settle_ctx = ExecutionContext::new(unit.tid.clone(), unit.entry_ab.clone());
            settle_ctx.param_entity_id = Some(unit.tid.clone());
            settle_ctx
                .param_flags
                .push("CallBack_SettleSkillOrInsertAbility".to_string());
            self.world
                .dispatch_event("CheckParamFlagCallBack", None, &mut settle_ctx)?;
        } else {
            result?;
        }
        self.log_scheduled_action(unit.tid, unit.entry_ab, "Elation".into(), dmg_before);
        if regular {
            self.finish_elation_slot()?;
        }
        Ok(())
    }

    pub(crate) fn finish_elation_slot(&mut self) -> Result<(), String> {
        self.world.elation_time_remaining = self.world.elation_time_remaining.saturating_sub(1);
        if self.world.elation_time_remaining == 0 {
            self.world.trigger_elation_wait_end()?;
        }
        Ok(())
    }

    pub(crate) fn log_scheduled_action(
        &mut self,
        actor_name: String,
        ability_name: String,
        skill_type: String,
        dmg_before: usize,
    ) {
        if self.world.score_only {
            self.record_turn_score(&actor_name, &skill_type, None);
        } else {
            let dmg_dealt: f64 = self
                .world
                .damage_log
                .iter_from(dmg_before)
                .map(|r| r.breakdown.final_damage)
                .sum();
            let mut logged_targets: Vec<String> = Vec::new();
            for r in self.world.damage_log.iter_from(dmg_before) {
                if !logged_targets.contains(&r.target_id) {
                    logged_targets.push(r.target_id.clone());
                }
            }
            self.turn_log.push(TurnEventRecord {
                turn_id: self.world.current_turn_id,
                action_seq: self.action_seq,
                wave: self.world.current_wave,
                av: self.world.current_av,
                cycle: self.current_cycle(),
                actor_name,
                action_kind: skill_type,
                ability_name,
                sp_after: self.world.sp.current_sp,
                damage_dealt: dmg_dealt,
                targets: logged_targets,
                action_tags: if self.world.track_action_tags {
                    std::mem::take(&mut self.world.action_template_tags)
                } else {
                    Vec::new()
                },
                dmg_log_start: dmg_before,
                dmg_log_end: self.world.damage_log.len(),
            });
        }
    }
}
