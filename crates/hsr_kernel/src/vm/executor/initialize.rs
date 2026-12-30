//! Initialization uses the same VM stack for opening, reinforcements and nested summons.
//! Only the unvisited steps survive a draw; HP and modifier snapshots precede their hooks.
use super::{
    AbilityContinuation, BattleWorld, ExecutionContext, FxHashMap, FxHashSet, RunResult, StatType, Stop,
    SummonMonsterBlueprint,
};
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, sync::Arc};

const MAZE_BUFF_PARAM_HASHES: [i32; 5] = [462955996, 59671469, 1625755410, 866240523, -1862642832];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum InitStep {
    Create(String, bool),
    FinishCreate(String, Option<f64>),
    Ability {
        actor: String,
        name: String,
        on_add: bool,
        dynamics: FxHashMap<i32, f64>,
    },
    Stance(String),
    Event {
        event: String,
        caster: String,
        param: Option<String>,
    },
    Notify {
        uids: Arc<[u64]>,
        event: String,
        ability: String,
        param: Option<String>,
    },
    Maze {
        name: String,
        params: Vec<f64>,
        wave: bool,
    },
    FinishMaze {
        name: String,
        params: Vec<f64>,
        before: FxHashSet<u64>,
        wave_entities: Option<Vec<String>>,
    },
    FullHp(Vec<String>),
    Sync,
}

impl InitStep {
    pub(crate) fn ability(actor: &str, name: &str, on_add: bool) -> Self {
        Self::Ability {
            actor: actor.into(),
            name: name.into(),
            on_add,
            dynamics: FxHashMap::default(),
        }
    }

    pub(crate) fn maze(name: &str, params: &[f64]) -> Self {
        Self::Maze {
            name: name.into(),
            params: params.to_vec(),
            wave: false,
        }
    }

    pub(crate) fn event(event: &str, caster: &str, param: Option<&str>) -> Self {
        Self::Event {
            event: event.into(),
            caster: caster.into(),
            param: param.map(str::to_owned),
        }
    }

    pub(crate) fn monster(steps: &mut VecDeque<Self>, actor: &str, bp: &SummonMonsterBlueprint) {
        steps.push_back(Self::Create(actor.into(), true));
        Self::monster_abilities(steps, actor, bp);
    }

    pub(crate) fn monster_abilities(steps: &mut VecDeque<Self>, actor: &str, bp: &SummonMonsterBlueprint) {
        let mut stance = false;
        let mut triggered = FxHashSet::default();
        for name in &bp.ability_list {
            stance |= name.contains("StanceBreak_Action");
            if !name.is_empty()
                && !name.ends_with("_Camera")
                && !name.contains("_Camera_")
                && !name.contains("BGM")
                && !name.contains("MuteHitFly")
                && !name.contains("StanceBreak_Action")
            {
                steps.push_back(Self::ability(actor, name, true));
            }
        }
        for name in &bp.ability_list {
            if name.contains("PassiveSkillInitiate") && triggered.insert(name) {
                steps.push_back(Self::ability(actor, name, false));
            }
        }
        for name in &bp.passive_start_abilities {
            stance |= name.contains("StanceBreak_Action");
            if !name.is_empty()
                && !name.contains("BGM")
                && !name.contains("MuteHitFly")
                && !name.contains("StanceBreak_Action")
                && triggered.insert(name)
            {
                steps.push_back(Self::ability(actor, name, false));
            }
        }
        if stance {
            steps.push_back(Self::Stance(actor.into()));
        }
    }
}

impl BattleWorld {
    pub fn init_spawned_monster(&mut self, actor: &str, bp: &SummonMonsterBlueprint) -> Result<(), String> {
        self.init_spawned_monster_with_create(actor, bp, true)
    }

    pub fn init_spawned_monster_with_create(
        &mut self, actor: &str, bp: &SummonMonsterBlueprint, dispatch_create: bool,
    ) -> Result<(), String> {
        let mut steps = VecDeque::new();
        if dispatch_create {
            InitStep::monster(&mut steps, actor, bp);
        } else {
            InitStep::monster_abilities(&mut steps, actor, bp);
        }
        self.run_initialization(steps, false).map_err(Stop::error)
    }

    pub(crate) fn initialize(
        &mut self,
        steps: VecDeque<InitStep>,
        resumable: bool,
    ) -> Result<Option<AbilityContinuation>, String> {
        if self.pending_random().is_some() {
            return Err("cannot initialize while a random event is pending".into());
        }
        AbilityContinuation::from_result(self.run_initialization(steps, resumable))
    }

    pub(in crate::vm) fn run_initialization(
        &mut self,
        mut steps: VecDeque<InitStep>,
        resumable: bool,
    ) -> RunResult {
        use InitStep::*;
        while let Some(step) = steps.pop_front() {
            let mut result = match step {
                Create(actor, scale) => {
                    let hp =
                        scale.then(|| self.calculate_entity_stat(&actor, StatType::MaxHpPercent, false, None));
                    let mut ctx = ExecutionContext::new(&actor, "");
                    ctx.param_entity_id = Some(actor.clone());
                    steps.push_front(FinishCreate(actor.clone(), hp));
                    steps.push_front(InitStep::event("OnListenCharacterCreate", &actor, Some(&actor)));
                    self.run_param_flag_callback("CallBackBefore_OnListenCharacterCreate", &ctx, resumable)
                }
                FinishCreate(actor, hp) => {
                    self.attach_halos_to_new_entity(&actor)?;
                    if let Some(old) = hp {
                        let new = self.calculate_entity_stat(&actor, StatType::MaxHpPercent, false, None);
                        if new > old + 1e-6 {
                            if let Some(e) = self.get_entity_mut(&actor) {
                                e.current_hp = if old > 0.0 {
                                    (e.current_hp * (new / old)).min(new)
                                } else {
                                    new
                                };
                            }
                        }
                    }
                    Ok(())
                }
                Ability {
                    actor,
                    name,
                    on_add,
                    dynamics,
                } => {
                    if !self.bundle.abilities.contains_key(&name) {
                        continue;
                    }
                    for (&hash, &value) in &dynamics {
                        self.set_equip_dynamic(actor.clone(), name.clone(), hash, value);
                    }
                    let mut ctx = ExecutionContext::new(&actor, &name);
                    ctx.ability_target_ids = vec![actor.clone()];
                    ctx.modifier_owner_id = Some(actor);
                    ctx.local_dynamics = dynamics;
                    self.run_ability(
                        &name,
                        ctx,
                        if on_add { "OnAdd" } else { "OnStart" },
                        resumable,
                        None,
                    )
                }
                Stance(actor) => {
                    let name = "Monster_Common_PassiveSkill_StanceBreak_Action";
                    if !self.bundle.abilities.contains_key(name) {
                        continue;
                    }
                    let mut ctx = ExecutionContext::new(&actor, name);
                    ctx.ability_target_ids = vec![actor.clone()];
                    ctx.modifier_owner_id = Some(actor.clone());
                    self.run_add_modifier(
                        &actor,
                        "Local_ListenRedStance",
                        "",
                        None,
                        None,
                        None,
                        false,
                        None,
                        false,
                        FxHashMap::default(),
                        FxHashMap::default(),
                        false,
                        &ctx,
                        resumable,
                    )
                    .map(|_| ())
                }
                Event { event, caster, param } => {
                    let mut ctx = ExecutionContext::new(caster, "");
                    ctx.param_entity_id = param;
                    self.run_event(&event, None, None, &mut ctx, resumable)
                }
                Notify {
                    uids,
                    event,
                    ability,
                    param,
                } => {
                    let mut ctx = ExecutionContext::new("__LEVEL__", ability);
                    ctx.param_entity_id = param;
                    self.run_event_to_modifiers(&uids, &event, &mut ctx, resumable)
                }
                Maze { name, params, wave } => {
                    if name.is_empty() || !self.bundle.abilities.contains_key(&name) {
                        continue;
                    }
                    let mut ctx = ExecutionContext::new("__LEVEL__", &name);
                    ctx.ability_target_ids = vec!["__LEVEL__".into()];
                    ctx.modifier_owner_id = Some("__LEVEL__".into());
                    for (hash, &value) in MAZE_BUFF_PARAM_HASHES.into_iter().zip(&params) {
                        self.set_equip_dynamic("__LEVEL__".into(), name.clone(), hash, value);
                        ctx.local_dynamics.insert(hash, value);
                    }
                    let before = self
                        .modifier_engine
                        .get_owner_modifier_uids("__LEVEL__", None)
                        .into_iter()
                        .collect();
                    let wave_entities = wave.then(|| {
                        let names: Vec<_> = self
                            .entities
                            .iter()
                            .filter(|e| !e.is_countdown)
                            .map(|e| e.name.clone())
                            .collect();
                        let full = names
                            .iter()
                            .filter(|id| {
                                let hp = self.calculate_entity_stat(id, StatType::MaxHpPercent, false, None);
                                self.get_entity(id)
                                    .is_some_and(|e| e.current_hp > 0.0 && (e.current_hp - hp).abs() <= 1.0)
                            })
                            .cloned()
                            .collect();
                        steps.push_front(FullHp(full));
                        self.added_abilities.remove(&("__LEVEL__".into(), name.clone()));
                        names
                    });
                    steps.push_front(FinishMaze {
                        name: name.clone(),
                        params,
                        before,
                        wave_entities,
                    });
                    self.run_ability(&name, ctx, "OnAdd", resumable, None)
                }
                FinishMaze {
                    name,
                    params,
                    before,
                    wave_entities,
                } => {
                    let after = self.modifier_engine.get_owner_modifier_uids("__LEVEL__", None);
                    for &uid in &after {
                        if wave_entities.is_none() && before.contains(&uid) {
                            continue;
                        }
                        if let Some(m) = self
                            .modifier_engine
                            .get_modifier_mut(uid)
                            .filter(|m| m.ability_name == name)
                        {
                            m.dynamic_values
                                .extend(MAZE_BUFF_PARAM_HASHES.into_iter().zip(params.iter().copied()));
                        }
                    }
                    if let Some(names) = wave_entities {
                        let uids: Arc<[u64]> = after.into_iter().filter(|uid| !before.contains(uid)).collect();
                        if !uids.is_empty() {
                            for id in names.into_iter().rev() {
                                steps.push_front(Notify {
                                    uids: uids.clone(),
                                    event: "OnListenCharacterCreate".into(),
                                    ability: name.clone(),
                                    param: Some(id),
                                });
                            }
                        }
                    }
                    Ok(())
                }
                FullHp(names) => {
                    for name in names {
                        let max = self.calculate_entity_stat(&name, StatType::MaxHpPercent, false, None);
                        if let Some(e) = self.get_entity_mut(&name).filter(|e| max > e.current_hp) {
                            e.current_hp = max;
                        }
                    }
                    Ok(())
                }
                Sync => {
                    self.sync_views();
                    Ok(())
                }
            };
            if let Err(Stop::Paused(p)) = &mut result {
                if !steps.is_empty() {
                    p.push_init(steps);
                }
                return result;
            }
            result?;
        }
        Ok(())
    }
}
