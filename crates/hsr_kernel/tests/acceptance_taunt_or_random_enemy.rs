//! Isolated acceptance tests for `TauntOrRandomEnemy` and
//! `TauntOrRandomEnemyWithoutServant` target resolution.
//!
//! All expected behaviors are derived strictly from raw 4.8.0 game configs
//! (`Config/ConfigAbility/Monster/Monster_XP_Elite02_02_Ability.json`,
//! `Config/ConfigAbility/Monster/Monster_XP_Elite02_01_Ability.json`,
//! `Config/ConfigAbility/Activity/Activity_FateBoss_Ability.json`,
//! `Config/ConfigAbility/Avatar/Avatar_Boothill_00_Ability.json`,
//! `Config/ConfigAbility/Avatar/Avatar_Sparxie_00_Ability.json`,
//! `Config/ConfigGlobalModifier/GlobalModifier_Common_Specific.json`,
//! `ExcelOutput/StageConfig.json` stage `30102031`) and public `hsr_kernel`
//! / `hsr_data` contracts.

use hsr_data::{AbilityIndex, GameDataLoader};
use hsr_kernel::{
    axis::{
        session::{replay_axis, Boundary, Outcome, Session, Step},
        Avatar, BattleInput, ChallengeOptions, Endgame, Training,
    },
    entity::{Entity, EntityId},
    priority_table::ActionKind,
    simulator::{
        strict::{Advance, Command, Decision, Reject, Window},
        ActorSkillSet, TurnSimulator,
    },
    vm::random::{RandomKind, RandomPoint, RandomSource},
};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

fn resolve_tbgd_root() -> Option<PathBuf> {
    if let Some(env_dir) = std::env::var_os("HSR_AXIS_DATA") {
        let p = PathBuf::from(env_dir);
        if p.join("ExcelOutput").is_dir() && p.join("Config").is_dir() {
            return Some(p);
        }
    }
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for rel in ["data/TurnBasedGameData", "target/tbg-480"] {
        let p = repo.join(rel);
        if p.join("ExcelOutput").is_dir() && p.join("Config").is_dir() {
            return Some(p);
        }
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

fn load_common_taunt_modifiers(sim: &mut TurnSimulator) {
    // Exact schema from ConfigGlobalModifier/GlobalModifier_Common_Specific.json
    sim.world.bundle_mut().load_global_modifier_value(
        "MCommon_CTRL_Taunt",
        &json!({
            "TargetSelectRestrict": {
                "$type": "RPG.GameCore.TargetAlias",
                "Alias": "Caster"
            },
            "TargetSelectRestrictType": "EnemySelect",
            "BehaviorFlagList": [
                "Taunt",
                "RemoveWhenCasterDead",
                "RemoveWhenCasterUnstage"
            ],
            "Stacking": "Replace"
        }),
    );
    // Exact schema from ConfigAbility/Avatar/Avatar_Boothill_00_Ability.json
    sim.world.bundle_mut().load_global_modifier_value(
        "MAvatar_Boothill_00_DuelTarget",
        &json!({
            "TargetSelectRestrict": {
                "$type": "RPG.GameCore.TargetAlias",
                "Alias": "Caster"
            },
            "TargetSelectRestrictType": "EnemySelect",
            "BehaviorFlagList": [
                "Taunt",
                "RemoveWhenCasterDead",
                "KeepOnDeathrattle"
            ],
            "Stacking": "Replace"
        }),
    );
    // Exact schema from ConfigAbility/Avatar/Avatar_Sparxie_00_Ability.json:
    // TargetSelectRestrict without any "Taunt" BehaviorFlag and using a named alias.
    sim.world.bundle_mut().load_global_modifier_value(
        "MAvatar_Sparxie_00_Skill02_Taunt",
        &json!({
            "TargetSelectRestrict": {
                "$type": "RPG.GameCore.TargetAlias",
                "Alias": "Sparxie_Skill02TargetEntity"
            },
            "TargetSelectRestrictType": "EnemySelect"
        }),
    );
    // Synthetic taunt without RemoveWhenCasterDead so we can also test
    // target-alias filtering when a restricted target is dead/departed/unselectable.
    sim.world.bundle_mut().load_global_modifier_value(
        "Synthetic_Sticky_Taunt",
        &json!({
            "TargetSelectRestrict": {
                "$type": "RPG.GameCore.TargetAlias",
                "Alias": "Caster"
            },
            "TargetSelectRestrictType": "EnemySelect",
            "BehaviorFlagList": ["Taunt"],
            "Stacking": "Replace"
        }),
    );
    sim.world.bundle_mut().load_global_modifier_value(
        "MCommon_MindControl",
        &json!({
            "BehaviorFlagList": [
                "STAT_CTRL",
                "AvatarBreak",
                "RemoveWhenCasterDead",
                "RemoveWhenCasterUnstage",
                "DispelPriorityHigh",
                "Charm"
            ],
            "Stacking": "Replace"
        }),
    );
}

fn add_ally(sim: &mut TurnSimulator, id: u32, name: &str, aggro: f64, spawn_seq: usize) {
    let mut hero = Entity::new(EntityId(id), name, 65.0, 5000.0, false);
    hero.avatar_id = 1000 + id;
    hero.base_aggro = aggro;
    hero.energy = 0.0;
    hero.max_energy = 120.0;
    let mut skills = ActorSkillSet::ally("hero_basic", "hero_skill", "hero_ult");
    skills
        .skill_target_infos
        .insert("Skill01".into(), json!({"TargetType": "EnemySelect"}));
    skills
        .skill_target_infos
        .insert("Skill02".into(), json!({"TargetType": "EnemySelect"}));
    skills
        .skill_target_infos
        .insert("Skill03".into(), json!({"TargetType": "AllEnemy"}));
    sim.world
        .bundle_mut()
        .load_ability_value("hero_basic", &json!({"OnStart": []}));
    sim.world
        .bundle_mut()
        .load_ability_value("hero_skill", &json!({"OnStart": []}));
    sim.world
        .bundle_mut()
        .load_ability_value("hero_ult", &json!({"OnStart": []}));
    sim.add_entity(hero, skills);
    sim.set_entity_spawn_seq(name, spawn_seq);
}

fn add_memosprite(
    sim: &mut TurnSimulator,
    id: u32,
    name: &str,
    master: &str,
    aggro: f64,
    spawn_seq: usize,
) {
    let mut memo = Entity::new(EntityId(id), name, 35.0, 3000.0, false);
    memo.is_memosprite = true;
    memo.master_name = Some(master.to_string());
    memo.base_aggro = aggro;
    sim.add_entity(memo, ActorSkillSet::enemy(Vec::new()));
    sim.set_entity_spawn_seq(name, spawn_seq);
}

fn add_enemy_with_skill(
    sim: &mut TurnSimulator,
    id: u32,
    name: &str,
    speed: f64,
    spawn_seq: usize,
    entry_ability: &str,
) {
    let mut enemy = Entity::new(EntityId(id), name, speed, 5000.0, true);
    enemy.base_atk = 500.0;
    sim.add_entity(enemy, ActorSkillSet::enemy(vec![entry_ability.to_string()]));
    sim.set_entity_spawn_seq(name, spawn_seq);

    let ai_json = json!({
        "initial_ai_flag": 1,
        "has_one_more": false,
        "decisions": [{
            "decision_name": "UseSkill01",
            "ai_flag_condition": 1,
            "next_ai_flag": 1,
            "use_skills": ["Skill01"],
            "condition_predicates": [],
            "root_task": {
                "$type": "RPG.GameCore.SequenceConfig",
                "TaskList": [{"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill01"}]
            },
            "success_score": 1.0,
            "usability_axes": []
        }],
        "skills_by_key": {
            "Skill01": {
                "trigger_key": "Skill01",
                "skill_id": 202303001,
                "entry_ability": entry_ability,
                "delay_ratio": 1.0,
                "target_type": "AllEnemy",
                "skill_target_type": "AllEnemy",
                "is_passive": false,
                "has_damage": true,
                "sp_hit_base": 0.0
            }
        }
    });
    sim.set_enemy_ai_json(name, &ai_json.to_string()).unwrap();
}

fn damage_task(target_alias: &str) -> Value {
    json!({
        "$type": "RPG.GameCore.DamageByAttackProperty",
        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": target_alias},
        "AttackProperty": {
            "$type": "RPG.GameCore.AttackData",
            "DamageType": {"DamageType": "Wind"},
            "DamagePercentage": {"IsDynamic": false, "FixedValue": {"Value": 0.2}},
            "SPHitRatio": {"IsDynamic": false, "FixedValue": {"Value": 0.0}},
            "AttackType": "Normal"
        }
    })
}

fn single_retarget_ability(alias: &str) -> Value {
    json!({
        "TargetInfo": {"TargetType": "AllEnemy"},
        "OnStart": [{
            "$type": "RPG.GameCore.Retarget",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": alias},
            "ByRandom": true,
            "MaxNumber": {"IsDynamic": false, "FixedValue": {"Value": 1}},
            "TaskList": [damage_task("ParamEntity")]
        }]
    })
}

fn build_four_ally_sim(seed: u64, ability_name: &str, ability_doc: Value) -> TurnSimulator {
    let mut sim = TurnSimulator::new();
    sim.world.set_free_run_rng_seed(Some(seed));
    load_common_taunt_modifiers(&mut sim);
    sim.world
        .bundle_mut()
        .load_ability_value(ability_name, &ability_doc);

    // Extreme aggro disparity: hero_a has 10000x the aggro of hero_b/c/d.
    add_ally(&mut sim, 1, "hero_a", 10000.0, 1);
    add_ally(&mut sim, 2, "hero_b", 1.0, 2);
    add_ally(&mut sim, 3, "hero_c", 1.0, 3);
    add_ally(&mut sim, 4, "hero_d", 1.0, 4);
    add_enemy_with_skill(&mut sim, 10, "elite", 110.0, 10, ability_name);
    sim
}

fn run_enemy_turn_recording_hits(sim: &mut TurnSimulator) -> Vec<String> {
    let before = sim.world.damage_log.len();
    match sim.advance_strict(5).expect("enemy turn should succeed") {
        Advance::Decision(menu) => {
            assert!(
                menu.anchor.actor.starts_with("hero_"),
                "expected turn to advance to an ally after enemy turn, got {:?}",
                menu.anchor
            );
        }
        other => panic!("expected Advance::Decision after enemy turn, got {other:?}"),
    }
    sim.world.damage_log[before..]
        .iter()
        .map(|ev| ev.target_id.clone())
        .collect()
}

fn expect_retarget_chance(sim: &mut TurnSimulator) -> RandomPoint {
    match sim.advance_strict(5).expect("expected Retarget Chance") {
        Advance::Chance(pt) => {
            assert_eq!(pt.id.kind, RandomKind::Retarget);
            pt
        }
        other => panic!("expected Advance::Chance(Retarget), got {other:?}"),
    }
}

fn drain_enemy_turn_asserting_only_target(sim: &mut TurnSimulator, expected: &str) -> Vec<String> {
    let before = sim.world.damage_log.len();
    loop {
        match sim.advance_strict(5).expect("enemy turn should succeed") {
            Advance::Decision(menu) => {
                assert!(menu.anchor.actor.starts_with("hero_"));
                break;
            }
            Advance::Chance(pt) => {
                // If a paused draw appears on a forced target, it MUST only expose `expected`
                // with probability 1.0 — never any non-taunting candidate.
                assert_eq!(
                    pt.candidates.len(),
                    1,
                    "unexpected non-singleton draw: {pt:?}"
                );
                assert_eq!(pt.candidates[0].value, expected);
                assert!((pt.candidates[0].probability - 1.0).abs() < 1e-12);
                sim.resume_strict(&pt.id, None).unwrap();
            }
            other => panic!("unexpected boundary: {other:?}"),
        }
    }
    sim.world.damage_log[before..]
        .iter()
        .map(|ev| ev.target_id.clone())
        .collect()
}

// ---------------------------------------------------------------------------
// 1. Unrestricted `TauntOrRandomEnemy` & `TauntOrRandomEnemyWithoutServant`:
//    uniform 1/N distribution (no aggro weighting) + servant exclusion
// ---------------------------------------------------------------------------
#[test]
fn unrestricted_is_uniform_not_aggro_weighted() {
    let ab = single_retarget_ability("TauntOrRandomEnemy");
    let mut sim = build_four_ally_sim(910701, "Test_TauntOrRandom", ab.clone());

    let mut direct = sim.clone();
    let direct_hits = run_enemy_turn_recording_hits(&mut direct);
    assert_eq!(direct_hits.len(), 1);

    sim.world.pause_retargets(true).unwrap();
    let pt = expect_retarget_chance(&mut sim);
    assert_eq!(pt.id.actor, "elite");
    assert_eq!(pt.id.ability, "Test_TauntOrRandom");
    let vals: Vec<&str> = pt.candidates.iter().map(|c| c.value.as_str()).collect();
    assert_eq!(vals, ["hero_a", "hero_b", "hero_c", "hero_d"]);
    for c in &pt.candidates {
        assert!(
            (c.probability - 0.25).abs() < 1e-12,
            "TauntOrRandomEnemy must be uniform 0.25, not aggro-weighted: {c:?}"
        );
    }

    // Wrong anchor and illegal candidates must be rejected cleanly.
    let mut wrong_anchor = pt.id.clone();
    wrong_anchor.occurrence += 1;
    assert_eq!(
        sim.resume_strict(&wrong_anchor, None),
        Err(Reject::WrongAnchor)
    );
    assert!(matches!(
        sim.resume_strict(&pt.id, Some("elite")),
        Err(Reject::Illegal(_))
    ));

    // Forcing each candidate hits exactly that ally.
    for (idx, cand) in pt.candidates.iter().enumerate() {
        let mut branch = sim.clone();
        let before = branch.world.damage_log.len();
        assert_eq!(branch.resume_strict(&pt.id, Some(&cand.value)), Ok(None));
        let _ = run_enemy_turn_recording_hits(&mut branch);
        let hits: Vec<&str> = branch.world.damage_log[before..]
            .iter()
            .map(|ev| ev.target_id.as_str())
            .collect();
        assert_eq!(hits, [cand.value.as_str()]);
        let draw = &branch.world.random_events()[pt.cursor as usize];
        assert_eq!((draw.selected, draw.source), (idx, RandomSource::Forced));
    }

    // Natural resume matches unpaused run bit-for-bit.
    let before = sim.world.damage_log.len();
    assert_eq!(sim.resume_strict(&pt.id, None), Ok(None));
    let _ = run_enemy_turn_recording_hits(&mut sim);
    let resumed_hits: Vec<String> = sim.world.damage_log[before..]
        .iter()
        .map(|ev| ev.target_id.clone())
        .collect();
    assert_eq!(resumed_hits, direct_hits);
    assert_eq!(sim.world.random_events(), direct.world.random_events());

    // With a memosprite present: TauntOrRandomEnemy includes it (5 * 0.2),
    // while TauntOrRandomEnemyWithoutServant excludes it (4 * 0.25).
    let mut with_memo = build_four_ally_sim(910702, "Test_WithMemo", ab);
    add_memosprite(&mut with_memo, 5, "memo_a", "hero_a", 5000.0, 5);
    with_memo.world.pause_retargets(true).unwrap();
    let pt_with = expect_retarget_chance(&mut with_memo);
    let vals_with: Vec<&str> = pt_with
        .candidates
        .iter()
        .map(|c| c.value.as_str())
        .collect();
    assert_eq!(
        vals_with,
        ["hero_a", "hero_b", "hero_c", "hero_d", "memo_a"]
    );
    for c in &pt_with.candidates {
        assert!((c.probability - 0.2).abs() < 1e-12);
    }

    let ab_no_servant = single_retarget_ability("TauntOrRandomEnemyWithoutServant");
    let mut no_memo = build_four_ally_sim(910703, "Test_WithoutServant", ab_no_servant);
    add_memosprite(&mut no_memo, 5, "memo_a", "hero_a", 5000.0, 5);
    no_memo.world.pause_retargets(true).unwrap();
    let pt_no = expect_retarget_chance(&mut no_memo);
    let vals_no: Vec<&str> = pt_no.candidates.iter().map(|c| c.value.as_str()).collect();
    assert_eq!(vals_no, ["hero_a", "hero_b", "hero_c", "hero_d"]);
    for c in &pt_no.candidates {
        assert!((c.probability - 0.25).abs() < 1e-12);
    }
}

// ---------------------------------------------------------------------------
// 2. Caster Taunt (`MCommon_CTRL_Taunt`) & non-"Taunt" `TargetSelectRestrict`
//    (`MAvatar_Sparxie_00_Skill02_Taunt`) deterministically force the target
// ---------------------------------------------------------------------------
#[test]
fn caster_taunt_deterministically_forces_taunter_regardless_of_aggro() {
    let ab = single_retarget_ability("TauntOrRandomEnemy");

    // Subcase A: standard MCommon_CTRL_Taunt from lowest-aggro ally hero_b.
    for seed in 910710..910730 {
        let mut sim = build_four_ally_sim(seed, "Test_Taunted", ab.clone());
        sim.world
            .grant_modifier_simple("elite", "hero_b", "MCommon_CTRL_Taunt")
            .unwrap();
        let hits = run_enemy_turn_recording_hits(&mut sim);
        assert_eq!(
            hits,
            ["hero_b"],
            "seed {seed}: caster taunted by hero_b must deterministically hit hero_b"
        );
    }

    // Also verify paused mode never exposes non-taunting allies as candidates.
    let mut paused = build_four_ally_sim(910710, "Test_TauntedPaused", ab.clone());
    paused
        .world
        .grant_modifier_simple("elite", "hero_b", "MCommon_CTRL_Taunt")
        .unwrap();
    paused.world.pause_retargets(true).unwrap();
    let paused_hits = drain_enemy_turn_asserting_only_target(&mut paused, "hero_b");
    assert_eq!(paused_hits, ["hero_b"]);

    // Subcase B: Sparxie-style TargetSelectRestrict with NO "Taunt" BehaviorFlag
    // and non-Caster target alias ("Sparxie_Skill02TargetEntity" -> hero_c,
    // while modifier caster is hero_a!).
    for seed in 910730..910750 {
        let mut sim = build_four_ally_sim(seed, "Test_SparxieRestrict", ab.clone());
        sim.world
            .named_targets_map
            .insert("Sparxie_Skill02TargetEntity".into(), vec!["hero_c".into()]);
        sim.world
            .grant_modifier_simple("elite", "hero_a", "MAvatar_Sparxie_00_Skill02_Taunt")
            .unwrap();
        let hits = run_enemy_turn_recording_hits(&mut sim);
        assert_eq!(
            hits,
            ["hero_c"],
            "seed {seed}: TargetSelectRestrict without 'Taunt' flag must resolve alias to hero_c, not modifier caster hero_a"
        );
    }
}

// ---------------------------------------------------------------------------
// 3. Multi-hit `Monster_XP_Elite02_02_Skill01_Phase02` structure:
//    Hit 1 (`TauntOrRandomEnemy`) forced onto taunter; Hits 2-5 (`AllEnemy`) uniform
// ---------------------------------------------------------------------------
#[test]
fn multi_hit_skill01_first_hit_forced_remaining_hits_random() {
    let mut tasks = vec![json!({
        "$type": "RPG.GameCore.Retarget",
        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "TauntOrRandomEnemy"},
        "ByRandom": true,
        "MaxNumber": {"IsDynamic": false, "FixedValue": {"Value": 1}},
        "TaskList": [damage_task("ParamEntity")]
    })];
    for _ in 0..4 {
        tasks.push(json!({
            "$type": "RPG.GameCore.Retarget",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllEnemy"},
            "ByRandom": true,
            "MaxNumber": {"IsDynamic": false, "FixedValue": {"Value": 1}},
            "TaskList": [damage_task("ParamEntity")]
        }));
    }
    let skill01_doc = json!({
        "TargetInfo": {"TargetType": "AllEnemy"},
        "OnStart": tasks
    });

    let mut follow_up_targets = BTreeSet::new();
    for seed in 910750..910766 {
        let mut sim = build_four_ally_sim(seed, "Test_Elite02_02_Skill01", skill01_doc.clone());
        sim.world
            .grant_modifier_simple("elite", "hero_b", "MCommon_CTRL_Taunt")
            .unwrap();
        let hits = run_enemy_turn_recording_hits(&mut sim);
        assert_eq!(hits.len(), 5, "expected 5 hits in Skill01");
        assert_eq!(
            hits[0], "hero_b",
            "seed {seed}: Hit 1 (TauntOrRandomEnemy) must lock onto taunter hero_b"
        );
        for target in &hits[1..] {
            follow_up_targets.insert(target.clone());
        }
    }
    assert!(
        follow_up_targets.len() >= 3,
        "Hits 2-5 (AllEnemy) must remain random across allies, got only {follow_up_targets:?}"
    );

    // Verify paused Retarget stops on Hits 2-5 offer all 4 allies at uniform 0.25.
    let mut paused = build_four_ally_sim(910750, "Test_Elite02_02_Skill01", skill01_doc);
    paused
        .world
        .grant_modifier_simple("elite", "hero_b", "MCommon_CTRL_Taunt")
        .unwrap();
    paused.world.pause_retargets(true).unwrap();
    let mut random_stops = 0usize;
    loop {
        match paused.advance_strict(5).unwrap() {
            Advance::Decision(_) => break,
            Advance::Chance(pt) => {
                assert_eq!(pt.id.kind, RandomKind::Retarget);
                if pt.candidates.len() == 1 {
                    assert_eq!(pt.candidates[0].value, "hero_b");
                } else {
                    let vals: Vec<&str> = pt.candidates.iter().map(|c| c.value.as_str()).collect();
                    assert_eq!(vals, ["hero_a", "hero_b", "hero_c", "hero_d"]);
                    assert!(pt
                        .candidates
                        .iter()
                        .all(|c| (c.probability - 0.25).abs() < 1e-12));
                    random_stops += 1;
                }
                paused.resume_strict(&pt.id, None).unwrap();
            }
            other => panic!("unexpected boundary: {other:?}"),
        }
    }
    assert_eq!(
        random_stops, 4,
        "Hits 2-5 must each emit a 4-way uniform Retarget draw"
    );
}

// ---------------------------------------------------------------------------
// 4. Pool-target restriction (Boothill Duel on another enemy) MUST NOT error
//    or force-lock an untaunted caster
// ---------------------------------------------------------------------------
#[test]
fn pool_target_restriction_does_not_affect_untaunted_caster() {
    let ab = single_retarget_ability("TauntOrRandomEnemy");

    let mut paused = build_four_ally_sim(910770, "Test_BoothillIsolation", ab.clone());
    add_enemy_with_skill(
        &mut paused,
        11,
        "dueling_enemy",
        60.0,
        11,
        "Test_BoothillIsolation",
    );
    // Boothill Duel: hero_a restricted to dueling_enemy, dueling_enemy restricted to hero_a.
    // Acting enemy `elite` has NO restriction on itself.
    paused
        .world
        .grant_modifier_simple("hero_a", "dueling_enemy", "MAvatar_Boothill_00_DuelTarget")
        .unwrap();
    paused
        .world
        .grant_modifier_simple("dueling_enemy", "hero_a", "MAvatar_Boothill_00_DuelTarget")
        .unwrap();

    paused.world.pause_retargets(true).unwrap();
    let pt = expect_retarget_chance(&mut paused);
    let vals: Vec<&str> = pt.candidates.iter().map(|c| c.value.as_str()).collect();
    assert_eq!(vals, ["hero_a", "hero_b", "hero_c", "hero_d"]);
    for c in &pt.candidates {
        assert!((c.probability - 0.25).abs() < 1e-12);
    }

    let mut seen = BTreeSet::new();
    for seed in 910770..910794 {
        let mut sim = build_four_ally_sim(seed, "Test_BoothillIsolation", ab.clone());
        add_enemy_with_skill(
            &mut sim,
            11,
            "dueling_enemy",
            60.0,
            11,
            "Test_BoothillIsolation",
        );
        sim.world
            .grant_modifier_simple("hero_a", "dueling_enemy", "MAvatar_Boothill_00_DuelTarget")
            .unwrap();
        sim.world
            .grant_modifier_simple("dueling_enemy", "hero_a", "MAvatar_Boothill_00_DuelTarget")
            .unwrap();
        let hits = run_enemy_turn_recording_hits(&mut sim);
        assert_eq!(hits.len(), 1);
        seen.insert(hits[0].clone());
    }
    assert!(
        seen.len() >= 3,
        "untaunted enemy must draw uniformly across allies even when hero_a is dueling another enemy; got {seen:?}"
    );
}

// ---------------------------------------------------------------------------
// 5. Invalid / excluded taunt target (dead, departed, unselectable, servant
//    under WithoutServant, or excluded by Retarget.Predicate)
// ---------------------------------------------------------------------------
#[test]
fn invalid_or_excluded_taunt_target_falls_back_to_uniform_pool() {
    let ab = single_retarget_ability("TauntOrRandomEnemy");

    // Subcase A: dead taunter (sticky taunt without RemoveWhenCasterDead).
    {
        let mut sim = build_four_ally_sim(910801, "Test_DeadTaunter", ab.clone());
        sim.world
            .grant_modifier_simple("elite", "hero_b", "Synthetic_Sticky_Taunt")
            .unwrap();
        sim.world.get_entity_mut("hero_b").unwrap().current_hp = 0.0;
        sim.world.pause_retargets(true).unwrap();
        let pt = expect_retarget_chance(&mut sim);
        let vals: Vec<&str> = pt.candidates.iter().map(|c| c.value.as_str()).collect();
        assert_eq!(vals, ["hero_a", "hero_c", "hero_d"]);
        assert!(pt
            .candidates
            .iter()
            .all(|c| (c.probability - 1.0 / 3.0).abs() < 1e-12));
    }

    // Subcase B: departed taunter.
    {
        let mut sim = build_four_ally_sim(910802, "Test_DepartedTaunter", ab.clone());
        sim.world
            .grant_modifier_simple("elite", "hero_b", "Synthetic_Sticky_Taunt")
            .unwrap();
        sim.world.get_entity_mut("hero_b").unwrap().is_departed = true;
        sim.world.pause_retargets(true).unwrap();
        let pt = expect_retarget_chance(&mut sim);
        let vals: Vec<&str> = pt.candidates.iter().map(|c| c.value.as_str()).collect();
        assert_eq!(vals, ["hero_a", "hero_c", "hero_d"]);
        assert!(pt
            .candidates
            .iter()
            .all(|c| (c.probability - 1.0 / 3.0).abs() < 1e-12));
    }

    // Subcase C: unselectable taunter.
    {
        let mut sim = build_four_ally_sim(910803, "Test_UnselectableTaunter", ab.clone());
        sim.world
            .grant_modifier_simple("elite", "hero_b", "Synthetic_Sticky_Taunt")
            .unwrap();
        sim.world.get_entity_mut("hero_b").unwrap().is_unselectable = true;
        sim.world.pause_retargets(true).unwrap();
        let pt = expect_retarget_chance(&mut sim);
        let vals: Vec<&str> = pt.candidates.iter().map(|c| c.value.as_str()).collect();
        assert_eq!(vals, ["hero_a", "hero_c", "hero_d"]);
        assert!(pt
            .candidates
            .iter()
            .all(|c| (c.probability - 1.0 / 3.0).abs() < 1e-12));
    }

    // Subcase D: memosprite taunter under TauntOrRandomEnemyWithoutServant.
    {
        let ab_no_serv = single_retarget_ability("TauntOrRandomEnemyWithoutServant");
        let mut sim = build_four_ally_sim(910804, "Test_ServantTaunter", ab_no_serv);
        add_memosprite(&mut sim, 5, "memo_a", "hero_a", 5000.0, 5);
        sim.world
            .grant_modifier_simple("elite", "memo_a", "MCommon_CTRL_Taunt")
            .unwrap();
        sim.world.pause_retargets(true).unwrap();
        let pt = expect_retarget_chance(&mut sim);
        let vals: Vec<&str> = pt.candidates.iter().map(|c| c.value.as_str()).collect();
        assert_eq!(vals, ["hero_a", "hero_b", "hero_c", "hero_d"]);
        assert!(pt
            .candidates
            .iter()
            .all(|c| (c.probability - 0.25).abs() < 1e-12));
    }

    // Subcase E: Retarget with Predicate excluding taunter hero_b (Activity_FateBoss pattern).
    {
        let pred_ab = json!({
            "TargetInfo": {"TargetType": "AllEnemy"},
            "OnStart": [{
                "$type": "RPG.GameCore.Retarget",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "TauntOrRandomEnemy"},
                "Predicate": {
                    "$type": "RPG.GameCore.ByIsContainModifier",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                    "ModifierName": {"Value": "AlreadyHit"},
                    "Inverse": true
                },
                "ByRandom": true,
                "MaxNumber": {"IsDynamic": false, "FixedValue": {"Value": 1}},
                "TaskList": [damage_task("ParamEntity")],
                "FailedTaskList": [{
                    "$type": "RPG.GameCore.AddModifier",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                    "ModifierName": {"Value": "FallbackFired"}
                }]
            }]
        });

        let mut sim = build_four_ally_sim(910805, "Test_PredExcluded", pred_ab.clone());
        sim.world
            .bundle_mut()
            .load_global_modifier_value("AlreadyHit", &json!({}));
        sim.world
            .bundle_mut()
            .load_global_modifier_value("FallbackFired", &json!({}));
        sim.world
            .grant_modifier_simple("elite", "hero_b", "MCommon_CTRL_Taunt")
            .unwrap();
        sim.world
            .grant_modifier_simple("hero_b", "elite", "AlreadyHit")
            .unwrap();

        let hits = run_enemy_turn_recording_hits(&mut sim);
        assert!(
            !hits.iter().any(|t| t == "hero_b"),
            "Predicate excluding hero_b must never be violated, got hits={hits:?}"
        );
        if hits.is_empty() {
            assert!(
                sim.world
                    .modifier_engine
                    .has_modifier("elite", "FallbackFired", None),
                "empty post-Predicate match must invoke FailedTaskList"
            );
        }

        // If ALL 4 allies have AlreadyHit, FailedTaskList MUST run and zero hits occur.
        let mut sim_all = build_four_ally_sim(910806, "Test_PredAllExcluded", pred_ab);
        sim_all
            .world
            .bundle_mut()
            .load_global_modifier_value("AlreadyHit", &json!({}));
        sim_all
            .world
            .bundle_mut()
            .load_global_modifier_value("FallbackFired", &json!({}));
        sim_all
            .world
            .grant_modifier_simple("elite", "hero_b", "MCommon_CTRL_Taunt")
            .unwrap();
        for ally in ["hero_a", "hero_b", "hero_c", "hero_d"] {
            sim_all
                .world
                .grant_modifier_simple(ally, "elite", "AlreadyHit")
                .unwrap();
        }
        let hits_all = run_enemy_turn_recording_hits(&mut sim_all);
        assert!(hits_all.is_empty());
        assert!(sim_all
            .world
            .modifier_engine
            .has_modifier("elite", "FallbackFired", None));
    }
}

// ---------------------------------------------------------------------------
// 6. Taunt removal lifecycle (dispel & `RemoveWhenCasterDead`) and
//    cross-caster replacement (`Stacking: Replace`)
// ---------------------------------------------------------------------------
#[test]
fn taunt_dispel_and_remove_when_caster_dead_lifecycle() {
    let ab = single_retarget_ability("TauntOrRandomEnemy");

    // Step 1: hero_b taunts -> hits hero_b.
    let mut base = build_four_ally_sim(910811, "Test_Lifecycle", ab);
    base.world
        .grant_modifier_simple("elite", "hero_b", "MCommon_CTRL_Taunt")
        .unwrap();
    {
        let mut s1 = base.clone();
        assert_eq!(run_enemy_turn_recording_hits(&mut s1), ["hero_b"]);
    }

    // Step 2: Dispel MCommon_CTRL_Taunt -> reverts to uniform 4-way draw.
    {
        let mut s2 = base.clone();
        let uids = s2
            .world
            .modifier_engine
            .get_owner_modifier_uids("elite", Some("MCommon_CTRL_Taunt"));
        assert!(!uids.is_empty());
        let bundle = s2.world.bundle.clone();
        for uid in uids {
            s2.world.modifier_engine.destroy_modifier(&bundle, uid);
        }
        s2.world.pause_retargets(true).unwrap();
        let pt = expect_retarget_chance(&mut s2);
        let vals: Vec<&str> = pt.candidates.iter().map(|c| c.value.as_str()).collect();
        assert_eq!(vals, ["hero_a", "hero_b", "hero_c", "hero_d"]);
        assert!(pt
            .candidates
            .iter()
            .all(|c| (c.probability - 0.25).abs() < 1e-12));
    }

    // Step 3: ForceKill taunter hero_b -> RemoveWhenCasterDead strips taunt,
    // reverting to uniform 1/3 over [hero_a, hero_c, hero_d].
    {
        let mut s3 = base.clone();
        let mut ctx = hsr_kernel::vm::target_alias::ExecutionContext::new("elite", "KillTaunter");
        s3.world
            .execute_task(
                &json!({
                    "$type": "RPG.GameCore.ForceKill",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "hero_b"}
                }),
                &mut ctx,
            )
            .unwrap();
        assert!(
            !s3.world
                .modifier_engine
                .has_modifier("elite", "MCommon_CTRL_Taunt", None),
            "RemoveWhenCasterDead must remove MCommon_CTRL_Taunt when hero_b dies"
        );
        s3.world.pause_retargets(true).unwrap();
        let pt = expect_retarget_chance(&mut s3);
        let vals: Vec<&str> = pt.candidates.iter().map(|c| c.value.as_str()).collect();
        assert_eq!(vals, ["hero_a", "hero_c", "hero_d"]);
        assert!(pt
            .candidates
            .iter()
            .all(|c| (c.probability - 1.0 / 3.0).abs() < 1e-12));
    }
}

#[test]
fn taunt_replace_updates_caster_on_cross_caster_reapply() {
    let ab = single_retarget_ability("TauntOrRandomEnemy");
    let mut base = build_four_ally_sim(910812, "Test_TauntReplace", ab);

    // hero_b applies MCommon_CTRL_Taunt (raw GlobalModifier Stacking: "Replace").
    base.world
        .grant_modifier_simple("elite", "hero_b", "MCommon_CTRL_Taunt")
        .unwrap();
    {
        let mut s1 = base.clone();
        assert_eq!(run_enemy_turn_recording_hits(&mut s1), ["hero_b"]);
    }

    // hero_c applies MCommon_CTRL_Taunt -> Stacking: "Replace" must replace the
    // taunter caster from hero_b to hero_c so TauntOrRandomEnemy forces hero_c.
    base.world
        .grant_modifier_simple("elite", "hero_c", "MCommon_CTRL_Taunt")
        .unwrap();
    {
        let mut s2 = base.clone();
        assert_eq!(
            run_enemy_turn_recording_hits(&mut s2),
            ["hero_c"],
            "Stacking: Replace on MCommon_CTRL_Taunt must switch taunter caster from hero_b to hero_c"
        );
    }

    // Killing the new taunter hero_c must trigger RemoveWhenCasterDead.
    {
        let mut s3 = base.clone();
        let mut ctx = hsr_kernel::vm::target_alias::ExecutionContext::new("elite", "KillTaunter");
        s3.world
            .execute_task(
                &json!({
                    "$type": "RPG.GameCore.ForceKill",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "hero_c"}
                }),
                &mut ctx,
            )
            .unwrap();
        assert!(
            !s3.world
                .modifier_engine
                .has_modifier("elite", "MCommon_CTRL_Taunt", None),
            "RemoveWhenCasterDead must remove replaced MCommon_CTRL_Taunt when hero_c dies"
        );
        s3.world.pause_retargets(true).unwrap();
        let pt = expect_retarget_chance(&mut s3);
        let vals: Vec<&str> = pt.candidates.iter().map(|c| c.value.as_str()).collect();
        assert_eq!(vals, ["hero_a", "hero_b", "hero_d"]);
        assert!(pt
            .candidates
            .iter()
            .all(|c| (c.probability - 1.0 / 3.0).abs() < 1e-12));
    }
}

// ---------------------------------------------------------------------------
// 7. Non-`Retarget` callers: `FireProjectile` (`Monster_XP_Elite02_01`) and
//    `TurnInsertAbility` (`Activity_FateBoss`) directly using `TauntOrRandomEnemy`
// ---------------------------------------------------------------------------
#[test]
fn non_retarget_callers_fire_projectile_and_turn_insert() {
    // Subcase A: FireProjectile inside RetargetPerSequence targeting TauntOrRandomEnemy
    // (exact structure of raw Monster_XP_Elite02_01_Skill04_Phase02).
    let proj_ab = json!({
        "TargetInfo": {"TargetType": "AllEnemy"},
        "OnStart": [{
            "$type": "RPG.GameCore.RetargetPerSequence",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllEnemy"},
            "SequenceList": [{
                "TaskList": [{
                    "$type": "RPG.GameCore.FireProjectile",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "TauntOrRandomEnemy"},
                    "Projectile": {"Behavior": "Parabola", "FlyTime": {"IsDynamic": false, "FixedValue": {"Value": 0.1}}},
                    "OnProjectileHit": [damage_task("ProjectileHitEntity")],
                    "WaitProjectileFinish": true
                }]
            }]
        }]
    });
    {
        let mut untaunted = build_four_ally_sim(910821, "Test_ProjUntaunted", proj_ab.clone());
        untaunted.world.pause_retargets(true).unwrap();
        let pt = expect_retarget_chance(&mut untaunted);
        let vals: Vec<&str> = pt.candidates.iter().map(|c| c.value.as_str()).collect();
        assert_eq!(vals, ["hero_a", "hero_b", "hero_c", "hero_d"]);
        assert!(pt
            .candidates
            .iter()
            .all(|c| (c.probability - 0.25).abs() < 1e-12));
    }
    for seed in 910822..910834 {
        let mut sim = build_four_ally_sim(seed, "Test_ProjTaunted", proj_ab.clone());
        sim.world
            .grant_modifier_simple("elite", "hero_b", "MCommon_CTRL_Taunt")
            .unwrap();
        let hits = run_enemy_turn_recording_hits(&mut sim);
        assert_eq!(
            hits,
            ["hero_b"],
            "seed {seed}: FireProjectile(TauntOrRandomEnemy) must honor caster taunt"
        );
    }

    // Subcase B: TurnInsertAbility directly using AbilityTarget: TauntOrRandomEnemy.
    let insert_entry = json!({
        "TargetInfo": {"TargetType": "AllEnemy"},
        "OnStart": [{
            "$type": "RPG.GameCore.TurnInsertAbility",
            "AbilityName": {"Value": "Test_InsertedHit"},
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
            "AbilityTarget": {"$type": "RPG.GameCore.TargetAlias", "Alias": "TauntOrRandomEnemy"},
            "InsertAbilityPriority": "MonsterChangeState",
            "CanRunOnUnselectableTarget": true
        }]
    });
    let inserted_hit = json!({
        "TargetInfo": {"TargetType": "InherentTargetEntity"},
        "OnStart": [damage_task("AbilityTargetEntity")]
    });
    {
        let mut untaunted =
            build_four_ally_sim(910840, "Test_InsertUntaunted", insert_entry.clone());
        untaunted
            .world
            .bundle_mut()
            .load_ability_value("Test_InsertedHit", &inserted_hit);
        untaunted.world.pause_retargets(true).unwrap();
        let pt = expect_retarget_chance(&mut untaunted);
        let vals: Vec<&str> = pt.candidates.iter().map(|c| c.value.as_str()).collect();
        assert_eq!(vals, ["hero_a", "hero_b", "hero_c", "hero_d"]);
        assert!(pt
            .candidates
            .iter()
            .all(|c| (c.probability - 0.25).abs() < 1e-12));
    }
    for seed in 910841..910853 {
        let mut sim = build_four_ally_sim(seed, "Test_InsertTaunted", insert_entry.clone());
        sim.world
            .bundle_mut()
            .load_ability_value("Test_InsertedHit", &inserted_hit);
        sim.world
            .grant_modifier_simple("elite", "hero_c", "MCommon_CTRL_Taunt")
            .unwrap();
        let hits = run_enemy_turn_recording_hits(&mut sim);
        assert_eq!(
            hits,
            ["hero_c"],
            "seed {seed}: TurnInsertAbility(AbilityTarget: TauntOrRandomEnemy) must honor caster taunt"
        );
    }
}

// ---------------------------------------------------------------------------
// 8. Negative / anti-masking: Charm precedence NEVER silently hits the wrong team
// ---------------------------------------------------------------------------
#[test]
fn charm_precedence_fails_closed_or_respects_charm_never_silent_wrong_team() {
    let ab = single_retarget_ability("TauntOrRandomEnemy");

    // Subcase A: active in_charm_action + charm_target_override pointing to fellow enemy.
    {
        let mut sim = build_four_ally_sim(910861, "Test_CharmOverride", ab.clone());
        add_enemy_with_skill(&mut sim, 12, "enemy_ally", 50.0, 12, "Test_CharmOverride");
        sim.world.in_charm_action = true;
        sim.world.charm_target_override = Some("enemy_ally".into());
        match sim.advance_strict(5) {
            Err(_) => {
                // Failing closed on unmodeled charm interaction is acceptable;
                // no light-team hero may have been damaged.
                assert!(sim.world.damage_log.is_empty());
            }
            Ok(_) => {
                assert!(
                    !sim.world.damage_log.is_empty()
                        && sim
                            .world
                            .damage_log
                            .iter()
                            .all(|ev| ev.target_id == "enemy_ally"),
                    "if resolved under Charm override, must hit enemy_ally and NEVER a light hero: {:?}",
                    sim.world.damage_log
                );
            }
        }
    }

    // Subcase B: active MCommon_MindControl ("Charm" behavior flag) on caster.
    {
        let mut sim = build_four_ally_sim(910862, "Test_CharmModifier", ab);
        sim.world
            .grant_modifier_simple("elite", "hero_a", "MCommon_MindControl")
            .unwrap();
        let mut ctx =
            hsr_kernel::vm::target_alias::ExecutionContext::new("elite", "Test_CharmModifier");
        let task = json!({
            "$type": "RPG.GameCore.Retarget",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "TauntOrRandomEnemy"},
            "ByRandom": true,
            "MaxNumber": {"IsDynamic": false, "FixedValue": {"Value": 1}},
            "TaskList": [damage_task("ParamEntity")]
        });
        let res = sim.world.execute_task(&task, &mut ctx);
        match res {
            Err(_) => {
                assert!(sim.world.damage_log.is_empty());
            }
            Ok(()) => {
                assert!(
                    sim.world
                        .damage_log
                        .iter()
                        .all(|ev| !ev.target_id.starts_with("hero_")),
                    "Charmed caster must never silently hit normal opposing light heroes: {:?}",
                    sim.world.damage_log
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 9. Real-data non-blind MoC 30108011 (Wave 1 `2023030` `Skill01_Phase02`)
//    with Preservation Trailblazer (8003) and Boothill (1315)
// ---------------------------------------------------------------------------
fn pick_non_blind_command(
    menu: &Decision,
    prefer_actor: &str,
    prefer_skill_target: Option<&str>,
    avoid_enemy_basic: &str,
) -> Step {
    // Wait on insert/after windows unless primary/confirm.
    if let Some(wait) = menu.legal.iter().find(|c| matches!(c, Command::Wait)) {
        return Step {
            anchor: menu.anchor.clone(),
            command: wait.clone(),
        };
    }
    if let Some(confirm) = menu.legal.iter().find(|c| matches!(c, Command::Confirm)) {
        return Step {
            anchor: menu.anchor.clone(),
            command: confirm.clone(),
        };
    }
    // When prefer_actor has its primary turn, cast Skill02 (Taunt / Standoff).
    if menu.anchor.actor == prefer_actor && menu.anchor.window == Window::Primary {
        if let Some(cmd) = menu.legal.iter().find(|c| match c {
            Command::Cast {
                kind: ActionKind::Skill,
                skill_key,
                targets,
                ..
            } if skill_key == "Skill02" => match prefer_skill_target {
                Some(t) => targets.iter().any(|x| x == t),
                None => true,
            },
            _ => false,
        }) {
            return Step {
                anchor: menu.anchor.clone(),
                command: cmd.clone(),
            };
        }
    }
    // Avoid killing `avoid_enemy_basic` so 2023030 stays alive to execute Skill01_Phase02.
    if let Some(cmd) = menu.legal.iter().find(|c| match c {
        Command::Cast {
            kind: ActionKind::Basic,
            targets,
            ..
        } => targets.iter().all(|t| t != avoid_enemy_basic),
        _ => false,
    }) {
        return Step {
            anchor: menu.anchor.clone(),
            command: cmd.clone(),
        };
    }
    // Otherwise pick Basic (preferring first legal basic or fallback first legal command).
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

fn find_enemy_by_template(session: &Session, template_digits: &str) -> String {
    session
        .snapshot()
        .units
        .iter()
        .find(|u| u.entity.is_enemy && u.entity.name.contains(template_digits))
        .map(|u| u.entity.name.clone())
        .unwrap_or_else(|| {
            let names: Vec<String> = session
                .snapshot()
                .units
                .iter()
                .filter(|u| u.entity.is_enemy)
                .map(|u| u.entity.name.clone())
                .collect();
            panic!("expected enemy containing {template_digits}, found {names:?}")
        })
}

#[test]
#[ignore = "requires TBGD 4.8.0"]
fn real_data_moc_30108011_taunted_and_dueling_elite02_02() {
    let Some(root) = resolve_tbgd_root() else {
        panic!("TBGD 4.8.0 data root not found; set HSR_AXIS_DATA");
    };
    let index = AbilityIndex::load_with_cache(&root, None).unwrap();
    let mut loader = GameDataLoader::with_ability_index(root, index.into());

    // -----------------------------------------------------------------------
    // Subcase A: Preservation Trailblazer (8003) casts Skill02 (MCommon_CTRL_Taunt)
    // in Wave 1 of MoC 30108011 (GroupID 1018, Lv 68) before 2023030 casts
    // Monster_XP_Elite02_02_Skill01_Phase02.
    // -----------------------------------------------------------------------
    {
        let input = BattleInput {
            avatars: vec![
                non_blind_avatar(8003, 20003), // Preservation Trailblazer
                non_blind_avatar(1002, 20000), // Dan Heng
                non_blind_avatar(1009, 20005), // Asta
                non_blind_avatar(1105, 20001), // Natasha
            ],
            stage_id: 30108011,
            endgame: Endgame::MemoryOfChaos(ChallengeOptions {
                group_id: 1018,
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
        let seed = 910791;
        let mut session = Session::new(&input, &mut loader, seed).unwrap();
        let elite_id = find_enemy_by_template(&session, "2023030");
        let mut verified_taunted_first_hit = false;

        for _ in 0..200 {
            let snap_before = session.snapshot();
            let taunted_before_advance = snap_before.modifiers.iter().any(|m| {
                m.owner == elite_id && m.name == "MCommon_CTRL_Taunt" && m.caster == "UID_8003"
            });
            let prev_dmg_len = session.trace().damage.len();

            match session.advance() {
                Boundary::Decision(menu) => {
                    if taunted_before_advance {
                        let slice = &session.trace().damage[prev_dmg_len..];
                        if let Some(first_hit) = slice.iter().find(|d| {
                            d.actor == elite_id
                                && d.ability == "Monster_XP_Elite02_02_Skill01_Phase02"
                        }) {
                            assert_eq!(
                                first_hit.target, "UID_8003",
                                "Taunted {elite_id} Skill01 FirstHit must target taunter UID_8003"
                            );
                            verified_taunted_first_hit = true;
                            break;
                        }
                    }
                    let step = pick_non_blind_command(&menu, "UID_8003", None, &elite_id);
                    session.submit(&step).unwrap();
                }
                Boundary::Terminal(_) => break,
                Boundary::Unknown(gap) => {
                    panic!("MoC 30108011 (8003) hit unexpected Unknown gap: {gap:?}");
                }
                other => panic!("unexpected boundary: {other:?}"),
            }
        }
        assert!(
            verified_taunted_first_hit,
            "expected to observe taunted {elite_id} Skill01_Phase02 FirstHit on UID_8003"
        );

        let (review, replay) = replay_axis(&input, &mut loader, session.prefix(), seed);
        assert_eq!(review.consumed, session.prefix().len());
        let replay = replay.expect("replay must succeed");
        assert_eq!(session.trace().random, replay.trace().random);
        assert_eq!(
            serde_json::to_value(session.snapshot()).unwrap(),
            serde_json::to_value(replay.snapshot()).unwrap()
        );
    }

    // -----------------------------------------------------------------------
    // Subcase B: Boothill (1315) enters Standoff (MAvatar_Boothill_00_DuelTarget)
    // in Wave 1 of MoC 30108011:
    //   (i) Duels 2022020 -> untaunted 2023030 Skill01_Phase02 resolves
    //       uniformly across all 4 allies with zero error.
    //   (ii) Duels 2023030 -> taunted 2023030 Skill01_Phase02 locks FirstHit
    //       onto UID_1315 with zero error.
    // -----------------------------------------------------------------------
    let boothill_input = BattleInput {
        avatars: vec![
            non_blind_avatar(1315, 20000), // Boothill
            non_blind_avatar(1002, 20000), // Dan Heng
            non_blind_avatar(1009, 20005), // Asta
            non_blind_avatar(1105, 20001), // Natasha
        ],
        stage_id: 30108011,
        endgame: Endgame::MemoryOfChaos(ChallengeOptions {
            group_id: 1018,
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

    for (duel_template, seed, expect_locked_on_boothill) in [
        ("2022020", 910792_u64, false),
        ("2023030", 910793_u64, true),
    ] {
        let mut session = Session::new(&boothill_input, &mut loader, seed).unwrap();
        let elite_id = find_enemy_by_template(&session, "2023030");
        let duel_target = find_enemy_by_template(&session, duel_template);
        let mut duel_cast = false;
        let mut observed_skill01 = false;
        let mut saw_uniform_first_hit = false;
        let mut prev_dmg_len = 0usize;

        for _ in 0..200 {
            if duel_cast && !expect_locked_on_boothill {
                session.pause_retargets(true).unwrap();
            }

            match session.advance() {
                Boundary::Decision(menu) => {
                    let trace_len = session.trace().damage.len();
                    if duel_cast && trace_len > prev_dmg_len {
                        let slice = &session.trace().damage[prev_dmg_len..];
                        if let Some(first_hit) = slice.iter().find(|d| {
                            d.actor == elite_id
                                && d.ability == "Monster_XP_Elite02_02_Skill01_Phase02"
                        }) {
                            if expect_locked_on_boothill {
                                assert_eq!(
                                    first_hit.target, "UID_1315",
                                    "Duel-targeted {elite_id} Skill01 FirstHit must target UID_1315"
                                );
                            }
                            observed_skill01 = true;
                            break;
                        }
                    }
                    prev_dmg_len = trace_len;

                    let step =
                        pick_non_blind_command(&menu, "UID_1315", Some(&duel_target), &elite_id);
                    if menu.anchor.actor == "UID_1315"
                        && matches!(
                            &step.command,
                            Command::Cast {
                                kind: ActionKind::Skill,
                                skill_key,
                                ..
                            } if skill_key == "Skill02"
                        )
                    {
                        duel_cast = true;
                    }
                    session.submit(&step).unwrap();
                }
                Boundary::Chance(pt) => {
                    if pt.id.actor == elite_id
                        && pt.id.ability == "Monster_XP_Elite02_02_Skill01_Phase02"
                        && pt.id.kind == RandomKind::Retarget
                        && !saw_uniform_first_hit
                    {
                        let alive_allies: Vec<String> = session
                            .snapshot()
                            .units
                            .iter()
                            .filter(|u| {
                                !u.entity.is_enemy
                                    && !u.entity.is_battle_event
                                    && !u.entity.is_countdown
                                    && !u.entity.is_unselectable
                                    && u.entity.current_hp > 0.0
                            })
                            .map(|u| u.entity.name.clone())
                            .collect();
                        let cand_names: Vec<String> =
                            pt.candidates.iter().map(|c| c.value.clone()).collect();
                        assert_eq!(cand_names, alive_allies);
                        let expected_p = 1.0 / alive_allies.len() as f64;
                        assert!(pt
                            .candidates
                            .iter()
                            .all(|c| (c.probability - expected_p).abs() < 1e-12));
                        saw_uniform_first_hit = true;
                    }
                    session.resolve_random(&pt.id, None).unwrap();
                }
                Boundary::Terminal(_) => break,
                Boundary::Unknown(gap) => {
                    panic!(
                        "MoC 30108011 (1315 duel {duel_target}) hit unexpected Unknown gap: {gap:?}"
                    );
                }
                other => panic!("unexpected boundary: {other:?}"),
            }
        }

        assert!(
            duel_cast && observed_skill01,
            "duel {duel_target}: expected Boothill Skill02 and {elite_id} Skill01_Phase02 to execute"
        );
        if !expect_locked_on_boothill {
            assert!(
                saw_uniform_first_hit,
                "expected untaunted {elite_id} Skill01_Phase02 FirstHit to pause as uniform Retarget draw"
            );
        }

        let (review, replay) = replay_axis(&boothill_input, &mut loader, session.prefix(), seed);
        assert_eq!(review.consumed, session.prefix().len());
        assert!(!matches!(review.outcome, Outcome::Unknown(_)));
        let replay = replay.expect("replay must succeed");
        assert_eq!(session.trace().random, replay.trace().random);
        assert_eq!(
            serde_json::to_value(session.snapshot()).unwrap(),
            serde_json::to_value(replay.snapshot()).unwrap()
        );
    }
}
