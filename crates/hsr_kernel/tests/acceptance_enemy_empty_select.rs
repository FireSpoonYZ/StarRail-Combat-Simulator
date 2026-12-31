//! Isolated acceptance tests for Cat 8 (`empty or stale EnemySelect` in Enemy AI).
//!
//! All expected behaviors are derived strictly from raw 4.8.0 game configs
//! (`StageConfig 420334`, `Monster_W1_Gepard_00_IF_04_Config.json`,
//! `Monster_W1_Gepard_00_IF_04_AI.json`, `Monster_W4_Hearse_00_Config_IF.json`,
//! `Monster_W5_Vtuber_00_Config.json`, `Monster_W5_Gluttony_02_Config.json`) and
//! public `hsr_data` / `hsr_kernel` contracts. Zero blind-test setups or seeds are used.

use hsr_data::{
    compile_monster_ai_json, dotnet_hash, AbilityIndex, CompiledMonsterSkillSpec,
    CompiledMonsterSpec, ExcelTables, GameDataLoader, MemoryDataStore,
};
use hsr_kernel::{
    axis::{
        session::{replay_axis, Boundary, Outcome, Session, Step},
        Avatar, BattleInput, ChallengeOptions, Endgame, Training,
    },
    entity::{Entity, EntityId},
    priority_table::ActionKind,
    simulator::{
        strict::{Advance, Command, Decision},
        ActorSkillSet, TurnSimulator,
    },
    vm::random::{RandomKind, RandomPoint},
};
use rustc_hash::FxHashMap;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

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

fn minimal_non_blind_starter_team() -> Vec<Avatar> {
    // Minimal non-blind 4-star starter roster with matching-path 3-star LCs and zero relics.
    [
        (1001, 20003), // March 7th (Preservation)
        (1002, 20000), // Dan Heng (Hunt)
        (1009, 20005), // Asta (Harmony)
        (1105, 20001), // Natasha (Abundance)
    ]
    .into_iter()
    .map(|(id, light_cone_id)| Avatar {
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
    })
    .collect()
}

fn wait_or_basic_step(menu: Decision) -> Step {
    let command = menu
        .legal
        .iter()
        .find(|c| matches!(c, Command::Wait))
        .or_else(|| {
            menu.legal.iter().find(|c| {
                matches!(
                    c,
                    Command::Cast {
                        kind: ActionKind::Basic,
                        ..
                    }
                )
            })
        })
        .unwrap_or_else(|| &menu.legal[0])
        .clone();
    Step {
        anchor: menu.anchor,
        command,
    }
}

fn add_hero_with_mut(
    sim: &mut TurnSimulator,
    id: u32,
    name: &str,
    speed: f64,
    hp: f64,
    spawn_seq: usize,
    configure: impl FnOnce(&mut Entity),
) {
    let mut hero = Entity::new(EntityId(id), name, speed, hp.max(1.0), false);
    hero.avatar_id = 1001;
    hero.max_energy = 100.0;
    hero.current_hp = hp;
    configure(&mut hero);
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

fn add_enemy_unit(sim: &mut TurnSimulator, id: u32, name: &str, speed: f64, spawn_seq: usize) {
    let enemy = Entity::new(EntityId(id), name, speed, 5000.0, true);
    sim.add_entity(enemy, ActorSkillSet::enemy(Vec::new()));
    sim.set_entity_spawn_seq(name, spawn_seq);
}

fn compile_synthetic_enemy_ai(
    skill_list: Vec<Value>,
    ai_doc: Value,
    abilities: Vec<(&str, Value)>,
    has_one_more: bool,
) -> (String, Value) {
    let cfg_path = "Config/ConfigCharacter/Monster/Synthetic_EmptySelect_Config.json";
    let ai_path = "Config/ConfigAI/Synthetic_EmptySelect_AI.json";
    let mut store = MemoryDataStore::new();
    store.insert_json(
        cfg_path,
        json!({
            "SkillList": skill_list,
            "CustomValues": {"AIFlag": 1}
        }),
    );
    store.insert_json(ai_path, ai_doc);

    let mut tables = ExcelTables::from_memory(store);
    let mut index = AbilityIndex::default();
    let mut skills_by_key = FxHashMap::default();
    for (idx_i, (name, doc)) in abilities.into_iter().enumerate() {
        index.abilities.insert(name.to_string(), doc);
        let key = format!("Skill{:02}", idx_i + 1);
        let _ = key;
    }
    for (idx_i, sk) in skill_list.iter().enumerate() {
        let key = sk["Name"].as_str().unwrap().to_string();
        skills_by_key.insert(
            key.clone(),
            CompiledMonsterSkillSpec {
                skill_id: 100402600 + idx_i as i64,
                trigger_key: key,
                damage_type: None,
                attack_type: Some("Normal".into()),
                sp_hit_base: 0.0,
                base_params: Vec::new(),
                effective_params: Vec::new(),
                is_passive: false,
                is_blast: false,
                is_aoe: false,
                hit_count: 1,
                delay_ratio: 1.0,
                target_type: None,
            },
        );
    }
    index
        .abilities
        .insert("Synth_NoOneMore_Passive".into(), json!({"OnStart": []}));

    let monster = CompiledMonsterSpec {
        monster_id: 100402604,
        monster_template_id: 1004026,
        name: "SyntheticGepard".into(),
        rank: "BigBoss".into(),
        level: 90,
        hard_level_group: 1,
        elite_group: 1,
        initial_delay_ratio: 1.0,
        initial_distance: 10000.0,
        stance_count: 1,
        hp: 5000.0,
        raw_hp: 5000.0,
        atk: 100.0,
        def_: 100.0,
        speed: 110.0,
        toughness: 100.0,
        status_probability: 0.0,
        status_resistance: 0.0,
        weaknesses: Vec::new(),
        damage_res: FxHashMap::default(),
        debuff_resist: FxHashMap::default(),
        max_phase: 1,
        phases: Vec::new(),
        skills: FxHashMap::default(),
        skills_by_key,
        summon_ids: Vec::new(),
        custom_values: FxHashMap::default(),
        json_config_path: cfg_path.into(),
        ai_path: ai_path.into(),
        ability_list: if has_one_more {
            Vec::new()
        } else {
            vec!["Synth_NoOneMore_Passive".into()]
        },
        battle_events: Vec::new(),
        custom_value_tags: Vec::new(),
        override_ai_skill_sequence: Vec::new(),
    };
    let ai_str = compile_monster_ai_json(&mut tables, &index, &monster).unwrap();
    let ai_val: Value = serde_json::from_str(&ai_str).unwrap();
    assert_eq!(ai_val["has_one_more"], has_one_more);
    (ai_str, ai_val)
}

fn hit_ability_doc(record_key: &str, lose_hp: f64) -> Value {
    json!({
        "TargetInfo": {"TargetType": "SkillTargetEntityList"},
        "OnStart": [
            {
                "$type": "RPG.GameCore.SetDynamicEntityParam",
                "ReadTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                "ParamTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                "DynamicKey": record_key
            },
            {
                "$type": "RPG.GameCore.LoseHP",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                "DamageValue": {"IsDynamic": false, "FixedValue": {"Value": lose_hp}},
                "CanTriggerLastKill": true
            }
        ]
    })
}

fn gepard_single_skill02_ai(target_info: Value, entry_ability_doc: Value) -> String {
    let (ai_str, _) = compile_synthetic_enemy_ai(
        vec![json!({
            "Name": "Skill02",
            "UseType": "SelectEntity",
            "TargetInfo": target_info,
            "EntryAbility": "Synth_Gepard_Skill02"
        })],
        json!({
            "DecisionList": [{
                "$type": "RPG.GameCore.AIDecisionConfig",
                "DecisionName": "UseSkill02",
                "RootTask": {
                    "$type": "RPG.GameCore.SequenceConfig",
                    "TaskList": [{"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill02"}]
                },
                "ConsiderAxisList": [{
                    "$type": "RPG.GameCore.CheckPredicateAxis",
                    "Predicate": {
                        "$type": "RPG.GameCore.ByCompareDynamicValue",
                        "DynamicKey": {"Value": "AIFlag"},
                        "ContextScope": "TargetEntity",
                        "CompareType": "Equal",
                        "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                    },
                    "SuccessScore": {"Value": 1}
                }]
            }]
        }),
        vec![("Synth_Gepard_Skill02", entry_ability_doc)],
        false,
    );
    ai_str
}

// ---------------------------------------------------------------------------
// 1. All allies dead BEFORE Gepard's turn AND killed before OneMore Action 2
// ---------------------------------------------------------------------------
#[test]
fn enemy_select_all_allies_dead_before_turn_and_before_one_more_exits_cleanly() {
    // Subcase A: Sole ally dies via OnPhase1 lethal effect right as Gepard's turn starts.
    let sk02_doc = hit_ability_doc("hit_sk02", 500.0);
    let ai_single =
        gepard_single_skill02_ai(json!({"TargetType": "EnemySelect"}), sk02_doc.clone());

    let mut sim_a = TurnSimulator::new();
    sim_a.world.set_free_run_rng_seed(Some(202681));
    sim_a
        .world
        .bundle_mut()
        .load_ability_value("Synth_Gepard_Skill02", &sk02_doc);
    sim_a.world.bundle_mut().load_global_modifier_value(
        "KillHeroOnPhase1",
        &json!({
            "_CallbackList": [{
                "Event": "OnPhase1",
                "CallbackConfig": [{
                    "$type": "RPG.GameCore.ForceKill",
                    "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllLightTeam"}
                }]
            }]
        }),
    );
    add_enemy_unit(&mut sim_a, 1, "gepard", 110.0, 1);
    add_hero_with_mut(&mut sim_a, 2, "hero", 100.0, 1000.0, 2, |_| {});
    sim_a.set_enemy_ai_json("gepard", &ai_single).unwrap();
    sim_a
        .world
        .grant_modifier_simple("gepard", "gepard", "KillHeroOnPhase1")
        .unwrap();

    // Strict mode: transitions cleanly to SideEnded (Defeat) with 0 Skill02 casts, 0 RNG.
    assert_eq!(sim_a.advance_strict(10).unwrap(), Advance::SideEnded);
    assert!(sim_a.turn_log.is_empty());
    assert_eq!(sim_a.world.random_cursor(), 0);
    assert!(!sim_a
        .world
        .dynamic_entity_params
        .contains_key(&("gepard".into(), "hit_sk02".into())));
    assert_eq!(sim_a.world.get_entity("gepard").unwrap().current_hp, 5000.0);

    // Subcase B: Action 1 of a OneMore boss kills the sole living ally before Action 2.
    let sk01_kill = json!({
        "TargetInfo": {"TargetType": "SkillTargetEntityList"},
        "OnStart": [
            {
                "$type": "RPG.GameCore.SetDynamicEntityParam",
                "ReadTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                "ParamTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"},
                "DynamicKey": "hit_sk01"
            },
            {
                "$type": "RPG.GameCore.ForceKill",
                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "AbilityTargetEntity"}
            }
        ]
    });
    let (ai_one_more, _) = compile_synthetic_enemy_ai(
        vec![
            json!({
                "Name": "Skill01",
                "UseType": "SelectEntity",
                "TargetInfo": {"TargetType": "EnemySelect"},
                "EntryAbility": "Synth_Gepard_Skill01"
            }),
            json!({
                "Name": "Skill02",
                "UseType": "SelectEntity",
                "TargetInfo": {"TargetType": "EnemySelect"},
                "EntryAbility": "Synth_Gepard_Skill02"
            }),
        ],
        json!({
            "DecisionList": [
                {
                    "$type": "RPG.GameCore.AIDecisionConfig",
                    "DecisionName": "Act1Kill",
                    "RootTask": {
                        "$type": "RPG.GameCore.SequenceConfig",
                        "TaskList": [
                            {
                                "$type": "RPG.GameCore.DefineDynamicValue",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                                "DynamicKey": {"Value": "AIFlag"},
                                "ResetValue": {"IsDynamic": false, "FixedValue": {"Value": 2}},
                                "ContextScope": "TargetEntity"
                            },
                            {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill01"}
                        ]
                    },
                    "ConsiderAxisList": [{
                        "$type": "RPG.GameCore.CheckPredicateAxis",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByCompareDynamicValue",
                            "DynamicKey": {"Value": "AIFlag"},
                            "ContextScope": "TargetEntity",
                            "CompareType": "Equal",
                            "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                        },
                        "SuccessScore": {"Value": 1}
                    }]
                },
                {
                    "$type": "RPG.GameCore.AIDecisionConfig",
                    "DecisionName": "Act2Followup",
                    "RootTask": {
                        "$type": "RPG.GameCore.SequenceConfig",
                        "TaskList": [{"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill02"}]
                    },
                    "ConsiderAxisList": [{
                        "$type": "RPG.GameCore.CheckPredicateAxis",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByCompareDynamicValue",
                            "DynamicKey": {"Value": "AIFlag"},
                            "ContextScope": "TargetEntity",
                            "CompareType": "Equal",
                            "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 2}}
                        },
                        "SuccessScore": {"Value": 1}
                    }]
                }
            ]
        }),
        vec![
            ("Synth_Gepard_Skill01", sk01_kill.clone()),
            ("Synth_Gepard_Skill02", sk02_doc.clone()),
        ],
        true,
    );

    let mut sim_b = TurnSimulator::new();
    sim_b.world.set_free_run_rng_seed(Some(202682));
    sim_b
        .world
        .bundle_mut()
        .load_ability_value("Synth_Gepard_Skill01", &sk01_kill);
    sim_b
        .world
        .bundle_mut()
        .load_ability_value("Synth_Gepard_Skill02", &sk02_doc);
    add_enemy_unit(&mut sim_b, 1, "gepard", 110.0, 1);
    add_hero_with_mut(&mut sim_b, 2, "hero", 100.0, 1000.0, 2, |_| {});
    sim_b.set_enemy_ai_json("gepard", &ai_one_more).unwrap();

    assert_eq!(sim_b.advance_strict(10).unwrap(), Advance::SideEnded);
    assert_eq!(sim_b.turn_log.len(), 1);
    assert_eq!(sim_b.turn_log[0].ability_name, "Synth_Gepard_Skill01");
    assert!(!sim_b
        .world
        .dynamic_entity_params
        .contains_key(&("gepard".into(), "hit_sk02".into())));
    assert_eq!(sim_b.world.get_entity("gepard").unwrap().current_hp, 5000.0);
}

// ---------------------------------------------------------------------------
// 2. All remaining allies departed / unselectable / TeamDark-hidden /
//    revivable-limbo / Stealth / forbidden-servant -> skip cleanly, 0 RNG, 0 dmg
// ---------------------------------------------------------------------------
#[test]
fn enemy_select_all_remaining_allies_non_targetable_skips_cleanly_in_strict_and_non_strict() {
    let sk02_doc = hit_ability_doc("hit_sk02", 400.0);
    let ai_plain = gepard_single_skill02_ai(json!({"TargetType": "EnemySelect"}), sk02_doc.clone());
    let ai_no_servant = gepard_single_skill02_ai(
        json!({"TargetType": "EnemySelect", "AllowEnemyServant": "Forbidden"}),
        sk02_doc.clone(),
    );

    enum CaseKind {
        DepartedPlusDead,
        Unselectable,
        UnselectableByTeamDark,
        RevivableLimbo,
        StealthOnly,
        ForbiddenServantOnly,
    }

    for (label, kind) in [
        ("departed_plus_dead", CaseKind::DepartedPlusDead),
        ("unselectable", CaseKind::Unselectable),
        (
            "unselectable_by_team_dark",
            CaseKind::UnselectableByTeamDark,
        ),
        ("revivable_limbo", CaseKind::RevivableLimbo),
        ("stealth_only", CaseKind::StealthOnly),
        ("forbidden_servant_only", CaseKind::ForbiddenServantOnly),
    ] {
        let build = || {
            let mut sim = TurnSimulator::new();
            sim.world.set_free_run_rng_seed(Some(202683));
            sim.world
                .bundle_mut()
                .load_ability_value("Synth_Gepard_Skill02", &sk02_doc);
            sim.world.bundle_mut().load_global_modifier_value(
                "TestStealth",
                &json!({"BehaviorFlagList": ["Stealth"]}),
            );
            add_enemy_unit(&mut sim, 1, "gepard", 110.0, 1);

            match kind {
                CaseKind::DepartedPlusDead => {
                    add_hero_with_mut(&mut sim, 2, "hero_dead", 100.0, 0.0, 2, |e| {
                        e.listen_die_dispatched = true;
                    });
                    add_hero_with_mut(&mut sim, 3, "hero_dep", 80.0, 1000.0, 3, |e| {
                        e.is_departed = true;
                    });
                }
                CaseKind::Unselectable => {
                    add_hero_with_mut(&mut sim, 2, "hero_unsel", 80.0, 1000.0, 2, |e| {
                        e.is_unselectable = true;
                    });
                }
                CaseKind::UnselectableByTeamDark => {
                    add_hero_with_mut(&mut sim, 2, "hero_dark_hidden", 80.0, 1000.0, 2, |e| {
                        e.unselectable_by_teams.insert("TeamDark".into());
                    });
                }
                CaseKind::RevivableLimbo => {
                    add_hero_with_mut(&mut sim, 2, "hero_limbo", 80.0, 0.0, 2, |e| {
                        e.in_revivable_limbo = true;
                    });
                }
                CaseKind::StealthOnly => {
                    add_hero_with_mut(&mut sim, 2, "hero_stealth", 80.0, 1000.0, 2, |_| {});
                    sim.world
                        .grant_modifier_simple("hero_stealth", "hero_stealth", "TestStealth")
                        .unwrap();
                }
                CaseKind::ForbiddenServantOnly => {
                    add_hero_with_mut(&mut sim, 2, "hero_pet", 80.0, 1000.0, 2, |e| {
                        e.is_memosprite = true;
                    });
                }
            }

            let ai = match kind {
                CaseKind::ForbiddenServantOnly => &ai_no_servant,
                _ => &ai_plain,
            };
            sim.set_enemy_ai_json("gepard", ai).unwrap();
            sim
        };

        // Strict mode: advances cleanly without `empty or stale EnemySelect`, 0 Skill02 casts, 0 RNG.
        let mut strict_sim = build();
        let adv = strict_sim
            .advance_strict(1)
            .unwrap_or_else(|e| panic!("{label} (strict): unexpected err {e}"));
        assert!(
            matches!(adv, Advance::Decision(_) | Advance::Truncated),
            "{label} (strict): expected Decision or Truncated, got {adv:?}"
        );
        assert!(
            strict_sim.turn_log.is_empty(),
            "{label} (strict): Skill02 must not be logged when skipped"
        );
        assert_eq!(
            strict_sim.world.random_cursor(),
            0,
            "{label} (strict): 0 RNG consumed"
        );
        assert!(
            !strict_sim
                .world
                .dynamic_entity_params
                .contains_key(&("gepard".into(), "hit_sk02".into())),
            "{label} (strict): must not hit any invalid target"
        );
        assert_eq!(
            strict_sim.world.get_entity("gepard").unwrap().current_hp,
            5000.0,
            "{label} (strict): gepard must never hit self"
        );
        for ent in &strict_sim.world.entities {
            if !ent.is_enemy && ent.base_max_hp >= 1000.0 && ent.current_hp > 0.0 {
                assert_eq!(
                    ent.current_hp, 1000.0,
                    "{label} (strict): {} must take 0 damage",
                    ent.name
                );
            }
        }

        // Non-strict mode (`step`): exact same skip behavior with 0 casts & 0 RNG.
        let mut non_strict = build();
        let acted = non_strict
            .step(None, None)
            .unwrap_or_else(|e| panic!("{label} (non-strict): unexpected err {e}"));
        assert_eq!(acted.as_deref(), Some("gepard"), "{label} (non-strict)");
        assert!(
            non_strict.turn_log.is_empty(),
            "{label} (non-strict): Skill02 must not be logged"
        );
        assert_eq!(
            non_strict.world.random_cursor(),
            0,
            "{label} (non-strict): 0 RNG consumed"
        );
        assert!(
            !non_strict
                .world
                .dynamic_entity_params
                .contains_key(&("gepard".into(), "hit_sk02".into())),
            "{label} (non-strict): must not hit any invalid target"
        );
    }
}

// ---------------------------------------------------------------------------
// 3. Mixed team: strictly offers ONLY normal selectable living ally
// ---------------------------------------------------------------------------
#[test]
fn enemy_select_mixed_team_excludes_all_six_non_targetable_states() {
    let sk02_doc = hit_ability_doc("hit_sk02", 300.0);
    let ai_plain = gepard_single_skill02_ai(json!({"TargetType": "EnemySelect"}), sk02_doc.clone());

    let build = || {
        let mut sim = TurnSimulator::new();
        sim.world.set_free_run_rng_seed(Some(202684));
        sim.world
            .bundle_mut()
            .load_ability_value("Synth_Gepard_Skill02", &sk02_doc);
        sim.world
            .bundle_mut()
            .load_global_modifier_value("TestStealth", &json!({"BehaviorFlagList": ["Stealth"]}));
        add_enemy_unit(&mut sim, 1, "gepard", 110.0, 1);
        add_hero_with_mut(&mut sim, 2, "hero_dead", 90.0, 0.0, 2, |e| {
            e.listen_die_dispatched = true;
        });
        add_hero_with_mut(&mut sim, 3, "hero_dep", 85.0, 1000.0, 3, |e| {
            e.is_departed = true;
        });
        add_hero_with_mut(&mut sim, 4, "hero_unsel", 80.0, 1000.0, 4, |e| {
            e.is_unselectable = true;
        });
        add_hero_with_mut(&mut sim, 5, "hero_dark_hidden", 75.0, 1000.0, 5, |e| {
            e.unselectable_by_teams.insert("TeamDark".into());
        });
        add_hero_with_mut(&mut sim, 6, "hero_stealth", 70.0, 1000.0, 6, |_| {});
        add_hero_with_mut(&mut sim, 7, "hero_limbo", 65.0, 0.0, 7, |e| {
            e.in_revivable_limbo = true;
        });
        add_hero_with_mut(&mut sim, 8, "hero_ok", 100.0, 1000.0, 8, |_| {});
        sim.world
            .grant_modifier_simple("hero_stealth", "hero_stealth", "TestStealth")
            .unwrap();
        sim.set_enemy_ai_json("gepard", &ai_plain).unwrap();
        sim
    };

    // Paused target inspection: strictly singleton [("hero_ok", 1.0)].
    let mut paused = build();
    paused.world.pause_enemy_targets(true).unwrap();
    let pt: RandomPoint = match paused.advance_strict(5).unwrap() {
        Advance::Chance(c) => c,
        other => panic!("expected EnemyTarget Chance, got {other:?}"),
    };
    assert_eq!(pt.id.kind, RandomKind::EnemyTarget);
    assert_eq!(pt.candidates.len(), 1);
    assert_eq!(pt.candidates[0].value, "hero_ok");
    assert!((pt.candidates[0].probability - 1.0).abs() < 1e-12);
    assert_eq!(paused.resume_strict(&pt.id, None), Ok(None));
    assert!(matches!(
        paused.advance_strict(5).unwrap(),
        Advance::Decision(_)
    ));

    // Direct unpaused run matches bit-for-bit.
    let mut direct = build();
    assert!(matches!(
        direct.advance_strict(5).unwrap(),
        Advance::Decision(_)
    ));
    assert_eq!(
        direct.world.dynamic_entity_params[&("gepard".into(), "hit_sk02".into())],
        ["hero_ok"]
    );
    assert_eq!(
        paused.world.dynamic_entity_params[&("gepard".into(), "hit_sk02".into())],
        ["hero_ok"]
    );
    assert_eq!(
        direct.world.get_entity("hero_ok").unwrap().current_hp,
        700.0
    );
    assert_eq!(
        paused.world.get_entity("hero_ok").unwrap().current_hp,
        700.0
    );
    for other in ["hero_dep", "hero_unsel", "hero_dark_hidden", "hero_stealth"] {
        assert_eq!(direct.world.get_entity(other).unwrap().current_hp, 1000.0);
    }
    assert_eq!(direct.world.random_cursor(), paused.world.random_cursor());
}

// ---------------------------------------------------------------------------
// 4. OneMore Action 1 skipped on empty EnemySelect drains pending inserts and
//    proceeds cleanly to Action 2 (`Caster` skill) in strict & non-strict modes
// ---------------------------------------------------------------------------
#[test]
fn enemy_select_one_more_skip_drains_inserts_and_runs_action2_caster_skill() {
    let sk02_doc = hit_ability_doc("hit_sk02", 400.0);
    let sk03_doc = json!({
        "TargetInfo": {"TargetType": "Caster"},
        "OnStart": [{
            "$type": "RPG.GameCore.SetDynamicValueByAddValue",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
            "Key": {"Value": "UsedSkill03"},
            "AddValue": {"IsDynamic": false, "FixedValue": {"Value": 1}},
            "ContextScope": "TargetEntity"
        }]
    });
    let (ai_str, _) = compile_synthetic_enemy_ai(
        vec![
            json!({
                "Name": "Skill02",
                "UseType": "SelectEntity",
                "TargetInfo": {"TargetType": "EnemySelect"},
                "EntryAbility": "Synth_Gepard_Skill02"
            }),
            json!({
                "Name": "Skill03",
                "UseType": "SelectEntity",
                "TargetInfo": {"TargetType": "Caster"},
                "EntryAbility": "Synth_Gepard_Skill03"
            }),
        ],
        json!({
            "DecisionList": [
                {
                    "$type": "RPG.GameCore.AIDecisionConfig",
                    "DecisionName": "Act1Skipped",
                    "RootTask": {
                        "$type": "RPG.GameCore.SequenceConfig",
                        "TaskList": [
                            {
                                "$type": "RPG.GameCore.DefineDynamicValue",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                                "DynamicKey": {"Value": "AIFlag"},
                                "ResetValue": {"IsDynamic": false, "FixedValue": {"Value": 2}},
                                "ContextScope": "TargetEntity"
                            },
                            {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill02"}
                        ]
                    },
                    "ConsiderAxisList": [{
                        "$type": "RPG.GameCore.CheckPredicateAxis",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByCompareDynamicValue",
                            "DynamicKey": {"Value": "AIFlag"},
                            "ContextScope": "TargetEntity",
                            "CompareType": "Equal",
                            "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                        },
                        "SuccessScore": {"Value": 1}
                    }]
                },
                {
                    "$type": "RPG.GameCore.AIDecisionConfig",
                    "DecisionName": "Act2Caster",
                    "RootTask": {
                        "$type": "RPG.GameCore.SequenceConfig",
                        "TaskList": [{"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill03"}]
                    },
                    "ConsiderAxisList": [{
                        "$type": "RPG.GameCore.CheckPredicateAxis",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByCompareDynamicValue",
                            "DynamicKey": {"Value": "AIFlag"},
                            "ContextScope": "TargetEntity",
                            "CompareType": "Equal",
                            "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 2}}
                        },
                        "SuccessScore": {"Value": 1}
                    }]
                }
            ]
        }),
        vec![
            ("Synth_Gepard_Skill02", sk02_doc.clone()),
            ("Synth_Gepard_Skill03", sk03_doc.clone()),
        ],
        true,
    );

    let build = || {
        let mut sim = TurnSimulator::new();
        sim.world.set_free_run_rng_seed(Some(202685));
        sim.world
            .bundle_mut()
            .load_ability_value("Synth_Gepard_Skill02", &sk02_doc);
        sim.world
            .bundle_mut()
            .load_ability_value("Synth_Gepard_Skill03", &sk03_doc);
        sim.world.bundle_mut().load_ability_value(
            "InsertOrderProbe",
            &json!({
                "TargetInfo": {"TargetType": "Caster"},
                "OnStart": [{
                    "$type": "RPG.GameCore.SetDynamicValueByCopying",
                    "FromTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                    "FromDynamicKey": {"Value": "UsedSkill03"},
                    "ToTargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                    "ToDynamicKey": {"Value": "Skill03SeenDuringInsert"}
                }]
            }),
        );
        sim.world.bundle_mut().load_global_modifier_value(
            "EnqueueInsertOnSubEnd",
            &json!({
                "_CallbackList": [{
                    "Event": "OnListenBeforeTurnPhase1End",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.PredicateTaskList",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByCompareDynamicValue",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                            "DynamicKey": {"Value": "InsertArmed"},
                            "ContextScope": "TargetEntity",
                            "CompareType": "Equal",
                            "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                        },
                        "SuccessTaskList": [
                            {
                                "$type": "RPG.GameCore.SetDynamicValue",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                                "DynamicKey": {"Value": "InsertArmed"},
                                "Value": {"IsDynamic": false, "FixedValue": {"Value": 0}},
                                "ContextScope": "TargetEntity"
                            },
                            {
                                "$type": "RPG.GameCore.TurnInsertAbility",
                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
                                "AbilityName": {"Value": "InsertOrderProbe"}
                            }
                        ]
                    }]
                }]
            }),
        );
        add_enemy_unit(&mut sim, 1, "gepard", 110.0, 1);
        add_hero_with_mut(&mut sim, 2, "hero_dep", 80.0, 1000.0, 2, |e| {
            e.is_departed = true;
        });
        sim.world
            .entity_dynamics
            .insert_str("gepard", dotnet_hash("InsertArmed"), 1.0);
        sim.world
            .grant_modifier_simple("gepard", "gepard", "EnqueueInsertOnSubEnd")
            .unwrap();
        sim.set_enemy_ai_json("gepard", &ai_str).unwrap();
        sim
    };

    for is_strict in [true, false] {
        let mut sim = build();
        if is_strict {
            let _ = sim.advance_strict(1).unwrap();
        } else {
            assert_eq!(sim.step(None, None).unwrap().as_deref(), Some("gepard"));
        }
        assert_eq!(
            sim.world
                .entity_dynamics
                .get_str("gepard", dotnet_hash("UsedSkill03")),
            Some(1.0),
            "strict={is_strict}: Action 2 Caster skill must run after skipped Action 1"
        );
        assert_eq!(
            sim.world
                .entity_dynamics
                .get_str("gepard", dotnet_hash("Skill03SeenDuringInsert")),
            Some(0.0),
            "strict={is_strict}: insert enqueued on Action 1 skip must drain BEFORE Action 2"
        );
        assert!(
            sim.turn_log
                .iter()
                .all(|rec| rec.ability_name != "Synth_Gepard_Skill02"),
            "strict={is_strict}: skipped Skill02 must never appear in turn_log"
        );
        assert_eq!(sim.world.random_cursor(), 0);
    }
}

// ---------------------------------------------------------------------------
// 5. Anti-masking negative checks: stale/illegal ai_picked, empty TargetFilter,
//    AllEnemy, EnemySelect+Caster entry, ComplexSkillAI, and FriendSelect MUST
//    ALL remain strictly fail-closed!
// ---------------------------------------------------------------------------
#[test]
fn enemy_select_stale_ai_picked_empty_filter_all_enemy_caster_and_complex_ai_fail_closed() {
    let sk_doc = hit_ability_doc("hit", 300.0);

    // 5a. Stale/illegal ai_picked MUST fail closed both when valid allies exist AND when pool is empty.
    // SelectAISkillTarget locks onto `hero_a` (marked with `TargetTag`), then an intervening
    // AddModifier attaches `AttachEntityUnselectable` to `hero_a` before UseSkill runs, making
    // `ai_picked = ["hero_a"]` stale at UseSkill time.
    for (label, add_second_valid_hero) in [
        ("stale_ai_picked_with_valid_allies", true),
        ("stale_ai_picked_when_pool_empty", false),
    ] {
        let (ai_stale, _) = compile_synthetic_enemy_ai(
            vec![json!({
                "Name": "Skill02",
                "UseType": "SelectEntity",
                "TargetInfo": {"TargetType": "EnemySelect"},
                "EntryAbility": "Synth_Gepard_Skill02"
            })],
            json!({
                "DecisionList": [{
                    "$type": "RPG.GameCore.AIDecisionConfig",
                    "DecisionName": "StalePick",
                    "RootTask": {
                        "$type": "RPG.GameCore.SequenceConfig",
                        "TaskList": [
                            {
                                "$type": "RPG.GameCore.SelectAISkillTarget",
                                "SkillName": "Skill02",
                                "Selector": {
                                    "$type": "RPG.GameCore.AIModifierNameSelector",
                                    "ModifierName": "TargetTag"
                                }
                            },
                            {
                                "$type": "RPG.GameCore.AddModifier",
                                "TargetType": {
                                    "$type": "RPG.GameCore.TargetSequence",
                                    "Sequence": [
                                        {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllLightTeam"},
                                        {
                                            "$type": "RPG.GameCore.TargetFilter",
                                            "Predicate": {
                                                "$type": "RPG.GameCore.ByIsContainModifier",
                                                "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                                                "ModifierName": {"Value": "TargetTag"}
                                            }
                                        }
                                    ]
                                },
                                "ModifierName": {"Value": "MakeUnselectable"}
                            },
                            {"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill02"}
                        ]
                    },
                    "ConsiderAxisList": [{
                        "$type": "RPG.GameCore.CheckPredicateAxis",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByCompareDynamicValue",
                            "DynamicKey": {"Value": "AIFlag"},
                            "ContextScope": "TargetEntity",
                            "CompareType": "Equal",
                            "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                        },
                        "SuccessScore": {"Value": 1}
                    }]
                }]
            }),
            vec![("Synth_Gepard_Skill02", sk_doc.clone())],
            false,
        );
        let mut sim = TurnSimulator::new();
        sim.world.set_free_run_rng_seed(Some(202686));
        sim.world
            .bundle_mut()
            .load_ability_value("Synth_Gepard_Skill02", &sk_doc);
        sim.world
            .bundle_mut()
            .load_global_modifier_value("TargetTag", &json!({}));
        sim.world.bundle_mut().load_global_modifier_value(
            "MakeUnselectable",
            &json!({
                "_CallbackList": [{
                    "Event": "OnStack",
                    "CallbackConfig": [{
                        "$type": "RPG.GameCore.AttachEntityUnselectable",
                        "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ModifierOwnerEntity"}
                    }]
                }]
            }),
        );
        add_enemy_unit(&mut sim, 1, "gepard", 110.0, 1);
        add_hero_with_mut(&mut sim, 2, "hero_a", 100.0, 1000.0, 2, |_| {});
        if add_second_valid_hero {
            add_hero_with_mut(&mut sim, 3, "hero_b", 90.0, 1000.0, 3, |_| {});
        }
        sim.world
            .grant_modifier_simple("hero_a", "gepard", "TargetTag")
            .unwrap();
        sim.set_enemy_ai_json("gepard", &ai_stale).unwrap();
        let err = sim
            .advance_strict(5)
            .expect_err(&format!("{label}: stale ai_picked must fail closed"));
        assert!(err.contains("empty or stale EnemySelect"), "{label}: {err}");
        assert_eq!(sim.world.random_cursor(), 0);
        assert!(sim.turn_log.is_empty());
    }

    // 5b. Empty TargetFilter on EnemySelect while valid allies exist -> fail closed, never bypass filter.
    let ai_empty_filter = gepard_single_skill02_ai(
        json!({
            "TargetType": "EnemySelect",
            "TargetFilter": {
                "$type": "RPG.GameCore.TargetSequence",
                "Sequence": [
                    {"$type": "RPG.GameCore.TargetAlias", "Alias": "AllLightTeam"},
                    {
                        "$type": "RPG.GameCore.TargetFilter",
                        "Predicate": {
                            "$type": "RPG.GameCore.ByIsContainModifier",
                            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "ParamEntity"},
                            "ModifierName": {"Value": "Missing_Filter_Mod"}
                        }
                    }
                ]
            }
        }),
        sk_doc.clone(),
    );
    let mut sim_filter = TurnSimulator::new();
    sim_filter.world.set_free_run_rng_seed(Some(202686));
    sim_filter
        .world
        .bundle_mut()
        .load_ability_value("Synth_Gepard_Skill02", &sk_doc);
    add_enemy_unit(&mut sim_filter, 1, "gepard", 110.0, 1);
    add_hero_with_mut(&mut sim_filter, 2, "hero", 100.0, 1000.0, 2, |_| {});
    sim_filter
        .set_enemy_ai_json("gepard", &ai_empty_filter)
        .unwrap();
    let err = sim_filter
        .advance_strict(5)
        .expect_err("empty EnemySelect TargetFilter must fail closed");
    assert!(err.contains("empty or stale EnemySelect"), "got {err}");
    assert_eq!(sim_filter.world.random_cursor(), 0);
    assert_eq!(
        sim_filter.world.get_entity("hero").unwrap().current_hp,
        1000.0
    );

    // 5c. AllEnemy, EnemySelect with EntryAbility.TargetInfo == Caster, and ComplexSkillAI
    //     MUST fail closed when living allies are departed (never silently drop boss/self mechanics).
    let caster_entry_doc = json!({
        "TargetInfo": {"TargetType": "Caster"},
        "OnStart": [{
            "$type": "RPG.GameCore.SetDynamicValue",
            "TargetType": {"$type": "RPG.GameCore.TargetAlias", "Alias": "Caster"},
            "DynamicKey": {"Value": "SelfFlag"},
            "Value": {"IsDynamic": false, "FixedValue": {"Value": 1}},
            "ContextScope": "TargetEntity"
        }]
    });
    let complex_ai_skill = json!({
        "Name": "Skill02",
        "UseType": "SelectEntity",
        "TargetInfo": {"TargetType": "EnemySelect"},
        "ComplexSkillAI": {
            "Groups": [{
                "$type": "RPG.GameCore.ComplexSkillAIFactorGroupWeight",
                "GroupName": "UnknownGroup"
            }]
        },
        "EntryAbility": "Synth_Gepard_Skill02"
    });
    let (ai_complex, _) = compile_synthetic_enemy_ai(
        vec![complex_ai_skill],
        json!({
            "DecisionList": [{
                "$type": "RPG.GameCore.AIDecisionConfig",
                "DecisionName": "UseComplex",
                "RootTask": {
                    "$type": "RPG.GameCore.SequenceConfig",
                    "TaskList": [{"$type": "RPG.GameCore.UseSkill", "SkillName": "Skill02"}]
                },
                "ConsiderAxisList": [{
                    "$type": "RPG.GameCore.CheckPredicateAxis",
                    "Predicate": {
                        "$type": "RPG.GameCore.ByCompareDynamicValue",
                        "DynamicKey": {"Value": "AIFlag"},
                        "ContextScope": "TargetEntity",
                        "CompareType": "Equal",
                        "CompareValue": {"IsDynamic": false, "FixedValue": {"Value": 1}}
                    },
                    "SuccessScore": {"Value": 1}
                }]
            }]
        }),
        vec![("Synth_Gepard_Skill02", sk_doc.clone())],
        false,
    );

    let ai_all_enemy = gepard_single_skill02_ai(json!({"TargetType": "AllEnemy"}), sk_doc.clone());
    let ai_caster_entry = gepard_single_skill02_ai(
        json!({"TargetType": "EnemySelect"}),
        caster_entry_doc.clone(),
    );

    for (label, ai_str, entry_doc, expect_substr) in [
        ("all_enemy_empty_pool", ai_all_enemy, &sk_doc, "AllEnemy"),
        (
            "enemy_select_caster_entry_empty_pool",
            ai_caster_entry,
            &caster_entry_doc,
            "EnemySelect",
        ),
        (
            "enemy_select_complex_ai_empty_pool",
            ai_complex,
            &sk_doc,
            "EnemySelect",
        ),
    ] {
        let mut sim = TurnSimulator::new();
        sim.world.set_free_run_rng_seed(Some(202687));
        sim.world
            .bundle_mut()
            .load_ability_value("Synth_Gepard_Skill02", entry_doc);
        add_enemy_unit(&mut sim, 1, "gepard", 110.0, 1);
        add_hero_with_mut(&mut sim, 2, "hero_dep", 80.0, 1000.0, 2, |e| {
            e.is_departed = true;
        });
        sim.set_enemy_ai_json("gepard", &ai_str).unwrap();
        let err = sim
            .advance_strict(5)
            .expect_err(&format!("{label}: must remain fail-closed"));
        assert!(err.contains(expect_substr), "{label}: got {err}");
        assert_eq!(sim.world.random_cursor(), 0, "{label}: 0 RNG consumed");
        assert!(sim.turn_log.is_empty(), "{label}: no skill cast");
    }

    // 5d. Empty FriendSelect MUST still fail closed.
    let ai_friend_empty = gepard_single_skill02_ai(
        json!({"TargetType": "FriendSelect", "AvoidSelf": true}),
        sk_doc.clone(),
    );
    let mut sim_friend = TurnSimulator::new();
    sim_friend.world.set_free_run_rng_seed(Some(202688));
    sim_friend
        .world
        .bundle_mut()
        .load_ability_value("Synth_Gepard_Skill02", &sk_doc);
    add_enemy_unit(&mut sim_friend, 1, "gepard", 110.0, 1);
    add_hero_with_mut(&mut sim_friend, 2, "hero", 100.0, 1000.0, 2, |_| {});
    sim_friend
        .set_enemy_ai_json("gepard", &ai_friend_empty)
        .unwrap();
    let err = sim_friend
        .advance_strict(5)
        .expect_err("empty FriendSelect must remain fail-closed");
    assert!(err.contains("empty or stale FriendSelect"), "got {err}");
    assert_eq!(sim_friend.world.random_cursor(), 0);
}

// ---------------------------------------------------------------------------
// 6. Real-data Stage 420334 (AS Cocolia 100401404 + Gepard 100402604 Skill02)
// ---------------------------------------------------------------------------
#[test]
#[ignore = "requires TBGD 4.8.0"]
fn stage_420334_monster_100402604_real_data_compile_edge_turns_and_smoke() {
    let root = resolve_tbgd_root().expect("TBGD 4.8.0 root required");
    let index = AbilityIndex::load_with_cache(&root, None).expect("load AbilityIndex");
    let mut loader = GameDataLoader::with_ability_index(root, index.into());

    let stage = loader.load_stage(420334).expect("load stage 420334");
    assert!(
        stage.waves[0]
            .monsters
            .iter()
            .any(|m| m.monster_id == 100401404),
        "stage 420334 wave 0 must contain Cocolia 100401404"
    );
    let gepard = stage.waves[0]
        .monsters
        .iter()
        .find(|m| m.monster_id == 100402604)
        .expect("stage 420334 wave 0 must contain Gepard 100402604");
    let idx = loader.ability_index.as_ref().unwrap().clone();
    let ai_json =
        compile_monster_ai_json(&mut loader.tables, &idx, gepard).expect("compile 100402604 AI");
    let ai_val: Value = serde_json::from_str(&ai_json).unwrap();
    assert_eq!(ai_val["initial_ai_flag"], 101);
    assert_eq!(
        ai_val["skills_by_key"]["Skill02"]["skill_target_type"],
        "EnemySelect"
    );
    assert_eq!(
        ai_val["skills_by_key"]["Skill02"]["entry_ability"],
        "Monster_W1_Gepard_00_RL_Skill02_Phase01"
    );
    assert_eq!(
        ai_val["skills_by_key"]["Skill03"]["skill_target_type"],
        "Caster"
    );

    // Controlled real-data TurnSimulator with real compiled 100402604 AI (single-action check).
    let mut single_ai = ai_val.clone();
    single_ai["has_one_more"] = json!(false);
    let single_ai_str = single_ai.to_string();
    let sk02_probe = hit_ability_doc("gepard_sk02", 250.0);

    // (a) Mixed team: 1 living + 1 departed -> targets strictly the living ally.
    let mut mixed = TurnSimulator::new();
    mixed.world.set_free_run_rng_seed(Some(20260434));
    mixed
        .world
        .bundle_mut()
        .load_ability_value("Monster_W1_Gepard_00_RL_Skill02_Phase01", &sk02_probe);
    add_enemy_unit(&mut mixed, 1, "Monster_100402604", 110.0, 1);
    add_hero_with_mut(&mut mixed, 2, "hero_live", 100.0, 1000.0, 2, |_| {});
    add_hero_with_mut(&mut mixed, 3, "hero_dep", 80.0, 1000.0, 3, |e| {
        e.is_departed = true;
    });
    mixed
        .set_enemy_ai_json("Monster_100402604", &single_ai_str)
        .unwrap();
    mixed.world.pause_enemy_targets(true).unwrap();
    let pt = match mixed.advance_strict(5).unwrap() {
        Advance::Chance(c) => c,
        other => panic!("expected EnemyTarget Chance, got {other:?}"),
    };
    assert_eq!(pt.id.kind, RandomKind::EnemyTarget);
    assert_eq!(pt.id.ability, "Monster_W1_Gepard_00_RL_Skill02_Phase01");
    assert_eq!(pt.candidates.len(), 1);
    assert_eq!(pt.candidates[0].value, "hero_live");
    assert_eq!(mixed.resume_strict(&pt.id, None), Ok(None));
    assert!(matches!(
        mixed.advance_strict(5).unwrap(),
        Advance::Decision(_)
    ));
    assert_eq!(
        mixed.world.get_entity("hero_live").unwrap().current_hp,
        750.0
    );
    assert_eq!(
        mixed.world.get_entity("hero_dep").unwrap().current_hp,
        1000.0
    );
    assert_eq!(mixed.enemy_ai_states["Monster_100402604"].ai_flag, 102);

    // (b) All living allies departed -> skips Skill02 cleanly (0 err, 0 RNG, 0 dmg).
    let mut all_dep = TurnSimulator::new();
    all_dep.world.set_free_run_rng_seed(Some(20260434));
    all_dep
        .world
        .bundle_mut()
        .load_ability_value("Monster_W1_Gepard_00_RL_Skill02_Phase01", &sk02_probe);
    add_enemy_unit(&mut all_dep, 1, "Monster_100402604", 110.0, 1);
    add_hero_with_mut(&mut all_dep, 2, "hero_dep", 80.0, 1000.0, 2, |e| {
        e.is_departed = true;
    });
    all_dep
        .set_enemy_ai_json("Monster_100402604", &single_ai_str)
        .unwrap();
    let adv = all_dep.advance_strict(1).unwrap();
    assert!(matches!(adv, Advance::Decision(_) | Advance::Truncated));
    assert!(all_dep.turn_log.is_empty());
    assert_eq!(all_dep.world.random_cursor(), 0);
    assert_eq!(
        all_dep.world.get_entity("hero_dep").unwrap().current_hp,
        1000.0
    );

    // Minimal non-blind Session smoke on Stage 420334 (AS Group 3012, Buff 3111068).
    let input = BattleInput {
        avatars: minimal_non_blind_starter_team(),
        stage_id: 420334,
        endgame: Endgame::ApocalypticShadow(ChallengeOptions {
            group_id: 3012,
            tierce: false,
            selected_buff_id: Some(3111068),
        }),
        active_knights: Vec::new(),
        challenge_history: Vec::new(),
        training: Some(Training::MaxAvailable),
        pre_battle: None,
        initial_bp: 3,
        max_turns: 40,
        elation_damage: true,
        manual_assist_ultra: false,
    };
    let seed = 20260434;
    let mut session = Session::new(&input, &mut loader, seed).expect("init stage 420334");
    let mut steps = 0usize;
    let terminal = loop {
        match session.advance() {
            Boundary::Decision(menu) => {
                session.submit(&wait_or_basic_step(menu)).unwrap();
                steps += 1;
                if steps >= 30 {
                    break false;
                }
            }
            Boundary::Terminal(_) => break true,
            Boundary::Unknown(gap) => {
                panic!("unexpected Unknown on stage 420334: {}", gap.detail)
            }
            other => panic!("unexpected boundary on stage 420334: {other:?}"),
        }
    };
    let (review, replay) = replay_axis(&input, &mut loader, session.prefix(), seed);
    assert_eq!(review.consumed, session.prefix().len());
    if !terminal {
        assert!(matches!(review.outcome, Outcome::Exhausted { .. }));
    }
    let replay = replay.expect("replay must succeed");
    assert_eq!(session.trace().random, replay.trace().random);
}
