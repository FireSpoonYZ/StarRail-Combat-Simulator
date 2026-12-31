//! Isolated acceptance tests for Phase 2 Category 5
//! (`missing final-phase OnListenCharacterDie for enemy or part`).
//!
//! All expected behaviors and assertions are derived strictly from raw TBGD 4.8.0
//! configs (`target/tbg-480`) and existing public kernel/data contracts:
//!   - 5A: Out-of-attack `TriggerStanceCountDown` lethal settlement
//!         (`Monster_W3_Sam_00_TriggerBreak` `OnListenTurnEnd`, Gepard/Ice Edge `OnDestroy`),
//!         Cocolia P1->P2 `Endurance` `0 HP` `SetDieImmediately`+`ForceKill(CasterSummoner)`
//!         handoff (`Monster_W1_CocoliaP1_00_IF_02_Ability.json`,
//!         `Monster_W1_CocoliaP2_00_IF_02_Ability.json`), and `Deathrattle` limbo `ForceKill`
//!         (`Monster_W4_Unicorn_01_Ability.json` + `Monster_SW_Minion01_03_Ability.json`)
//!   - 5B: `ConstructBodyPart` owner-death teardown of alive parts, idempotent
//!         `OnListenCharacterDie` + `OnTriggerDeath` killer credit, and direct-vs-paused
//!         continuation parity when `OnListenCharacterDie` suspends on a random draw
//!   - 5C: Phase-2 tagged single-phase body parts (`Monster_AML_Boss_00_Part{1,2,3}_Config_IF`
//!         with `max_phase=1`, `SetMonsterPhase(PhaseNum=2)`) settling cleanly while keeping
//!         strict fail-closed anti-masking guards on multi-phase premature death, missing
//!         `OnListenCharacterDie`, pending limbo, missing `final_wave` monsters, and invalid
//!         phase metadata.
//!
//! Zero blind-test configs, builds, or seeds from `setup.json` are referenced.

use hsr_data::{
    stage::{ChallengeMode, ChallengeRules, PeakRules, PeakTier},
    AbilityIndex, GameDataLoader,
};
use hsr_kernel::{
    axis::{
        session::{replay_axis, Boundary, Outcome, Session, Step},
        Avatar, BattleInput, ChallengeOptions, Endgame, Training,
    },
    builder::{build_battle, BattleSetupSpec, TeamMemberSetup},
    entity::{DeathState, Entity, EntityId},
    expr::dotnet_hash,
    priority_table::ActionKind,
    simulator::{
        strict::{Advance, Command, Decision},
        ActorSkillSet, TurnSimulator,
    },
    stage::modes::{ChallengeJudge, NativeOutcome, PeakJudge},
    vm::{
        executor::SummonMonsterBlueprint,
        random::RandomKind,
        target_alias::{resolve_target_alias, ExecutionContext},
    },
};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::{json, Value};
use std::path::PathBuf;

// ---------------------------------------------------------------------------
// Shared synthetic & real-data helpers
// ---------------------------------------------------------------------------

fn resolve_tbgd_root() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("HSR_AXIS_DATA") {
        let pb = PathBuf::from(p);
        if pb.join("ExcelOutput").exists() {
            return Some(pb);
        }
    }
    let fallback = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480");
    if fallback.join("ExcelOutput").exists() {
        return Some(fallback);
    }
    None
}

fn non_blind_avatar(id: i64, light_cone_id: i64) -> Avatar {
    Avatar {
        id,
        level: 80,
        promotion: Some(6),
        rank: 0,
        skill_tree: None,
        light_cone_id,
        light_cone_instance_id: None,
        light_cone_level: 80,
        light_cone_promotion: Some(6),
        light_cone_rank: 1,
        initial_energy_ratio: 0.5,
        apply_trace_stat_bonuses: true,
        relics: Vec::new(),
    }
}

fn starter_team() -> Vec<Avatar> {
    vec![
        non_blind_avatar(1001, 20003), // March 7th
        non_blind_avatar(1002, 20000), // Dan Heng
        non_blind_avatar(1009, 20005), // Asta
        non_blind_avatar(1105, 20001), // Natasha
    ]
}

fn starter_setup_team() -> Vec<TeamMemberSetup> {
    let mk = |avatar_id: i64, lc: i64| TeamMemberSetup {
        avatar_id,
        name: format!("UID_{avatar_id}"),
        level: 80,
        promotion: Some(6),
        light_cone_id: Some(lc),
        light_cone_level: 80,
        light_cone_promotion: Some(6),
        light_cone_superimposition: 1,
        ..TeamMemberSetup::default()
    };
    vec![
        mk(1001, 20003),
        mk(1002, 20000),
        mk(1009, 20005),
        mk(1105, 20001),
    ]
}

fn pick_active_command(menu: &Decision) -> Step {
    if let Some(confirm) = menu.legal.iter().find(|c| matches!(c, Command::Confirm)) {
        return Step {
            anchor: menu.anchor.clone(),
            command: confirm.clone(),
        };
    }
    if let Some(ult) = menu.legal.iter().find(|c| {
        matches!(
            c,
            Command::Cast {
                kind: ActionKind::Ultimate,
                ..
            }
        )
    }) {
        return Step {
            anchor: menu.anchor.clone(),
            command: ult.clone(),
        };
    }
    if let Some(wait) = menu.legal.iter().find(|c| matches!(c, Command::Wait)) {
        return Step {
            anchor: menu.anchor.clone(),
            command: wait.clone(),
        };
    }
    if let Some(skill) = menu.legal.iter().find(|c| {
        matches!(
            c,
            Command::Cast {
                kind: ActionKind::Skill,
                ..
            }
        )
    }) {
        return Step {
            anchor: menu.anchor.clone(),
            command: skill.clone(),
        };
    }
    let cmd = menu
        .legal
        .iter()
        .find(|c| {
            matches!(
                c,
                Command::Cast {
                    kind: ActionKind::Basic,
                    ..
                }
            )
        })
        .unwrap_or(&menu.legal[0])
        .clone();
    Step {
        anchor: menu.anchor.clone(),
        command: cmd,
    }
}

fn ensure_synthetic_countdown(sim: &mut TurnSimulator, event_id: u32) {
    let name = format!("BattleEvent_{event_id}");
    if sim.world.get_entity(&name).is_none() {
        let mut ev = Entity::new(EntityId(99001), &name, 100.0, 1000.0, false);
        ev.avatar_id = event_id;
        ev.is_battle_event = true;
        ev.is_countdown = true;
        ev.is_unselectable = true;
        ev.battle_event_sub_type = "BattleVersusBarWarningEvent".to_string();
        sim.world.add_entity(ev);
    }
}

fn init_challenge_clock(sim: &mut TurnSimulator, stage_id: i64, judge: &ChallengeJudge) {
    sim.world.native_challenge = true;
    sim.world.stage_id = stage_id as i32;
    sim.world.challenge_turn_limit = judge.remaining_turn_limit().unwrap();
    if stage_id == 990501 {
        sim.world.is_infinite_wave = false;
        ensure_synthetic_countdown(sim, 99001);
    }
}

fn init_peak_clock(sim: &mut TurnSimulator, stage_id: i64, cycle_limit: u32) {
    sim.world.native_challenge = true;
    sim.world.stage_id = stage_id as i32;
    sim.world.challenge_turn_limit = Some(cycle_limit);
    if stage_id == 990502 {
        sim.world.is_infinite_wave = true;
        ensure_synthetic_countdown(sim, 99001);
    }
}

fn synthetic_challenge_judge(final_wave: Vec<(i64, usize)>) -> ChallengeJudge {
    let rules = ChallengeRules {
        mode: ChallengeMode::MemoryOfChaos,
        stage_id: 990501,
        maze_id: 990501,
        group_id: 9905,
        node: 1,
        stage_ids: vec![990501],
        node_wave_counts: vec![1],
        cycle_limit: Some(30),
        battle_event_id: Some(99001),
        environment_buff_id: 0,
        selectable_buff_ids: Vec::new(),
        node_buffs: Vec::new(),
        targets: Vec::new(),
        tierce_target: None,
        wave_count: 1,
        final_wave,
        scoring: None,
    };
    ChallengeJudge::new(rules, None, &[]).expect("synthetic ChallengeJudge")
}

fn synthetic_peak_judge(final_wave: Vec<(i64, usize)>) -> PeakJudge {
    let rules = PeakRules {
        stage_id: 990502,
        group_id: 9905,
        level_id: 1,
        knight_ids: Vec::new(),
        knight_stages: Vec::new(),
        knight_cycle_limit: 0,
        knight_targets: Vec::new(),
        tier: PeakTier::Knight,
        battle_event_id: 99001,
        cycle_limit: 10,
        rage_window_cycles: 0,
        reset_cycle_gauge_on_wave_switch: false,
        tag_buff_ids: Vec::new(),
        selectable_buff_ids: Vec::new(),
        targets: Vec::new(),
        wave_count: 1,
        final_wave,
    };
    PeakJudge::new(rules, None).expect("synthetic PeakJudge")
}

fn add_ally(sim: &mut TurnSimulator, id: u32, name: &str, basic_ability: &str) {
    let mut ally = Entity::new(EntityId(id), name, 120.0, 20000.0, false);
    ally.avatar_id = 1000 + id;
    ally.is_player_controlled = true;
    ally.base_atk = 3000.0;
    ally.base_def = 1000.0;
    ally.element = "Fire".to_string();
    let mut set = ActorSkillSet::default();
    set.basic_ability = basic_ability.to_string();
    set.skill_target_infos
        .insert("Skill01".into(), json!({"TargetType": "EnemySelect"}));
    sim.add_entity(ally, set);
}

fn add_enemy(
    sim: &mut TurnSimulator,
    id: u32,
    name: &str,
    monster_id: i32,
    hp: f64,
    max_phase: i32,
) {
    let mut enemy = Entity::new(EntityId(id), name, 80.0, hp, true);
    enemy.monster_id = monster_id;
    enemy.monster_template_id = monster_id;
    enemy.monster_phase = 1;
    enemy.max_phase = max_phase;
    enemy.base_atk = 100.0;
    enemy.base_def = 200.0;
    enemy.max_toughness = 30.0;
    enemy.current_toughness = 30.0;
    enemy.weaknesses = vec!["Fire".to_string()];
    sim.add_entity(enemy, ActorSkillSet::enemy(Vec::new()));
}

fn mk_blueprint(monster_id: i32, name: &str, hp: f64, max_phase: i32) -> SummonMonsterBlueprint {
    SummonMonsterBlueprint {
        monster_id,
        monster_template_id: monster_id / 100,
        name: name.to_string(),
        rank: "Elite".to_string(),
        level: 80,
        max_hp: hp,
        base_atk: 300.0,
        base_def: 300.0,
        base_speed: 80.0,
        max_toughness: 30.0,
        initial_distance: 10000.0,
        initial_delay_ratio: 1.0,
        is_boss: max_phase > 1,
        weaknesses: vec!["Fire".to_string()],
        damage_res: FxHashMap::default(),
        debuff_resist: FxHashMap::default(),
        effect_res: 0.0,
        effect_hit_rate: 0.0,
        ability_list: Vec::new(),
        passive_start_abilities: Vec::new(),
        initial_dynamics: FxHashMap::default(),
        custom_value_tag_hashes: FxHashSet::default(),
        ai_spec_json: None,
        max_phase,
        phase_max_hps: vec![hp; max_phase.max(1) as usize],
        phase_max_toughnesses: vec![30.0; max_phase.max(1) as usize],
        stance_count: 1,
        summon_ids: Vec::new(),
    }
}

fn install_die_and_kill_counter_modifier(sim: &mut TurnSimulator, owner: &str, with_chance: bool) {
    let mut die_tasks = vec![json!({
        "$type": "RPG.GameCore.SetDynamicValueByAddValue",
        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
        "Key": {"Value": "ListenDieCount"},
        "AddValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
    })];
    if with_chance {
        die_tasks.push(json!({
            "$type": "RPG.GameCore.PredicateTaskList",
            "Predicate": {
                "$type": "RPG.GameCore.ByCompareMonsterID",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                "TargetMonsterID": {"IsDynamic": false, "FixedValue": {"Value": 801501201}}
            },
            "SuccessTaskList": [{
                "$type": "RPG.GameCore.PredicateTaskList",
                "Predicate": {
                    "$type": "RPG.GameCore.ByRandomChance",
                    "Chance": {"IsDynamic": false, "FixedValue": {"Value": 0.5}}
                },
                "SuccessTaskList": [{
                    "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                    "Key": {"Value": "LuckyDieCount"},
                    "AddValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                }],
                "FailedTaskList": []
            }],
            "FailedTaskList": []
        }));
    }
    sim.world.bundle_mut().load_global_modifier_value(
        "M_Test_DieObserver",
        &json!({
            "_CallbackList": [
                {
                    "Event": "OnListenCharacterDie",
                    "CallbackConfig": die_tasks
                },
                {
                    "Event": "OnTriggerDeath",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.SetDynamicValueByAddValue",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                        "Key": {"Value": "KillCreditCount"},
                        "AddValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                    }]
                }
            ]
        }),
    );
    sim.world
        .grant_modifier_simple(owner, owner, "M_Test_DieObserver")
        .unwrap();
}

fn dyn_val(sim: &TurnSimulator, owner: &str, key: &str) -> f64 {
    sim.world
        .entity_dynamics
        .get(&(owner.to_string(), dotnet_hash(key)))
        .copied()
        .unwrap_or(0.0)
}

fn damage_basic_ability(pct: f64) -> Value {
    json!({
        "TargetInfo": {"TargetType": "EnemySelect"},
        "OnStart": [{
            "$type": "RPG.GameCore.DamageByAttackProperty",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
            "AttackProperty": {
                "$type": "RPG.GameCore.AttackData",
                "DamageType": {"DamageType": "Fire"},
                "DamagePercentage": {"IsDynamic": false, "FixedValue": {"Value": pct}},
                "SPHitRatio": {"IsDynamic": false, "FixedValue": {"Value": 0.0}},
                "AttackType": "Normal"
            }
        }]
    })
}

// ---------------------------------------------------------------------------
// 1. Cat 5A: Out-of-attack `TriggerStanceCountDown` lethal break settlement
//    (Sam `OnListenTurnEnd` & Gepard/Ice Edge `OnDestroy`)
// ---------------------------------------------------------------------------
#[test]
fn cat5a_trigger_stance_countdown_out_of_attack_settlement() {
    // Subcase A: Exact raw Monster_W3_Sam_00_TriggerBreak pattern —
    // OnListenTurnEnd triggers TriggerStanceCountDown outside any attack window.
    {
        let mut sim = TurnSimulator::new();
        sim.world.set_free_run_rng_seed(Some(910501));
        sim.world.bundle_mut().load_ability_value(
            "Hero_Noop",
            &json!({"TargetInfo": {"TargetType": "EnemySelect"}, "OnStart": []}),
        );
        sim.world.bundle_mut().load_global_modifier_value(
            "Monster_W3_Sam_00_TriggerBreak",
            &json!({
                "_CallbackList": [{
                    "Event": "OnListenTurnEnd",
                    "CallbackConfig": [
                        {
                            "$type": "RPG.GameCore.TriggerStanceCountDown",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                            "IgnoreMuteBreak": true
                        },
                        {"$type": "RPG.GameCore.RemoveSelfModifier"}
                    ]
                }]
            }),
        );

        add_ally(&mut sim, 1, "hero_a", "Hero_Noop");
        add_enemy(&mut sim, 10, "sam", 302402009, 1.0, 1);
        install_die_and_kill_counter_modifier(&mut sim, "hero_a", false);
        sim.world
            .grant_modifier_simple("sam", "hero_a", "Monster_W3_Sam_00_TriggerBreak")
            .unwrap();

        // Advance to hero_a turn and cast non-damaging Basic; OnListenTurnEnd fires
        // TriggerStanceCountDown out-of-attack and breaks/kills Sam.
        match sim.advance_strict(5).unwrap() {
            Advance::Decision(menu) => {
                assert_eq!(menu.anchor.actor, "hero_a");
                sim.submit_strict(&menu.anchor, &menu.legal[0]).unwrap();
            }
            other => panic!("expected hero_a Decision, got {other:?}"),
        }
        assert_eq!(sim.advance_strict(5).unwrap(), Advance::SideEnded);

        let sam = sim.world.get_entity("sam").unwrap();
        assert_eq!(sam.current_hp, 0.0);
        assert_eq!(sam.death_state(), DeathState::Dead);
        assert!(
            sam.listen_die_dispatched,
            "out-of-attack TriggerStanceCountDown lethal break must dispatch OnListenCharacterDie"
        );
        assert!(!sam.deferred_listen_die);
        assert_eq!(dyn_val(&sim, "hero_a", "ListenDieCount"), 1.0);

        let judge = synthetic_challenge_judge(vec![(302402009, 1)]);
        init_challenge_clock(&mut sim, 990501, &judge);
        let score = judge
            .check(&sim, 0, true)
            .expect("Sam out-of-attack TriggerStanceCountDown must settle cleanly")
            .expect("expected ChallengeScore");
        assert_eq!(score.node.outcome, NativeOutcome::Win);
    }

    // Subcase B: Gepard/Ice Edge Shield OnDestroy triggers TriggerStanceCountDown out-of-attack.
    {
        let mut sim = TurnSimulator::new();
        sim.world.set_free_run_rng_seed(Some(910502));
        sim.world.bundle_mut().load_ability_value(
            "Hero_Dispel",
            &json!({
                "TargetInfo": {"TargetType": "EnemySelect"},
                "OnStart": [{
                    "$type": "RPG.GameCore.RemoveModifier",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                    "ModifierName": {"Value": "Gepard_Shield_Test"}
                }]
            }),
        );
        sim.world.bundle_mut().load_global_modifier_value(
            "Gepard_Shield_Test",
            &json!({
                "_CallbackList": [{
                    "Event": "OnDestroy",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.TriggerStanceCountDown",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                        "IgnoreMuteBreak": true
                    }]
                }]
            }),
        );

        add_ally(&mut sim, 1, "hero_a", "Hero_Dispel");
        add_enemy(&mut sim, 10, "gepard", 100402601, 1.0, 1);
        install_die_and_kill_counter_modifier(&mut sim, "hero_a", false);
        sim.world
            .grant_modifier_simple("gepard", "hero_a", "Gepard_Shield_Test")
            .unwrap();

        match sim.advance_strict(5).unwrap() {
            Advance::Decision(menu) => {
                sim.submit_strict(&menu.anchor, &menu.legal[0]).unwrap();
            }
            other => panic!("expected hero_a Decision, got {other:?}"),
        }
        assert_eq!(sim.advance_strict(5).unwrap(), Advance::SideEnded);

        let gep = sim.world.get_entity("gepard").unwrap();
        assert_eq!(gep.death_state(), DeathState::Dead);
        assert!(gep.listen_die_dispatched);
        assert!(!gep.deferred_listen_die);
        assert_eq!(dyn_val(&sim, "hero_a", "ListenDieCount"), 1.0);

        let judge = synthetic_challenge_judge(vec![(100402601, 1)]);
        init_challenge_clock(&mut sim, 990501, &judge);
        let score = judge
            .check(&sim, 0, true)
            .expect("Gepard OnDestroy TriggerStanceCountDown must settle cleanly")
            .expect("expected ChallengeScore");
        assert_eq!(score.node.outcome, NativeOutcome::Win);
    }
}

// ---------------------------------------------------------------------------
// 2. Cat 5A: Cocolia P1->P2 `Endurance` 0-HP `ForceKill(CasterSummoner)` handoff
//    & Unicorn `4053020`+`4052020` `DeathrattleLimbo` `ForceKill` finalization
// ---------------------------------------------------------------------------
#[test]
fn cat5a_force_kill_zero_hp_endurance_boss_and_deathrattle_limbo_settlement() {
    // Subcase A: Cocolia P1 (max_phase=2, Endurance at HP=0 after SetMonsterPhase(Inc))
    // summons Cocolia P2 (max_phase=2, SetMonsterPhase(2)), and P2 runs
    // SetDieImmediately(CasterSummoner) + ForceKill(CasterSummoner).
    {
        let mut sim = TurnSimulator::new();
        sim.world.set_free_run_rng_seed(Some(910503));
        sim.world
            .bundle_mut()
            .load_ability_value("Hero_Nuke", &damage_basic_ability(500.0));
        sim.world.bundle_mut().load_global_modifier_value(
            "M_Cocolia_Endurance",
            &json!({"BehaviorFlagList": ["Endurance"]}),
        );

        add_ally(&mut sim, 1, "hero_a", "Hero_Nuke");
        add_enemy(&mut sim, 10, "cocolia_p1", 100401401, 5000.0, 2);
        install_die_and_kill_counter_modifier(&mut sim, "hero_a", false);

        // Register Cocolia P2 summon blueprint.
        sim.world
            .summon_blueprints
            .insert(100501401, mk_blueprint(100501401, "cocolia_p2", 100.0, 2));

        // Simulate exact P1 phase-handoff state: Endurance active, HP dropped to 0, phase incremented 1->2.
        sim.world
            .grant_modifier_simple("cocolia_p1", "cocolia_p1", "M_Cocolia_Endurance")
            .unwrap();
        sim.world.get_entity_mut("cocolia_p1").unwrap().current_hp = 0.0;
        let mut p1_ctx = ExecutionContext::new("cocolia_p1", "CocoliaP1_Revive");
        sim.world
            .execute_task(
                &json!({
                    "$type": "RPG.GameCore.SetMonsterPhase",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                    "SetMode": "Inc"
                }),
                &mut p1_ctx,
            )
            .unwrap();
        assert_eq!(sim.world.get_entity("cocolia_p1").unwrap().monster_phase, 2);
        assert!(
            !sim.world
                .get_entity("cocolia_p1")
                .unwrap()
                .listen_die_dispatched,
            "P1 under Endurance at phase handoff has not yet dispatched final OnListenCharacterDie"
        );

        // P1 summons P2.
        sim.world
            .execute_task(
                &json!({
                    "$type": "RPG.GameCore.SummonMonster",
                    "SummonMonsterDataList": [{
                        "MonsterID": {"IsDynamic": false, "FixedValue": {"Value": 100501401}},
                        "LocationType": "AfterCaster"
                    }]
                }),
                &mut p1_ctx,
            )
            .unwrap();
        let p2_name = sim.world.named_targets_map["LastSummonMonsters"][0].clone();

        // Exact raw Monster_W1_CocoliaP2_00_IF_02_PassiveSkillInitiate + SkillPerform01_Phase02:
        // SetMonsterPhase(P2, 2), then SetDieImmediately(CasterSummoner) + ForceKill(CasterSummoner).
        let mut p2_ctx = ExecutionContext::new(&p2_name, "CocoliaP2_Entry");
        sim.world
            .execute_task(
                &json!({
                    "$type": "RPG.GameCore.SetMonsterPhase",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                    "PhaseNum": {"IsDynamic": false, "FixedValue": {"Value": 2}}
                }),
                &mut p2_ctx,
            )
            .unwrap();
        sim.world
            .execute_task(
                &json!({
                    "$type": "RPG.GameCore.SetDieImmediately",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "CasterSummoner"}
                }),
                &mut p2_ctx,
            )
            .unwrap();
        sim.world
            .execute_task(
                &json!({
                    "$type": "RPG.GameCore.ForceKill",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "CasterSummoner"}
                }),
                &mut p2_ctx,
            )
            .unwrap();

        let p1 = sim.world.get_entity("cocolia_p1").unwrap();
        assert_eq!(p1.death_state(), DeathState::Dead);
        assert!(
            p1.listen_die_dispatched,
            "ForceKill on 0-HP Endurance summoner must dispatch OnListenCharacterDie"
        );
        assert!(!p1.deferred_listen_die);
        assert_eq!(p1.monster_phase, 2);
        assert_eq!(
            dyn_val(&sim, "hero_a", "ListenDieCount"),
            1.0,
            "OnListenCharacterDie must fire exactly once for Cocolia P1"
        );

        // Idempotency: a second ForceKill on already-dead P1 MUST NOT double-fire OnListenCharacterDie.
        sim.world
            .execute_task(
                &json!({
                    "$type": "RPG.GameCore.ForceKill",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "CasterSummoner"}
                }),
                &mut p2_ctx,
            )
            .unwrap();
        assert_eq!(
            dyn_val(&sim, "hero_a", "ListenDieCount"),
            1.0,
            "Second ForceKill on already-dead summoner must not double-fire OnListenCharacterDie"
        );

        // Defeat Phase-2 Cocolia P2 via hero_a -> battle settles cleanly as Win.
        match sim.advance_strict(5).unwrap() {
            Advance::Decision(menu) => {
                sim.submit_strict(&menu.anchor, &menu.legal[0]).unwrap();
            }
            other => panic!("expected hero_a Decision against Cocolia P2, got {other:?}"),
        }
        assert_eq!(sim.advance_strict(5).unwrap(), Advance::SideEnded);
        assert_eq!(dyn_val(&sim, "hero_a", "ListenDieCount"), 2.0);

        let judge = synthetic_challenge_judge(vec![(100401401, 2)]);
        init_challenge_clock(&mut sim, 990501, &judge);
        let score = judge
            .check(&sim, 0, true)
            .expect("Cocolia P1->P2 handoff + P2 defeat must settle cleanly")
            .expect("expected ChallengeScore");
        assert_eq!(score.node.outcome, NativeOutcome::Win);
    }

    // Subcase B: Unicorn (4053020) + Minion (4052020) DeathrattleLimbo ForceKill
    // (tested both with and without RemoveModifier(Deathrattle) before ForceKill).
    for strip_deathrattle_first in [false, true] {
        let mut sim = TurnSimulator::new();
        sim.world.set_free_run_rng_seed(Some(910504));
        sim.world
            .bundle_mut()
            .load_ability_value("Hero_Nuke", &damage_basic_ability(500.0));
        sim.world.bundle_mut().load_ability_value(
            "Minion_Deathrattle_Insert",
            &json!({
                "OnStart": [{
                    "$type": "RPG.GameCore.SetDieImmediately",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"}
                }]
            }),
        );
        sim.world.bundle_mut().load_global_modifier_value(
            "M_Minion_Deathrattle",
            &json!({
                "BehaviorFlagList": ["Deathrattle"],
                "_CallbackList": [{
                    "Event": "OnDeathrattle",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.TurnInsertAbility",
                        "AbilityName": {"Value": "Minion_Deathrattle_Insert"},
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"},
                        "InsertAbilityPriority": "MonsterDeathRattle"
                    }]
                }]
            }),
        );

        add_ally(&mut sim, 1, "hero_a", "Hero_Nuke");
        add_enemy(&mut sim, 10, "unicorn", 4053020, 100.0, 1);
        add_enemy(&mut sim, 11, "minion", 4052020, 100.0, 1);
        install_die_and_kill_counter_modifier(&mut sim, "hero_a", false);
        sim.world
            .grant_modifier_simple("minion", "minion", "M_Minion_Deathrattle")
            .unwrap();

        // Put minion into 0-HP DeathrattleLimbo (as happens when AoE drops minion to 0 HP
        // while its deathrattle insert is pending).
        {
            let m = sim.world.get_entity_mut("minion").unwrap();
            m.current_hp = 0.0;
            m.in_deathrattle_limbo = true;
            m.deferred_listen_die = true;
        }
        assert_eq!(
            sim.world.get_entity("minion").unwrap().death_state(),
            DeathState::DeathrattleLimbo
        );

        let mut uctx = ExecutionContext::new("unicorn", "Unicorn_OnDie");
        if strip_deathrattle_first {
            sim.world
                .execute_task(
                    &json!({
                        "$type": "RPG.GameCore.RemoveModifier",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "minion"},
                        "ModifierName": {"Value": "M_Minion_Deathrattle"}
                    }),
                    &mut uctx,
                )
                .unwrap();
        }
        sim.world
            .execute_task(
                &json!({
                    "$type": "RPG.GameCore.ForceKill",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "minion"}
                }),
                &mut uctx,
            )
            .unwrap();

        let minion = sim.world.get_entity("minion").unwrap();
        assert_eq!(
            minion.death_state(),
            DeathState::Dead,
            "strip={strip_deathrattle_first}: ForceKill during DeathrattleLimbo must finalize Dead"
        );
        assert!(
            minion.listen_die_dispatched,
            "strip={strip_deathrattle_first}: ForceKill during DeathrattleLimbo must dispatch OnListenCharacterDie"
        );
        assert!(!minion.deferred_listen_die);
        assert!(!minion.in_deathrattle_limbo);
        assert_eq!(dyn_val(&sim, "hero_a", "ListenDieCount"), 1.0);

        // Kill Unicorn -> wave settles cleanly as Win.
        match sim.advance_strict(5).unwrap() {
            Advance::Decision(menu) => {
                sim.submit_strict(&menu.anchor, &menu.legal[0]).unwrap();
            }
            other => panic!("expected hero_a Decision against Unicorn, got {other:?}"),
        }
        assert_eq!(sim.advance_strict(5).unwrap(), Advance::SideEnded);
        assert_eq!(dyn_val(&sim, "hero_a", "ListenDieCount"), 2.0);

        let judge = synthetic_challenge_judge(vec![(4053020, 1)]);
        init_challenge_clock(&mut sim, 990501, &judge);
        let score = judge
            .check(&sim, 0, true)
            .expect("Unicorn + ForceKilled DeathrattleLimbo minion must settle cleanly")
            .expect("expected ChallengeScore");
        assert_eq!(score.node.outcome, NativeOutcome::Win);
    }
}

// ---------------------------------------------------------------------------
// 3. Cat 5B: `ConstructBodyPart` owner-death teardown + idempotent
//    `OnListenCharacterDie` + `OnTriggerDeath` killer credit + pause/resume parity
// ---------------------------------------------------------------------------
#[test]
fn cat5b_construct_body_part_owner_death_teardown_and_pause_resume_parity() {
    let build_boss_with_parts = |seed: u64, with_chance: bool| {
        let mut sim = TurnSimulator::new();
        sim.world.set_free_run_rng_seed(Some(seed));
        sim.world
            .bundle_mut()
            .load_ability_value("Hero_Nuke", &damage_basic_ability(500.0));
        add_ally(&mut sim, 1, "hero_a", "Hero_Nuke");
        add_enemy(&mut sim, 10, "boss_core", 801501201, 100.0, 1);
        install_die_and_kill_counter_modifier(&mut sim, "hero_a", with_chance);

        sim.world
            .summon_blueprints
            .insert(801214601, mk_blueprint(801214601, "Part1", 5000.0, 1));
        sim.world
            .summon_blueprints
            .insert(801314501, mk_blueprint(801314501, "Part2", 5000.0, 1));
        sim.world
            .summon_blueprints
            .insert(801214701, mk_blueprint(801214701, "Part3", 5000.0, 1));

        let mut bctx = ExecutionContext::new("boss_core", "Boss_Init");
        for (pname, mid, id_ty, offset) in [
            ("R_Hand", 801214601, None, -1),
            ("Middle", 801314501, Some(2), 0),
            ("L_Hand", 801214701, Some(3), 1),
        ] {
            let mut task = json!({
                "$type": "RPG.GameCore.ConstructBodyPart",
                "PartName": pname,
                "MonsterID": {"IsDynamic": false, "FixedValue": {"Value": mid}},
                "TeamLocationOffset": offset
            });
            if let Some(i) = id_ty {
                task["IdentifyType"] = json!(i);
            }
            sim.world.execute_task(&task, &mut bctx).unwrap();
        }
        let p1 = resolve_target_alias(&sim.world, "PartEntity1", &bctx)[0].clone();
        let p2 = resolve_target_alias(&sim.world, "PartEntity2", &bctx)[0].clone();
        let p3 = resolve_target_alias(&sim.world, "PartEntity3", &bctx)[0].clone();
        (sim, p1, p2, p3)
    };

    // Subcase A: Kill Part1 BEFORE owner dies, then kill boss_core while Part2 & Part3 are alive.
    // Part1 must NOT double-fire OnListenCharacterDie; Part2 & Part3 must tear down cleanly with
    // killer credit to hero_a and settle as Win.
    {
        let (mut sim, p1, p2, p3) = build_boss_with_parts(910511, false);

        // Pre-kill Part1 via ForceKill from hero_a.
        let mut kctx = ExecutionContext::new("hero_a", "PreKillPart1");
        sim.world
            .execute_task(
                &json!({
                    "$type": "RPG.GameCore.ForceKill",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": p1}
                }),
                &mut kctx,
            )
            .unwrap();
        assert!(sim.world.get_entity(&p1).unwrap().listen_die_dispatched);
        assert_eq!(dyn_val(&sim, "hero_a", "ListenDieCount"), 1.0);

        // Now hero_a kills boss_core while Part2 & Part3 are still alive.
        match sim.advance_strict(5).unwrap() {
            Advance::Decision(menu) => {
                let target_boss = menu
                    .legal
                    .iter()
                    .find(|c| {
                        matches!(c, Command::Cast { targets, .. } if targets.iter().any(|t| t == "boss_core"))
                    })
                    .expect("boss_core should be legal Basic target")
                    .clone();
                sim.submit_strict(&menu.anchor, &target_boss).unwrap();
            }
            other => panic!("expected hero_a Decision, got {other:?}"),
        }
        assert_eq!(sim.advance_strict(5).unwrap(), Advance::SideEnded);

        for name in ["boss_core", p1.as_str(), p2.as_str(), p3.as_str()] {
            let e = sim.world.get_entity(name).unwrap();
            assert_eq!(e.death_state(), DeathState::Dead, "{name} must be Dead");
            assert!(
                e.listen_die_dispatched,
                "{name} must have listen_die_dispatched=true"
            );
            assert!(
                !e.deferred_listen_die,
                "{name} must not have deferred_listen_die"
            );
        }
        assert_eq!(
            dyn_val(&sim, "hero_a", "ListenDieCount"),
            4.0,
            "OnListenCharacterDie must fire exactly once per entity (Part1 must not double-fire)"
        );
        // Kill credit for boss_core + torn-down alive Part2 & Part3 (>= 3; Part1 was ForceKilled).
        assert!(
            dyn_val(&sim, "hero_a", "KillCreditCount") >= 3.0,
            "hero_a must receive OnTriggerDeath credit for boss and torn-down alive parts, got {}",
            dyn_val(&sim, "hero_a", "KillCreditCount")
        );

        let judge = synthetic_challenge_judge(vec![(801501201, 1)]);
        init_challenge_clock(&mut sim, 990501, &judge);
        let score = judge
            .check(&sim, 0, true)
            .expect("owner death tearing down body parts must settle cleanly")
            .expect("expected ChallengeScore");
        assert_eq!(score.node.outcome, NativeOutcome::Win);
    }

    // Subcase B: Direct-vs-paused bit-for-bit parity when OnListenCharacterDie pauses on
    // ByRandomChance during boss_core's death (verifies killer & part teardown survive pause/resume).
    {
        let (mut direct, p1, p2, p3) = build_boss_with_parts(910512, true);
        let menu = match direct.advance_strict(5).unwrap() {
            Advance::Decision(m) => m,
            other => panic!("expected hero_a Decision, got {other:?}"),
        };
        let target_boss = menu
            .legal
            .iter()
            .find(|c| {
                matches!(c, Command::Cast { targets, .. } if targets.iter().any(|t| t == "boss_core"))
            })
            .expect("boss_core should be legal Basic target")
            .clone();

        let mut paused = direct.clone();
        paused.world.pause_random_chances(true).unwrap();

        // Direct run to SideEnded.
        direct.submit_strict(&menu.anchor, &target_boss).unwrap();
        assert_eq!(direct.advance_strict(5).unwrap(), Advance::SideEnded);

        // Paused run: resume every Chance draw naturally until SideEnded.
        paused.submit_strict(&menu.anchor, &target_boss).unwrap();
        let mut chance_pauses = 0usize;
        loop {
            match paused.advance_strict(5).unwrap() {
                Advance::Chance(pt) => {
                    assert_eq!(pt.id.kind, RandomKind::ByRandomChance);
                    chance_pauses += 1;
                    paused.resume_strict(&pt.id, None).unwrap();
                }
                Advance::SideEnded => break,
                other => panic!("unexpected boundary during paused teardown: {other:?}"),
            }
        }
        assert!(
            chance_pauses >= 1,
            "expected OnListenCharacterDie ByRandomChance to pause at least once"
        );

        // Bit-for-bit parity between direct and paused runs (specifically verifying KillCreditCount
        // is identical so killer was NOT dropped across pause/resume!).
        assert_eq!(
            dyn_val(&paused, "hero_a", "ListenDieCount"),
            dyn_val(&direct, "hero_a", "ListenDieCount")
        );
        assert_eq!(dyn_val(&paused, "hero_a", "ListenDieCount"), 4.0);
        assert_eq!(
            dyn_val(&paused, "hero_a", "KillCreditCount"),
            dyn_val(&direct, "hero_a", "KillCreditCount"),
            "killer credit for torn-down body parts must match direct execution bit-for-bit across pause/resume"
        );
        assert_eq!(
            dyn_val(&paused, "hero_a", "LuckyDieCount"),
            dyn_val(&direct, "hero_a", "LuckyDieCount")
        );
        assert_eq!(paused.world.random_events(), direct.world.random_events());

        for name in ["boss_core", p1.as_str(), p2.as_str(), p3.as_str()] {
            let e = paused.world.get_entity(name).unwrap();
            assert_eq!(e.death_state(), DeathState::Dead);
            assert!(e.listen_die_dispatched);
            assert!(!e.deferred_listen_die);
        }
        let judge = synthetic_challenge_judge(vec![(801501201, 1)]);
        init_challenge_clock(&mut paused, 990501, &judge);
        assert_eq!(
            judge.check(&paused, 0, true).unwrap().unwrap().node.outcome,
            NativeOutcome::Win
        );
    }
}

// ---------------------------------------------------------------------------
// 4. Cat 5C: Single-phase body parts (`max_phase = 1`) tagged `SetMonsterPhase(2)`
//    (exact AML Boss `801501201` + `Part1/2/3` raw data pattern) settle cleanly
// ---------------------------------------------------------------------------
#[test]
fn cat5c_phase2_tagged_single_phase_parts_settle_cleanly() {
    let mut sim = TurnSimulator::new();
    sim.world.set_free_run_rng_seed(Some(910521));
    sim.world
        .bundle_mut()
        .load_ability_value("Hero_Nuke", &damage_basic_ability(500.0));
    add_ally(&mut sim, 1, "hero_a", "Hero_Nuke");
    add_enemy(&mut sim, 10, "aml_boss", 801501201, 100.0, 2);

    for (mid, name) in [
        (801214601, "R_Hand"),
        (801314501, "Middle"),
        (801214701, "L_Hand"),
    ] {
        sim.world
            .summon_blueprints
            .insert(mid, mk_blueprint(mid, name, 5000.0, 1));
    }

    let mut bctx = ExecutionContext::new("aml_boss", "AML_Init");
    for (pname, mid, id_ty, offset) in [
        ("R_Hand", 801214601, None, -1),
        ("Middle", 801314501, Some(2), 0),
        ("L_Hand", 801214701, Some(3), 1),
    ] {
        let mut task = json!({
            "$type": "RPG.GameCore.ConstructBodyPart",
            "PartName": pname,
            "MonsterID": {"IsDynamic": false, "FixedValue": {"Value": mid}},
            "TeamLocationOffset": offset
        });
        if let Some(i) = id_ty {
            task["IdentifyType"] = json!(i);
        }
        sim.world.execute_task(&task, &mut bctx).unwrap();
    }

    // Mirror exact raw Monster_AML_Boss_00_IF_Insert_ChangePhase_Phase01:
    // Boss transitions to phase 2 AND sets PartEntity1/2/3 monster_phase = 2 while max_phase = 1.
    for alias in ["Caster", "PartEntity1", "PartEntity2", "PartEntity3"] {
        sim.world
            .execute_task(
                &json!({
                    "$type": "RPG.GameCore.SetMonsterPhase",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": alias},
                    "PhaseNum": {"IsDynamic": false, "FixedValue": {"Value": 2}}
                }),
                &mut bctx,
            )
            .unwrap();
    }
    let p1_name = resolve_target_alias(&sim.world, "PartEntity1", &bctx)[0].clone();
    let p2_name = resolve_target_alias(&sim.world, "PartEntity2", &bctx)[0].clone();
    let p3_name = resolve_target_alias(&sim.world, "PartEntity3", &bctx)[0].clone();
    assert_eq!(sim.world.get_entity(&p2_name).unwrap().max_phase, 1);
    assert_eq!(sim.world.get_entity(&p2_name).unwrap().monster_phase, 2);

    // Verify ByCompareMonsterPhase(PartEntity2 == 2) evaluates true during Phase 2.
    sim.world
        .execute_task(
            &json!({
                "$type": "RPG.GameCore.PredicateTaskList",
                "Predicate": {
                    "$type": "RPG.GameCore.ByCompareMonsterPhase",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "PartEntity2"},
                    "CompareType": "Equal",
                    "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 2}}
                },
                "SuccessTaskList": [{
                    "$type": "RPG.GameCore.SetDynamicValue",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                    "DynamicKey": {"Value": "SawPart2Phase2"},
                    "Value": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                }],
                "FailedTaskList": []
            }),
            &mut bctx,
        )
        .unwrap();
    assert_eq!(dyn_val(&sim, "aml_boss", "SawPart2Phase2"), 1.0);

    // Kill Phase-2 Boss (tearing down all 3 Phase-2-tagged single-phase parts).
    match sim.advance_strict(5).unwrap() {
        Advance::Decision(menu) => {
            let target_boss = menu
                .legal
                .iter()
                .find(|c| {
                    matches!(c, Command::Cast { targets, .. } if targets.iter().any(|t| t == "aml_boss"))
                })
                .expect("aml_boss should be legal Basic target")
                .clone();
            sim.submit_strict(&menu.anchor, &target_boss).unwrap();
        }
        other => panic!("expected hero_a Decision, got {other:?}"),
    }
    assert_eq!(sim.advance_strict(5).unwrap(), Advance::SideEnded);

    for pname in [&p1_name, &p2_name, &p3_name] {
        let part = sim.world.get_entity(pname).unwrap();
        assert_eq!(part.max_phase, 1);
        assert_eq!(part.monster_phase, 2);
        assert_eq!(part.death_state(), DeathState::Dead);
        assert!(part.listen_die_dispatched);
    }

    // Both ChallengeJudge and PeakJudge must settle cleanly as Win.
    let c_judge = synthetic_challenge_judge(vec![(801501201, 2)]);
    init_challenge_clock(&mut sim, 990501, &c_judge);
    assert_eq!(
        c_judge.check(&sim, 0, true).unwrap().unwrap().node.outcome,
        NativeOutcome::Win
    );
    let p_judge = synthetic_peak_judge(vec![(801501201, 2)]);
    init_peak_clock(&mut sim, 990502, 10);
    assert_eq!(
        p_judge.check(&sim, 0, true).unwrap().unwrap().outcome,
        NativeOutcome::Win
    );
}

// ---------------------------------------------------------------------------
// 5. Anti-masking negative guards: strict settlement invariants MUST still fail closed
// ---------------------------------------------------------------------------
#[test]
fn cat5_settlement_anti_masking_negative_guards() {
    let make_settled_base = |monster_id: i32, max_phase: i32, cur_phase: i32| {
        let mut sim = TurnSimulator::new();
        sim.world.set_free_run_rng_seed(Some(910531));
        sim.world
            .bundle_mut()
            .load_ability_value("Hero_Noop", &json!({"OnStart": []}));
        add_ally(&mut sim, 1, "hero_a", "Hero_Noop");
        add_enemy(&mut sim, 10, "boss", monster_id, 0.0, max_phase);
        let e = sim.world.get_entity_mut("boss").unwrap();
        e.monster_phase = cur_phase;
        e.current_hp = 0.0;
        e.listen_die_dispatched = true;
        e.deferred_listen_die = false;
        e.in_deathrattle_limbo = false;
        sim
    };

    // Positive control: phase == max_phase, confirmed dead -> both judges return Win.
    {
        let mut sim = make_settled_base(801501201, 2, 2);
        let c_judge = synthetic_challenge_judge(vec![(801501201, 2)]);
        init_challenge_clock(&mut sim, 990501, &c_judge);
        assert_eq!(
            c_judge.check(&sim, 0, true).unwrap().unwrap().node.outcome,
            NativeOutcome::Win
        );
        let p_judge = synthetic_peak_judge(vec![(801501201, 2)]);
        init_peak_clock(&mut sim, 990502, 10);
        assert_eq!(
            p_judge.check(&sim, 0, true).unwrap().unwrap().outcome,
            NativeOutcome::Win
        );
    }

    // Subcase A: Multi-phase boss (max_phase=2) dies prematurely at monster_phase=1 -> MUST fail closed.
    {
        let mut sim = make_settled_base(801501201, 2, 1);
        let c_judge = synthetic_challenge_judge(vec![(801501201, 2)]);
        init_challenge_clock(&mut sim, 990501, &c_judge);
        let err_c = c_judge.check(&sim, 0, true).expect_err(
            "premature Phase-1 death of 2-phase boss must fail closed in ChallengeJudge",
        );
        assert!(
            err_c.contains("missing final-phase OnListenCharacterDie"),
            "{err_c}"
        );
        let p_judge = synthetic_peak_judge(vec![(801501201, 2)]);
        init_peak_clock(&mut sim, 990502, 10);
        let err_p = p_judge
            .check(&sim, 0, true)
            .expect_err("premature Phase-1 death of 2-phase boss must fail closed in PeakJudge");
        assert!(
            err_p.contains("missing final-phase OnListenCharacterDie"),
            "{err_p}"
        );
    }

    // Subcase B: Enemy at 0 HP + removed_from_battle + final phase, but listen_die_dispatched == false.
    {
        let mut sim = make_settled_base(302402009, 1, 1);
        let e = sim.world.get_entity_mut("boss").unwrap();
        e.removed_from_battle = true;
        e.listen_die_dispatched = false;
        let judge = synthetic_challenge_judge(vec![(302402009, 1)]);
        init_challenge_clock(&mut sim, 990501, &judge);
        let err = judge
            .check(&sim, 0, true)
            .expect_err("missing listen_die_dispatched must fail closed");
        assert!(
            err.contains("missing final-phase OnListenCharacterDie"),
            "{err}"
        );
    }

    // Subcase C: Pending deferred_listen_die or DeathrattleLimbo -> MUST fail closed.
    for mode in ["deferred", "deathrattle_limbo"] {
        let mut sim = make_settled_base(4052020, 1, 1);
        let e = sim.world.get_entity_mut("boss").unwrap();
        if mode == "deferred" {
            e.deferred_listen_die = true;
        } else {
            e.in_deathrattle_limbo = true;
        }
        let judge = synthetic_challenge_judge(vec![(4052020, 1)]);
        init_challenge_clock(&mut sim, 990501, &judge);
        let err = judge
            .check(&sim, 0, true)
            .expect_err(&format!("{mode}: pending limbo must fail closed"));
        assert!(
            err.contains("missing final-phase OnListenCharacterDie"),
            "{mode}: {err}"
        );
    }

    // Subcase D: Required final_wave monster never spawned -> MUST fail closed.
    {
        let mut sim = make_settled_base(4052020, 1, 1);
        let judge = synthetic_challenge_judge(vec![(801501201, 2)]);
        init_challenge_clock(&mut sim, 990501, &judge);
        let err = judge
            .check(&sim, 0, true)
            .expect_err("missing required final_wave monster must fail closed");
        assert!(err.contains("missing required final wave monster"), "{err}");
    }

    // Subcase E: Invalid phase metadata (monster_phase <= 0 or max_phase <= 0) -> MUST fail closed.
    for (mp, cp) in [(0, 1), (1, 0)] {
        let mut sim = make_settled_base(302402009, mp, cp);
        let judge = synthetic_challenge_judge(vec![(302402009, 1)]);
        init_challenge_clock(&mut sim, 990501, &judge);
        let err = judge
            .check(&sim, 0, true)
            .expect_err(&format!("invalid phase ({mp}, {cp}) must fail closed"));
        assert!(
            err.contains("missing final-phase OnListenCharacterDie"),
            "{err}"
        );
    }
}

// ---------------------------------------------------------------------------
// 6. Real-data 5A: Cocolia + Gepard AS (`420331` G3012 Buff `3111068` &
//    `420104` G3001 Buff `3111008`) settlement + `replay_axis` parity
// ---------------------------------------------------------------------------
#[test]
#[ignore = "requires TBGD 4.8.0"]
fn real_data_cat5_cocolia_as_420331_and_420104_settlement() {
    let root = resolve_tbgd_root().expect("TBGD 4.8.0 root not found; set HSR_AXIS_DATA");
    let index = AbilityIndex::load_with_cache(&root, None).unwrap();
    let mut loader = GameDataLoader::with_ability_index(root, index.into());

    // Part 1: Pure non-blind Session + replay_axis smoke on 420331 & 420104.
    for (stage_id, group_id, buff_id, seed) in [
        (420331_i64, 3012_i64, 3111068_i64, 910501_u64),
        (420104_i64, 3001_i64, 3111008_i64, 910502_u64),
    ] {
        let input = BattleInput {
            avatars: starter_team(),
            stage_id,
            endgame: Endgame::ApocalypticShadow(ChallengeOptions {
                group_id,
                tierce: false,
                selected_buff_id: Some(buff_id),
            }),
            active_knights: Vec::new(),
            challenge_history: Vec::new(),
            training: Some(Training::MaxAvailable),
            pre_battle: None,
            initial_bp: 3,
            max_turns: 120,
            elation_damage: true,
            manual_assist_ultra: false,
        };
        let mut session = Session::new(&input, &mut loader, seed).unwrap();
        let mut steps = 0usize;
        let mut saw_terminal = false;
        for _ in 0..40 {
            match session.advance() {
                Boundary::Decision(menu) => {
                    let step = pick_active_command(&menu);
                    session.submit(&step).unwrap();
                    steps += 1;
                }
                Boundary::Terminal(_) => {
                    saw_terminal = true;
                    break;
                }
                Boundary::Unknown(gap) => {
                    panic!("AS {stage_id} hit unexpected Unknown gap: {gap:?}");
                }
                other => panic!("unexpected boundary on AS {stage_id}: {other:?}"),
            }
        }
        assert!(
            steps >= 1 || saw_terminal,
            "expected progress or clean terminal on AS {stage_id}"
        );

        let (review, replay) = replay_axis(&input, &mut loader, session.prefix(), seed);
        assert_eq!(review.consumed, session.prefix().len());
        assert!(!matches!(review.outcome, Outcome::Unknown(_)));
        let replay = replay.expect("replay must succeed");
        assert_eq!(session.trace().random, replay.trace().random);
        assert_eq!(
            serde_json::to_value(session.snapshot()).unwrap(),
            serde_json::to_value(replay.snapshot()).unwrap()
        );
    }

    // Part 2: Drive real compiled AS 420331 through full Cocolia P1->P2 handoff, Gepard kill,
    // and Cocolia P2 defeat using real 4.8.0 abilities & ChallengeJudge::load -> NativeOutcome::Win.
    {
        let judge = ChallengeJudge::load(&mut loader, 420331, 3012, false, Some(3111068), &[])
            .expect("load 420331 judge");
        let spec = BattleSetupSpec {
            stage_id: 420331,
            team: starter_setup_team(),
            extra_maze_buff_ids: vec![3111068],
            initial_sp: 5,
            ..BattleSetupSpec::default()
        };
        let mut sim = build_battle(&mut loader, &spec).expect("build 420331");
        init_challenge_clock(&mut sim, 420331, &judge);
        sim.world.set_free_run_rng_seed(Some(910515));
        // Boost starter team ATK/HP strictly in this non-blind harness so real Cocolia P1->P2
        // abilities execute all the way to full stage Victory in a few turns.
        for name in ["UID_1001", "UID_1002", "UID_1009", "UID_1105"] {
            if let Some(e) = sim.world.get_entity_mut(name) {
                e.base_atk = 150_000.0;
                e.base_max_hp = 500_000.0;
                e.current_hp = 500_000.0;
            }
        }

        let mut saw_p2 = false;
        let mut side_ended = false;
        for _ in 0..80 {
            if sim.world.entities.iter().any(|e| e.monster_id == 100501401) {
                saw_p2 = true;
            }
            match sim.advance_strict(30).unwrap() {
                Advance::Decision(menu) => {
                    let step = pick_active_command(&menu);
                    sim.submit_strict(&step.anchor, &step.command).unwrap();
                }
                Advance::Truncated => continue,
                Advance::SideEnded => {
                    side_ended = true;
                    break;
                }
                other => panic!("unexpected advance on 420331 Victory run: {other:?}"),
            }
        }
        assert!(
            saw_p2,
            "expected real Cocolia P1->P2 handoff (100501401) during 420331"
        );
        assert!(side_ended, "expected 420331 to reach Advance::SideEnded");

        let score = judge
            .check(&sim, u64::from(sim.world.challenge_turns_elapsed), true)
            .expect("real 420331 Cocolia P1->P2 + Gepard Victory must settle with zero missing OnListenCharacterDie")
            .expect("expected ChallengeScore");
        assert_eq!(score.node.outcome, NativeOutcome::Win);
    }
}

// ---------------------------------------------------------------------------
// 7. Real-data 5B + 5C: AML Boss AS (`420291` G3010 Buff `3111046`)
//    Real Phase-2 tagged single-phase parts + owner-death teardown -> Win
// ---------------------------------------------------------------------------
#[test]
#[ignore = "requires TBGD 4.8.0"]
fn real_data_cat5_aml_boss_420291_phase2_part_settlement() {
    let root = resolve_tbgd_root().expect("TBGD 4.8.0 root not found; set HSR_AXIS_DATA");
    let index = AbilityIndex::load_with_cache(&root, None).unwrap();
    let mut loader = GameDataLoader::with_ability_index(root, index.into());

    let judge = ChallengeJudge::load(&mut loader, 420291, 3010, false, Some(3111046), &[])
        .expect("load 420291 judge");
    let spec = BattleSetupSpec {
        stage_id: 420291,
        team: starter_setup_team(),
        extra_maze_buff_ids: vec![3111046],
        initial_sp: 5,
        ..BattleSetupSpec::default()
    };
    let mut sim = build_battle(&mut loader, &spec).expect("build 420291");
    init_challenge_clock(&mut sim, 420291, &judge);
    sim.world.set_free_run_rng_seed(Some(910525));

    // Verify all 3 real parts have max_phase == 1 while Boss has max_phase == 2.
    let boss_name = sim
        .world
        .entities
        .iter()
        .find(|e| e.monster_id == 801501201)
        .expect("AML Boss 801501201")
        .name
        .clone();
    assert_eq!(sim.world.get_entity(&boss_name).unwrap().max_phase, 2);
    for mid in [801214601, 801314501, 801214701] {
        let part = sim
            .world
            .entities
            .iter()
            .find(|e| e.monster_id == mid)
            .unwrap_or_else(|| panic!("expected real AML part {mid}"));
        assert_eq!(part.max_phase, 1, "real part {mid} has max_phase=1");
    }

    // Mirror exact raw Monster_AML_Boss_00_IF_Insert_ChangePhase_Phase01:
    // advance Boss and all 3 single-phase parts to monster_phase = 2, then kill Phase-2 Boss
    // so real owner-death teardown kills all 3 parts and settles the stage.
    let mut bctx = ExecutionContext::new(&boss_name, "AML_Phase2_Settle");
    for alias in ["Caster", "PartEntity1", "PartEntity2", "PartEntity3"] {
        sim.world
            .execute_task(
                &json!({
                    "$type": "RPG.GameCore.SetMonsterPhase",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": alias},
                    "PhaseNum": {"IsDynamic": false, "FixedValue": {"Value": 2}}
                }),
                &mut bctx,
            )
            .unwrap();
    }
    for alias in ["PartEntity1", "PartEntity2", "PartEntity3"] {
        let pname = resolve_target_alias(&sim.world, alias, &bctx)[0].clone();
        assert_eq!(sim.world.get_entity(&pname).unwrap().monster_phase, 2);
        assert_eq!(sim.world.get_entity(&pname).unwrap().max_phase, 1);
    }

    // Clear Boss HP & Endurance/unselectable flags if any, and kill via hero_a lethal attack.
    if let Some(hero) = sim.world.get_entity_mut("UID_1002") {
        hero.base_atk = 1_000_000.0;
        hero.distance_remaining = 0.0;
    }
    if let Some(boss) = sim.world.get_entity_mut(&boss_name) {
        boss.current_hp = 1.0;
        boss.is_unselectable = false;
        boss.static_unselectable = false;
        boss.unselectable_by_teams.clear();
        boss.static_unselectable_by_teams.clear();
    }
    let mut kctx = ExecutionContext::new("UID_1002", "KillPhase2Boss");
    sim.world
        .execute_task(
            &json!({
                "$type": "RPG.GameCore.ForceKill",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": boss_name}
            }),
            &mut kctx,
        )
        .unwrap();

    for mid in [801501201, 801214601, 801314501, 801214701] {
        let e = sim
            .world
            .entities
            .iter()
            .find(|e| e.monster_id == mid)
            .unwrap();
        assert_eq!(e.death_state(), DeathState::Dead, "real {mid} must be Dead");
        assert!(
            e.listen_die_dispatched,
            "real {mid} must have listen_die_dispatched=true"
        );
    }

    let score = judge
        .check(&sim, u64::from(sim.world.challenge_turns_elapsed), true)
        .expect("real 420291 Phase-2 Boss + Phase-2-tagged single-phase parts must settle cleanly")
        .expect("expected ChallengeScore");
    assert_eq!(score.node.outcome, NativeOutcome::Win);
}

// ---------------------------------------------------------------------------
// 8. Real-data 5A + 5C: MoC `30118121` (G1028 — Wave 1 `2023030` + `4053020` Unicorn
//    / `4052020` Deathrattle, Wave 2 `302402009` Sam `TriggerBreak` `OnListenTurnEnd`)
// ---------------------------------------------------------------------------
#[test]
#[ignore = "requires TBGD 4.8.0"]
fn real_data_cat5_moc_30118121_wave_and_sam_settlement() {
    let root = resolve_tbgd_root().expect("TBGD 4.8.0 root not found; set HSR_AXIS_DATA");
    let index = AbilityIndex::load_with_cache(&root, None).unwrap();
    let mut loader = GameDataLoader::with_ability_index(root, index.into());

    // Part 1: Non-blind Session + replay_axis smoke on MoC 30118121.
    {
        let input = BattleInput {
            avatars: starter_team(),
            stage_id: 30118121,
            endgame: Endgame::MemoryOfChaos(ChallengeOptions {
                group_id: 1028,
                tierce: false,
                selected_buff_id: None,
            }),
            active_knights: Vec::new(),
            challenge_history: Vec::new(),
            training: Some(Training::MaxAvailable),
            pre_battle: None,
            initial_bp: 3,
            max_turns: 120,
            elation_damage: true,
            manual_assist_ultra: false,
        };
        let seed = 910503;
        let mut session = Session::new(&input, &mut loader, seed).unwrap();
        let mut steps = 0usize;
        for _ in 0..25 {
            match session.advance() {
                Boundary::Decision(menu) => {
                    let step = pick_active_command(&menu);
                    session.submit(&step).unwrap();
                    steps += 1;
                }
                Boundary::Terminal(_) => break,
                Boundary::Unknown(gap) => {
                    panic!("MoC 30118121 hit unexpected Unknown gap: {gap:?}");
                }
                other => panic!("unexpected boundary on MoC 30118121: {other:?}"),
            }
        }
        assert!(steps >= 1);
        let (review, replay) = replay_axis(&input, &mut loader, session.prefix(), seed);
        assert_eq!(review.consumed, session.prefix().len());
        assert!(!matches!(review.outcome, Outcome::Unknown(_)));
        let replay = replay.expect("replay must succeed");
        assert_eq!(session.trace().random, replay.trace().random);
        assert_eq!(
            serde_json::to_value(session.snapshot()).unwrap(),
            serde_json::to_value(replay.snapshot()).unwrap()
        );
    }

    // Part 2: Drive real compiled MoC 30118121 through Wave 1 (Unicorn 4053020 + 2023030)
    // into Wave 2 (Sam 302402009) and settle Sam via REAL `Monster_W3_Sam_00_TriggerBreak`
    // (`OnListenTurnEnd` -> `TriggerStanceCountDown`) -> NativeOutcome::Win!
    {
        let judge = ChallengeJudge::load(&mut loader, 30118121, 1028, false, None, &[])
            .expect("load 30118121 judge");
        let spec = BattleSetupSpec {
            stage_id: 30118121,
            team: starter_setup_team(),
            initial_sp: 5,
            ..BattleSetupSpec::default()
        };
        let mut sim = build_battle(&mut loader, &spec).expect("build 30118121");
        init_challenge_clock(&mut sim, 30118121, &judge);
        sim.world.set_free_run_rng_seed(Some(910535));
        for name in ["UID_1001", "UID_1002", "UID_1009", "UID_1105"] {
            if let Some(e) = sim.world.get_entity_mut(name) {
                e.base_atk = 500_000.0;
                e.base_max_hp = 500_000.0;
                e.current_hp = 500_000.0;
            }
        }

        let mut triggered_sam_break = false;
        let mut side_ended = false;
        for _ in 0..100 {
            if sim.world.current_wave == 2 && !triggered_sam_break {
                if let Some(sam_name) = sim
                    .world
                    .entities
                    .iter()
                    .find(|e| e.monster_id == 302402009 && e.current_hp > 0.0)
                    .map(|e| e.name.clone())
                {
                    if let Some(sam) = sim.world.get_entity_mut(&sam_name) {
                        sam.current_hp = 1.0;
                    }
                    sim.world
                        .grant_modifier_simple(
                            &sam_name,
                            "UID_1009",
                            "Monster_W3_Sam_00_TriggerBreak",
                        )
                        .unwrap();
                    triggered_sam_break = true;
                }
            }
            match sim.advance_strict(30).unwrap() {
                Advance::Decision(menu) => {
                    let step = pick_active_command(&menu);
                    sim.submit_strict(&step.anchor, &step.command).unwrap();
                }
                Advance::Truncated => continue,
                Advance::SideEnded => {
                    side_ended = true;
                    break;
                }
                other => panic!("unexpected advance on 30118121 Victory run: {other:?}"),
            }
        }
        assert!(
            triggered_sam_break,
            "expected Wave 2 Sam (302402009) to spawn and receive real Monster_W3_Sam_00_TriggerBreak"
        );
        assert!(side_ended, "expected 30118121 to reach Advance::SideEnded");

        let score = judge
            .check(&sim, u64::from(sim.world.challenge_turns_elapsed), true)
            .expect("real 30118121 Wave 1 + Sam TriggerBreak settlement must succeed")
            .expect("expected ChallengeScore");
        assert_eq!(score.node.outcome, NativeOutcome::Win);
    }
}
