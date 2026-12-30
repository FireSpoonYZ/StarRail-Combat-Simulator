use super::*;
use crate::axis::{ChallengeOptions, Endgame, PreBattle};
use crate::priority_table::ActionKind;
use crate::simulator::strict::{ReceiptPhase, Window};
use crate::stage::modes::{ModeProgress, NodeScore};
use serde_json::json;
use std::path::PathBuf;

#[allow(dead_code)]
mod axis_sources {
    use crate as hsr_kernel;
    include!("../../../tests/fixtures/axis_sources.rs");
}

fn input() -> BattleInput {
    serde_json::from_str(include_str!(
        "../../../examples/axis480-peak-12-extreme-max.json"
    ))
    .unwrap()
}

#[test]
fn step_rejects_embedded_random_overrides() {
    let step = Step {
        anchor: Anchor {
            wave: 1,
            turn: 0,
            actor: "__LEVEL__".into(),
            spawn: 0,
            action: 0,
            window: Window::Opening,
            occurrence: 1,
            source: None,
        },
        command: Command::Wait,
    };
    let mut value = json!(step);
    assert_eq!(serde_json::from_value::<Step>(value.clone()).unwrap(), step);
    value["random"] = json!([0.5]);
    assert!(serde_json::from_value::<Step>(value).is_err());
}

#[test]
fn strict_replay_rejects_source_free_and_mixed_axes_before_build() {
    let config = input();
    let mut loader = GameDataLoader::new_memory();
    let mut axis = axis_sources::peak_verdict();
    let source_free = axis.last_mut().unwrap();
    assert!(source_free.anchor.source.take().is_some());
    for steps in [&axis[430..], &axis[..]] {
        assert!(verify_axis(&config, &mut loader, steps, &[71], &[99])
            .unwrap_err()
            .contains("missing source"));
        let (row, session) = replay_axis(&config, &mut loader, steps, 99);
        assert!(session.is_none() && !row.legacy_diagnostic);
        assert!(
            matches!(row.outcome, Outcome::Unknown(gap) if gap.detail.contains("missing source") && gap.prefix.is_empty())
        );
    }
    let (legacy, session) = diagnose_legacy_axis(&config, &mut loader, &axis, 71);
    assert!(session.is_none() && legacy.legacy_diagnostic);
    assert!(matches!(legacy.outcome, Outcome::Unknown(gap) if gap.detail.contains("source-free")));
}

#[test]
fn reject_reused_seeds_and_keep_each_unresolved_run() {
    let mut loader = GameDataLoader::new_memory();
    let mut config = input();
    config.elation_damage = false;
    for invalid in [&[][..], &[5, 71], &[5, 5]] {
        assert!(verify_axis(&config, &mut loader, &[], &[71, 99], invalid).is_err());
    }
    let seeds = [11, 3301];
    let rows = verify_axis(&config, &mut loader, &[], &[71, 99], &seeds).unwrap();
    assert_eq!(rows.len(), seeds.len());
    for (row, seed) in rows.iter().zip(seeds) {
        let Outcome::Unknown(gap) = &row.outcome else {
            panic!("{row:?}")
        };
        assert_eq!((row.seed, row.consumed, gap.seed), (seed, 0, seed));
        assert_eq!(row, &replay_axis(&config, &mut loader, &[], seed).0);
        assert!(gap.prefix.is_empty() && gap.attempted.is_none());
        assert_eq!(gap.config, &config);
        assert!(gap.detail.contains("elationDamage"));
    }
}

fn observation(session: &Session<'_>) -> serde_json::Value {
    let mut trace = session.trace();
    // Compare the actual kernel result of paused vs uninterrupted runs, not control requests.
    trace.controls = &[];
    json!({"snapshot": session.snapshot(), "trace": trace})
}

fn cast(d: &Decision, kind: ActionKind) -> Step {
    let command = d
        .legal
        .iter()
        .find(|c| matches!(c, Command::Cast { kind: k, .. } if *k == kind))
        .unwrap();
    Step {
        anchor: d.anchor.clone(),
        command: command.clone(),
    }
}

#[test]
fn new_compact_keeps_early_setup_gap_sources() {
    let mut config = input();
    config.elation_damage = false;
    let mut loader = GameDataLoader::new_memory();
    let index = Arc::get_mut(loader.ability_index.as_mut().unwrap()).unwrap();
    index.symbol_sources.insert("elationDamage".into(), "source".into());
    let ordinary = Session::new(&config, &mut loader, 71).err().unwrap();
    let expected = Session::new_expected(&config, &mut loader, 71).err().unwrap();
    assert_eq!(ordinary.detail, expected.detail);
    assert_eq!(expected.controls[0].control, Control::ExpectedCrit);
    let compact = Session::new_compact(&config, loader, 71).err().unwrap();
    assert_eq!(ordinary, compact);
    assert_eq!(compact.data_sources["elationDamage"], "source");
}

#[test]
#[ignore = "requires the fixed 4.8.0 battle data and a large Rust test stack"]
fn new_compact_keeps_entry_lookups_and_unregistered_gap_sources() {
    let data = std::env::var_os("HSR_AXIS_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480"));
    let mut index = AbilityIndex::load_with_cache(&data, None).unwrap();
    let insert = "BattleEventAbility_ChallengePeakBattle_CountDown_Insert";
    assert!(index.get_ability(insert).is_none());
    index.ingest_json_value("first", &json!({"AbilityList": [{
        "Name": insert, "Modifiers": {"UnregisteredInner": {}},
        "DynamicValues": {"Floats": {"-222333444": {
            "ReadInfo": {"Type": "BattleEvent", "Index": 1}
        }}}
    }]}));
    index.ingest_json_value("second", &json!({"AbilityList": [{"Name":insert}]}));
    let mut loader = GameDataLoader {
        tables: hsr_data::ExcelTables::compact(data),
        ability_index: Some(index.into()),
    };
    let config = input();
    let mut ordinary = Session::new(&config, &mut loader, 71).unwrap();
    let keys = |s: &Session<'_>| {
        let bundle = &s.sim.world.bundle;
        (
            bundle.abilities.keys().cloned().collect::<Vec<_>>(),
            bundle.global_modifiers.keys().cloned().collect::<Vec<_>>(),
            bundle.global_templates.keys().cloned().collect::<Vec<_>>(),
        )
    };
    let registered = keys(&ordinary);
    let window = ordinary.advance();
    let expected = observation(&ordinary);
    drop(ordinary);
    let mut compact = Session::new_compact(&config, loader, 71).unwrap();
    assert_eq!(keys(&compact), registered);
    assert_eq!(compact.index.abilities.len(), registered.0.len());
    assert!(!compact.index.abilities.contains_key(insert));
    assert_eq!(
        compact.sim.world.get_equip_dynamic("BattleEvent_30504", insert, -222333444),
        Some(3.0)
    );
    let gap = compact.gap("test", format!("{insert} UnregisteredInner"), None);
    assert_eq!(gap.data_sources[insert], "first");
    assert_eq!(gap.data_sources["UnregisteredInner"], "first");
    assert_eq!(compact.advance(), window);
    assert_eq!(observation(&compact), expected);
}

#[test]
#[ignore = "requires the fixed 4.8.0 battle data and a large Rust test stack"]
fn before_entry_forks_the_first_three_maze_crits_and_finishes_bootstrap_once() {
    let data = std::env::var_os("HSR_AXIS_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480"));
    let index = AbilityIndex::load_with_cache(&data, None).unwrap();
    let mut loader = GameDataLoader::with_ability_index(data, index.into());
    let config = axis_sources::moc_30128041(input());
    let prepared = config.prepare(&mut loader).unwrap();
    let controls = EntryControls::default();
    let mut direct = Session::new(&config, &mut loader, 117).unwrap();
    let mut cold = Session::new_before_entry(&config, &mut loader, 117, controls).unwrap();
    let root = Session::from_prepared_before_entry(&prepared, 117, controls).unwrap();
    assert!(root.trace().random.is_empty() && root.trace().damage.is_empty());
    assert_eq!(root.sim.world.task_count, 0);
    assert_eq!(observation(&cold), observation(&root));
    let draws = direct.trace().random;
    assert_eq!(draws.len(), 3);
    let mut paused = root.fork();
    paused.audit_deterministic_crits().unwrap();
    paused.round_robin_bounces_for(&["UID_1501".into(), "UID_1506".into()]).unwrap();
    paused.pause_crits(true).unwrap();
    assert!(paused.trace().controls.iter().all(|c| c.tasks == 0 && c.random_cursor == 0));
    for (i, event) in draws.iter().enumerate() {
        let Boundary::Chance(point) = paused.advance() else { panic!("expected entry draw {i}") };
        assert_eq!((point.cursor, point.id.kind), (i as u64, RandomKind::Crit));
        assert_eq!(point.id.ability, "Avatar_Sparxie_00_SkillMazeInLevel");
        assert_eq!(point.id.target_spawn, i + 5);
        assert_eq!(point.id, event.id);
        assert_eq!(point.candidates, event.candidates);
        assert_eq!(point.candidates[0].probability, 0.9947600012);
        assert_eq!(paused.trace().random.len(), i);
        assert_eq!(paused.trace().damage.len(), i);
        assert!(paused.player_view().is_none() && paused.prefix().is_empty());
        let mut wrong = point.id.clone();
        wrong.occurrence += 1;
        assert_eq!(paused.resolve_random(&wrong, None), Err(Reject::WrongAnchor));
        assert!(matches!(paused.resolve_random(&point.id, Some("0")), Err(Reject::Illegal(_))));
        assert!(paused.audit_deterministic_crits().is_err());
        for choice in ["true", "false"] {
            let mut child = paused.fork();
            assert_eq!(child.resolve_random(&point.id, Some(choice)), Ok(None));
            assert_eq!(child.trace().damage[i].is_crit, choice == "true");
            assert_eq!(child.trace().random[i].source, RandomSource::Forced);
            assert_eq!(child.trace().random.len(), i + 1);
        }
        assert_eq!(paused.advance(), Boundary::Chance(point.clone()));
        assert_eq!(paused.resolve_random(&point.id, None), Ok(None));
    }
    assert!(paused.entry.is_none() && paused.first_zero_crit().is_none());
    assert!(paused.trace().receipts.is_empty());
    assert_eq!(paused.sim.world.task_count, direct.sim.world.task_count);
    assert_eq!(observation(&paused), observation(&direct));
    let Boundary::Chance(next) = paused.advance() else { panic!("expected automatic skill") };
    assert_eq!(next.cursor, 3);
    assert_eq!(next.id.ability, "Avatar_Sparxie_00_Skill04_Phase02");
    paused.pause_crits(false).unwrap();
    paused.round_robin_bounces_for(&[]).unwrap();
    assert_eq!(paused.resolve_random(&next.id, None), Ok(None));
    let first = direct.advance();
    for session in [&mut cold, &mut paused] {
        assert_eq!(session.advance(), first);
        assert_eq!(observation(session), observation(&direct));
    }
    let mut pinned = root.fork();
    pinned.force_random(draws[0].id.clone(), "false".into()).unwrap();
    pinned.advance();
    assert_eq!(pinned.trace().random[0].source, RandomSource::Forced);
    assert!(!pinned.trace().damage[0].is_crit);
    pinned.finish_random_controls().unwrap();
    assert!(root.trace().random.is_empty() && root.trace().controls.is_empty());

    let controls = EntryControls { expected_crit: true, round_robin_all: true };
    let mut expected = Session::from_prepared_with_controls(&prepared, 117, controls).unwrap();
    let mut deferred = Session::from_prepared_before_entry(&prepared, 117, controls).unwrap();
    assert!(deferred.audit_deterministic_crits().is_err());
    assert_eq!(expected.advance(), deferred.advance());
    assert_eq!(observation(&expected), observation(&deferred));
    assert_eq!(deferred.trace().damage[0].expected_crit_rate, Some(0.9947600012));
}

#[test]
#[ignore = "requires the fixed 4.8.0 battle data and a large Rust test stack"]
fn suspended_technique_keeps_the_rest_of_entry_and_zero_crit_before_a_later_gap() {
    let data = std::env::var_os("HSR_AXIS_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480"));
    let mut index = AbilityIndex::load_with_cache(&data, None).unwrap();
    let mut config = axis_sources::moc_30128041(input());
    config.stage_id = 30128021;
    // In-memory test callbacks only: a technique draw before the first eligible zero-rate hit.
    let draw = json!({"$type":"RPG.GameCore.RandomConfig", "OddsList":[1,1], "TaskList":[[],[]]});
    let technique = "Avatar_Sparxie_00_SkillMazeInLevel";
    let ability = index.abilities.get_mut(technique).unwrap();
    ability["OnStart"].as_array_mut().unwrap().insert(0, draw.clone());
    ability["Modifiers"]["MAvatar_Sparxie_00_Maze_Damage"]["_CallbackList"]
        .as_array_mut().unwrap().push(json!({"Event":"OnBeforeHit", "CallbackConfig":[{
            "$type":"RPG.GameCore.ModifyDamageData", "Attacker_FixedCriticalChance":0.0
        }]}));
    let mut loader = GameDataLoader::with_ability_index(data, index.into());
    let controls = EntryControls::default();
    {
        let prepared = config.prepare(&mut loader).unwrap();
        let mut direct = Session::from_prepared(&prepared, 117).unwrap();
        let mut trial = Session::from_prepared_before_entry(&prepared, 117, controls).unwrap();
        trial.audit_deterministic_crits().unwrap();
        trial.pause_random_configs(true).unwrap();
        let Boundary::Chance(point) = trial.advance() else { panic!("expected technique draw") };
        assert_eq!((point.cursor, point.id.ability.as_str()), (0, technique));
        assert!(trial.first_zero_crit().is_none());
        let mut failed = trial.fork();
        failed.set_random_script(vec![0.]).unwrap();
        failed.pause_random_configs(false).unwrap();
        failed.resolve_random(&point.id, None).unwrap();
        let Boundary::Unknown(gap) = failed.advance() else { panic!("expected script gap") };
        assert!(gap.detail.contains("script exhausted"), "{}", gap.detail);
        assert_eq!(gap.event.as_ref().unwrap().random_cursor, 1);
        assert_eq!(failed.advance(), Boundary::Unknown(gap));
        trial.pause_random_configs(false).unwrap();
        assert_eq!(trial.resolve_random(&point.id, None), Ok(None));
        assert_eq!(observation(&trial), observation(&direct));
        assert_eq!(trial.advance(), direct.advance());
        let zero = trial.first_zero_crit().unwrap();
        assert_eq!((zero.id.ability.as_str(), zero.cursor, zero.rate), (technique, 1, 0.));
        assert_eq!(failed.first_zero_crit(), Some(zero));
        assert!(direct.first_zero_crit().is_none());
        assert!(trial.trace().random.len() > 1);
        assert_eq!(observation(&trial), observation(&direct));
    }
    // A stage buff OnAdd precedes the technique, and neither parent may replay.
    let index = Arc::get_mut(loader.ability_index.as_mut().unwrap()).unwrap();
    let stage = "StageAbility_BattleCommonRule";
    index.abilities.get_mut(stage).unwrap()["OnAdd"].as_array_mut().unwrap().insert(0, draw);
    let prepared = config.prepare(&mut loader).unwrap();
    let mut direct = Session::from_prepared(&prepared, 117).unwrap();
    let mut paused = Session::from_prepared_before_entry(&prepared, 117, controls).unwrap();
    paused.pause_random_configs(true).unwrap();
    for (cursor, name) in [(0, stage), (1, technique)] {
        let Boundary::Chance(point) = paused.advance() else { panic!("expected {name} draw") };
        assert_eq!((point.cursor, point.id.ability.as_str()), (cursor, name));
        let tasks = paused.task_count();
        let before = paused.trace().random.len();
        assert!(matches!(paused.resolve_random(&point.id, Some("invalid")), Err(Reject::Illegal(_))));
        assert_eq!(paused.task_count(), tasks);
        assert_eq!(paused.trace().random.len(), before);
        assert_eq!(paused.advance(), Boundary::Chance(point.clone()));
        let mut branch = paused.fork();
        assert_eq!(branch.resolve_random(&point.id, Some(&point.candidates[0].value)), Ok(None));
        assert_eq!(branch.trace().random[before].source, RandomSource::Forced);
        assert_eq!(paused.resolve_random(&point.id, None), Ok(None));
    }
    assert_eq!(paused.advance(), direct.advance());
    assert_eq!(paused.task_count(), direct.task_count());
    assert_eq!(observation(&paused), observation(&direct));
}

#[test]
#[ignore = "requires the fixed 4.8.0 battle data and a large Rust test stack"]
fn expected_crit_replays_from_entry_without_changing_prepared_or_native_sessions() {
    let data = std::env::var_os("HSR_AXIS_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480"));
    let idx = AbilityIndex::load_with_cache(&data, None).unwrap();
    let mut loader = GameDataLoader::with_ability_index(data, idx.into());
    let config = input();
    let prepared = config.prepare(&mut loader).unwrap();
    let mut expected = Session::from_prepared_expected(&prepared, 71).unwrap();
    let mut rebuilt = Session::new_expected(&config, &mut loader, 71).unwrap();
    let mut fork = expected.fork();
    let mut native = Session::from_prepared(&prepared, 71).unwrap();
    assert!(native.trace().random.is_empty() && expected.trace().random.is_empty());
    let first = expected.advance();
    assert!(matches!(first, Boundary::Decision(_)), "{first:?}");
    for session in [&mut rebuilt, &mut fork] {
        assert_eq!(session.advance(), first);
        assert_eq!(observation(session), observation(&expected));
        assert_eq!(session.trace().controls, expected.trace().controls);
    }
    let trace = expected.trace();
    assert_eq!(trace.controls.len(), 1);
    assert_eq!(trace.controls[0].control, Control::ExpectedCrit);
    let means = trace.damage.iter().filter(|h| h.expected_crit_rate.is_some()).count();
    assert!(means > 0);
    assert_eq!(native.advance(), first);
    let actual = native.trace();
    assert!(actual.controls.is_empty());
    assert!(actual.damage.iter().all(|h| h.expected_crit_rate.is_none()));
    assert_eq!(actual.random.len(), trace.random.len() + means);
    println!(
        "opening: {means} expected hits, {} native draws, {} exploration draws",
        actual.random.len(), trace.random.len()
    );
    assert!(expected.sim.world.require_natural_rng().is_err());
}

#[test]
#[ignore = "requires the fixed 4.8.0 battle data and a large Rust test stack"]
fn strict_axis_fork_batch_and_replay() {
    let data = std::env::var_os("HSR_AXIS_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480"));
    let idx = AbilityIndex::load_with_cache(&data, None).unwrap();
    let mut loader = GameDataLoader::with_ability_index(data, idx.into());
    let config = input();
    let mut root = Session::new(&config, &mut loader, 71).unwrap();
    let first = root.advance();
    let before = observation(&root);
    let prepared = config.prepare(&mut loader).unwrap();
    let mut automatic = Session::from_prepared(&prepared, 71).unwrap();
    automatic.pause_bounces(true).unwrap();
    automatic.pause_crits(true).unwrap();
    automatic.pause_enemy_targets(true).unwrap();
    automatic.pause_modifier_chances(true).unwrap();
    automatic.pause_retargets(true).unwrap();
    for i in 0..26 {
        let Boundary::Chance(point) = automatic.advance() else {
            panic!("expected an opening draw {i}")
        };
        assert_eq!(
            point.id.kind,
            if i < 20 {
                RandomKind::Bounce
            } else {
                RandomKind::Crit
            }
        );
        if i == 20 {
            assert!(automatic.player_view().is_none());
            assert_eq!(automatic.trace().pending_random.as_ref(), Some(&point));
            let mut stale = point.id.clone();
            stale.occurrence += 1;
            assert_eq!(
                automatic.resolve_random(&stale, None),
                Err(Reject::WrongAnchor)
            );
            assert!(matches!(
                automatic.resolve_random(&point.id, Some("0")),
                Err(Reject::Illegal(_))
            ));
            for choice in ["true", "false"] {
                let mut branch = automatic.fork();
                assert_eq!(branch.resolve_random(&point.id, Some(choice)), Ok(None));
                let trace = branch.trace();
                let draw = &trace.random[i];
                assert_eq!(draw.source, RandomSource::Forced);
                assert_eq!(draw.candidates[draw.selected].value, choice);
                assert_eq!(trace.random.len(), i + 1);
            }
            assert_eq!(automatic.advance(), Boundary::Chance(point.clone()));
        }
        if i == 23 {
            let mut natural = automatic.fork();
            natural.pause_crits(false).unwrap();
            let change = natural.trace().controls.last().unwrap();
            assert_eq!(change.pending.as_ref(), Some(&point.id));
            assert_eq!(
                (change.after_steps, change.random_cursor),
                (0, point.cursor)
            );
            assert_eq!(
                change.control,
                Control::Pause {
                    kind: RandomKind::Crit,
                    enabled: false
                }
            );
            assert_eq!(natural.resolve_random(&point.id, None), Ok(None));
            assert_eq!(natural.advance(), first);
            assert_eq!(observation(&natural), before);
        }
        assert_eq!(automatic.resolve_random(&point.id, None), Ok(None));
    }
    let expected = [
        RandomKind::Bounce,
        RandomKind::Crit,
        RandomKind::EnemyTarget,
        RandomKind::ModifierChance,
        RandomKind::Retarget,
    ];
    let trace = automatic.trace();
    assert_eq!(trace.controls.len(), expected.len());
    for (change, kind) in trace.controls.iter().zip(expected) {
        assert_eq!(
            change.control,
            Control::Pause {
                kind,
                enabled: true
            }
        );
    }
    assert!(root.trace().controls.is_empty());
    assert_eq!(automatic.advance(), first);
    assert!(automatic.prefix().is_empty() && automatic.trace().receipts.is_empty());
    assert_eq!(observation(&automatic), before);
    assert_eq!(root.advance(), first);
    assert_eq!(observation(&root), before);
    let Boundary::Decision(d) = first else {
        panic!("{first:?}")
    };
    assert_eq!(d.anchor.window, Window::Insert);
    assert_eq!(d.anchor.actor, "UID_1501");
    let steps = [ActionKind::Basic, ActionKind::Skill].map(|kind| cast(&d, kind));
    let mut foreign = steps[0].clone();
    foreign.anchor.source = axis_sources::peak_verdict()
        .into_iter()
        .find(|step| step.anchor.source != d.anchor.source)
        .unwrap()
        .anchor
        .source;
    assert!(foreign.anchor.source.is_some());
    assert_eq!(root.submit(&foreign), Err(Reject::WrongAnchor));
    assert_eq!(observation(&root), before);
    let mut legacy = steps[0].clone();
    assert!(legacy.anchor.source.take().is_some());
    assert!(prepared
        .verify_axis(std::slice::from_ref(&legacy), &[71], &[99])
        .unwrap_err()
        .contains("missing source"));
    assert_eq!(root.submit(&legacy), Err(Reject::WrongAnchor));
    let (diagnosis, migrated) =
        diagnose_legacy_axis(&config, &mut loader, std::slice::from_ref(&legacy), 71);
    assert!(diagnosis.legacy_diagnostic);
    assert_eq!(diagnosis.consumed, 1);
    assert_eq!(migrated.unwrap().prefix(), &steps[..1]);
    assert_eq!(
        serde_json::to_value(&diagnosis).unwrap()["legacy_diagnostic"],
        true
    );
    legacy.anchor.occurrence += 1;
    assert!(matches!(
        diagnose_legacy_axis(&config, &mut loader, &[legacy], 71)
            .0
            .outcome,
        Outcome::WrongAnchor { .. }
    ));
    let mut wrong = steps[0].clone();
    wrong.anchor.occurrence += 1;
    let mut illegal = steps[0].clone();
    illegal.command = Command::Cast {
        actor: "not-an-actor".into(),
        kind: ActionKind::Basic,
        skill_key: "Skill01".into(),
        targets: vec![],
    };
    assert_eq!(root.submit(&wrong), Err(Reject::WrongAnchor));
    assert!(matches!(root.submit(&illegal), Err(Reject::Illegal(_))));
    assert_eq!(observation(&root), before);
    assert!(matches!(
        replay_axis(&config, &mut loader, &[wrong], 71).0.outcome,
        Outcome::WrongAnchor { .. }
    ));
    assert!(matches!(
        replay_axis(&config, &mut loader, &[illegal], 71).0.outcome,
        Outcome::Illegal { .. }
    ));
    assert!(matches!(
        replay_axis(&config, &mut loader, &[], 71).0.outcome,
        Outcome::Exhausted { .. }
    ));

    let mut batch = root.fork_batch(steps.len()).collect::<Vec<_>>();
    let results = advance_batch(batch.iter_mut().zip(steps.iter().map(Some)));
    assert_eq!(results.len(), steps.len());
    assert_ne!(observation(&batch[0]), observation(&batch[1]));
    for i in (0..steps.len()).rev() {
        let mut serial = root.fork();
        serial.submit(&steps[i]).unwrap();
        assert_eq!(results[i], Ok(serial.advance()));
        let (row, rebuilt) = replay_axis(&config, &mut loader, &steps[i..=i], 71);
        assert_eq!(row.consumed, 1);
        assert_eq!(observation(&batch[i]), observation(&serial));
        let mut rebuilt = rebuilt.unwrap();
        assert!(rebuilt.set_random_script(vec![0.4]).is_err());
        assert!(rebuilt.pause_crits(true).is_err());
        assert!(rebuilt.pause_bounces(true).is_err());
        assert!(rebuilt.pause_random_configs(true).is_err());
        assert!(rebuilt.pause_random_chances(true).is_err());
        assert!(rebuilt.pause_enemy_targets(true).is_err());
        assert!(rebuilt.pause_modifier_chances(true).is_err());
        assert!(rebuilt.pause_retargets(true).is_err());
        assert!(rebuilt
            .round_robin_bounces(Some("UID_1506".into()))
            .is_err());
        assert!(rebuilt.trace().controls.is_empty());
        assert_eq!(observation(&batch[i]), observation(&rebuilt));
        serial.release();
    }
    assert_eq!(observation(&root), before);
    let seeds = [11, 3301, u64::MAX, 0];
    assert!(prepared.verify_axis(&steps[..1], &[71], &[11, 71]).is_err());
    let reviews = verify_axis(&config, &mut loader, &steps[..1], &[71, 99], &seeds).unwrap();
    assert_eq!(reviews.len(), seeds.len());
    assert_eq!(
        reviews,
        prepared
            .verify_axis(&steps[..1], &[71, 99], &seeds)
            .unwrap()
    );
    for (row, seed) in reviews.into_iter().zip(seeds) {
        assert_eq!(row, replay_axis(&config, &mut loader, &steps[..1], seed).0);
    }

    let mut missing_roll = root.fork();
    missing_roll.pause_random_chances(true).unwrap();
    missing_roll.set_random_script(Vec::new()).unwrap();
    assert!(matches!(
        missing_roll.submit(&steps[1]),
        Err(Reject::Gap(_))
    ));
    let Boundary::Unknown(gap) = missing_roll.advance() else {
        panic!("missing random script gap")
    };
    assert_eq!(gap.config, &config);
    assert_eq!(gap.seed, 71);
    assert_eq!(gap.attempted.as_ref(), Some(&steps[1]));
    assert!(gap.prefix.is_empty() && gap.event.is_some());
    assert!(gap.detail.contains("script exhausted"));
    assert_eq!(gap.remaining_random_script, Some(0));
    assert!(gap.controlled_draws.is_empty());
    assert_eq!(gap.controls, missing_roll.trace().controls);
    assert_eq!(gap.controls.len(), 2);
    assert_eq!(
        gap.controls[0].control,
        Control::Pause {
            kind: RandomKind::ByRandomChance,
            enabled: true
        }
    );
    let change = &gap.controls[1];
    assert_eq!(change.control, Control::Script(vec![]));
    assert_eq!(
        (change.after_steps, change.random_cursor),
        (0, root.snapshot().random_cursor)
    );
    assert_eq!(change.decision.as_ref(), Some(&d.anchor));
    assert_eq!(change.tasks, root.sim.world.task_count);
    assert!(gap
        .data_sources
        .contains_key("Avatar_Sparxie_00_Skill02_Phase02"));
    assert_eq!(missing_roll.advance(), Boundary::Unknown(gap));
    assert!(missing_roll.player_view().is_none());

    check_input_receipts(root.fork());
    chance_forks_preserve_pending_skill_and_match_natural_replay(root, &steps[1], &mut loader);
    check_challenge_first_windows(&mut loader, config);
    check_fixed_axis_terminal_precedence(&mut loader);
}

fn check_challenge_first_windows(loader: &mut GameDataLoader, mut config: BattleInput) {
    config.stage_id = 30128121;
    config.endgame = Endgame::MemoryOfChaos(ChallengeOptions {
        group_id: 1038,
        tierce: false,
        selected_buff_id: None,
    });
    let (row, moc) = replay_axis(&config, loader, &[], 3301);
    assert!(matches!(row.outcome, Outcome::Exhausted { .. }), "{row:?}");
    let moc = moc.unwrap();
    let snap = moc.snapshot();
    assert!(matches!(
        snap.mode_progress,
        Ok(ModeProgress::MemoryOfChaos {
            rounds_left: 30,
            ..
        })
    ));
    assert_eq!(snap.challenge_turn_limit, Some(30));
    assert_eq!(snap.countdown_ticks, Some(0));
    assert_eq!(snap.challenge_turns_elapsed, 0);

    config.stage_id = 30128122;
    let (row, missing) = replay_axis(&config, loader, &[], 3301);
    let Outcome::Unknown(gap) = row.outcome else {
        panic!("{row:?}")
    };
    assert!(missing.is_none());
    assert!(gap.detail.contains("missing MoC history"), "{}", gap.detail);

    config.stage_id = 420594;
    config.endgame = Endgame::ApocalypticShadow(ChallengeOptions {
        group_id: 3024,
        tierce: false,
        selected_buff_id: Some(3111083),
    });
    let (row, shadow) = replay_axis(&config, loader, &[], 3301);
    assert!(matches!(row.outcome, Outcome::Exhausted { .. }), "{row:?}");
    let shadow = shadow.unwrap();
    let snap = shadow.snapshot();
    assert!(matches!(
        snap.mode_progress,
        Ok(ModeProgress::ApocalypticShadow { .. })
    ));
    assert_eq!(snap.challenge_turn_limit, None);
    assert_eq!(snap.countdown_ticks, None);
}

fn check_fixed_axis_terminal_precedence(loader: &mut GameDataLoader) {
    // Supplied history only: the former no-technique node 1 route has an unresolved AI target.
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Fixture {
        challenge_history: Vec<NodeScore>,
        steps: Vec<Step>,
    }
    let fixture: Fixture = serde_json::from_str(include_str!(
        "../../../tests/fixtures/axis480-moc-5701-node2.json"
    ))
    .unwrap();
    let mut config = input();
    config.stage_id = 30128012;
    config.avatars.truncate(2);
    config.endgame = Endgame::MemoryOfChaos(ChallengeOptions {
        group_id: 1038,
        tierce: false,
        selected_buff_id: None,
    });
    config.pre_battle = Some(PreBattle {
        technique_order: vec![1, 0],
        attacker_slot: 0,
    });
    config.challenge_history = fixture.challenge_history;
    let mut axis = axis_sources::bind(
        fixture.steps,
        include_str!("../../../tests/fixtures/axis480-moc-5701-node2-sources.json"),
    );
    let (row, _) = replay_axis(&config, loader, &axis, 3301);
    let Outcome::Victory(score) = row.outcome else {
        panic!("{row:?}")
    };
    // An input-format case is not evidence that the upstream route can produce this score.
    assert!(row
        .history_gap
        .as_deref()
        .is_some_and(|e| e.contains("equipment occupancy unverified")));
    assert_eq!(row.consumed, axis.len());
    // An unreachable extra command cannot invalidate an earlier native win.
    axis.push(axis[0].clone());
    let (early, _) = replay_axis(&config, loader, &axis, 3301);
    assert_eq!(early.outcome, Outcome::EarlyVictory(score));
    assert_eq!(early.consumed, row.consumed);
    config.max_turns = 1;
    let (limited, _) = replay_axis(&config, loader, &axis, 3301);
    assert_eq!(limited.outcome, Outcome::Truncated);
    assert_eq!(limited.consumed, 1);
}

fn check_input_receipts(mut s: Session<'_>) {
    let axis = axis_sources::peak_verdict();
    for (i, step) in axis[..17].iter().enumerate() {
        assert_eq!(&s.decision().unwrap().anchor, &step.anchor);
        if i == 2 {
            let wait = s
                .fork()
                .submit(&Step {
                    anchor: step.anchor.clone(),
                    command: Command::Wait,
                })
                .unwrap();
            assert_eq!(wait.phase, ReceiptPhase::Wait);
            assert!(wait.completed && wait.executed_targets.is_none());
            assert_eq!(wait.dmg_log_start, wait.dmg_log_end);
            assert_eq!(
                (wait.bp_spent, wait.boost_spent, wait.energy_spent),
                (0, 0, 0.0)
            );
        }
        s.submit(step).unwrap();
        assert!(matches!(s.advance(), Boundary::Decision(_)));
    }
    let trace = s.trace();
    assert_eq!(trace.receipts.len(), 17);
    let wolf = &trace.receipts[2];
    assert_eq!((wolf.energy_spent, wolf.energy_after), (60.0, Some(41.0)));
    assert_eq!(trace.receipts[3].energy_spent, 180.0);
    // Four accepted input frames partition one parent action. Only the last closes it.
    let turns: Vec<_> = trace.turns.iter().filter(|t| t.action_seq == 13).collect();
    assert_eq!(turns.len(), 1);
    let mut start = turns[0].dmg_log_start;
    for (i, r) in trace.receipts[4..8].iter().enumerate() {
        assert!(r.completed && r.action == 13);
        assert_eq!(
            r.phase,
            if i < 3 {
                ReceiptPhase::AwaitConfirm
            } else {
                ReceiptPhase::Resolved
            }
        );
        assert_eq!(r.dmg_log_start, start);
        assert!(r.dmg_log_end > start);
        start = r.dmg_log_end;
    }
    assert_eq!(start, turns[0].dmg_log_end);

    let mut direct = s.fork();
    assert!(Arc::ptr_eq(&direct.bp.0, &s.bp.0));
    let before = s.trace().bp.to_vec();
    direct.submit(&axis[17]).unwrap();
    assert!(!Arc::ptr_eq(&direct.bp.0, &s.bp.0));
    assert_eq!(s.trace().bp, before);
    let next = direct.advance();
    let mut failed = s.fork();
    failed.set_random_script(Vec::new()).unwrap();
    assert!(matches!(failed.submit(&axis[17]), Err(Reject::Gap(_))));
    let paid = failed.trace().bp.to_vec();
    assert_eq!(paid.len(), before.len() + 1);
    assert_eq!(paid.last().unwrap().change, -1);
    assert!(matches!(failed.advance(), Boundary::Unknown(_)));
    assert!(failed.submit(&axis[17]).is_err());
    assert_eq!(failed.trace().bp, paid);

    s.pause_random_chances(true).unwrap();
    s.pause_random_configs(true).unwrap();
    let mut receipt = s.submit(&axis[17]).unwrap();
    assert_eq!(s.trace().bp, paid);
    for phase in [
        ReceiptPhase::BeforeSkill,
        ReceiptPhase::InSkill,
        ReceiptPhase::Resolved,
    ] {
        assert_eq!(s.trace().receipts.last(), Some(&receipt));
        assert_eq!(receipt.phase, phase);
        assert_eq!((receipt.bp_spent, receipt.boost_spent), (1, 0));
        let started = phase != ReceiptPhase::BeforeSkill;
        assert_eq!(receipt.ability.is_some(), started);
        assert_eq!(receipt.executed_targets.is_some(), started);
        assert_eq!(receipt.completed, phase == ReceiptPhase::Resolved);
        if !receipt.completed {
            let Boundary::Chance(point) = s.advance() else {
                panic!("missing listener or prize draw")
            };
            let paused = s.fork();
            let resumed = s.resolve_random(&point.id, None).unwrap().unwrap();
            assert_eq!(paused.trace().receipts.last(), Some(&receipt));
            receipt = resumed;
        }
    }
    assert_eq!(s.advance(), next);
    assert_eq!(s.decision().unwrap().anchor, axis[18].anchor);
    assert_eq!(observation(&s), observation(&direct));
    let trace = s.trace();
    assert_eq!(trace.prefix, &axis[..18]);
    assert_eq!(trace.receipts.len(), 18);
    assert_eq!(trace.receipts.last(), Some(&receipt));
}

fn chance_forks_preserve_pending_skill_and_match_natural_replay(
    mut root: Session<'_>,
    step: &Step,
    loader: &mut GameDataLoader,
) {
    let streak = |s: &Session<'_>| s.entity_dynamic("UID_1501", -473346646);
    assert_eq!(streak(&root), Some(4.0));
    root.pause_random_configs(true).unwrap();
    let pending = root.submit(step).unwrap();
    assert!(!pending.completed);
    assert_eq!(pending.phase, ReceiptPhase::InSkill);
    assert_eq!((pending.bp_spent, pending.boost_spent), (0, 1));
    assert_eq!(pending.bp_before, pending.bp_after);
    let Boundary::Chance(point) = root.advance() else {
        panic!("expected a live random point")
    };
    assert_eq!(point.candidates.len(), 2);
    assert_eq!(point.candidates[0].probability, 3.0 / 28.0);
    assert_eq!(point.candidates[1].probability, 25.0 / 28.0);
    let paused = observation(&root);
    assert_eq!(point.cursor, root.snapshot().random_cursor);
    assert_eq!(root.advance(), Boundary::Chance(point.clone()));
    let mut stale = point.id.clone();
    stale.occurrence += 1;
    assert_eq!(root.resolve_random(&stale, None), Err(Reject::WrongAnchor));
    assert!(root
        .resolve_random(&point.id, Some("not-a-candidate"))
        .is_err());
    assert_eq!(paused, observation(&root));
    let play = |choice| {
        let mut branch = root.fork();
        let receipt = branch.resolve_random(&point.id, choice).unwrap().unwrap();
        assert!(receipt.completed);
        assert_eq!(receipt.phase, ReceiptPhase::Resolved);
        assert_eq!((receipt.bp_spent, receipt.boost_spent), (0, 1));
        assert_eq!(branch.trace().receipts, &[receipt]);
        assert_eq!(branch.prefix(), std::slice::from_ref(step));
        assert!(
            matches!(branch.advance(), Boundary::Decision(d) if d.anchor.window == Window::Continuous)
        );
        branch
    };
    let mut scripted = root.fork();
    scripted.set_random_script(vec![0.9, 0.1]).unwrap();
    assert!(scripted
        .force_random(point.id.clone(), point.candidates[0].value.clone())
        .is_err());
    scripted.resolve_random(&point.id, None).unwrap();
    assert!(scripted.finish_random_controls().is_err());
    assert_eq!(scripted.trace().remaining_random_script, Some(1));
    assert_eq!(scripted.trace().controls.len(), 2);
    assert_eq!(
        scripted.trace().controls[1].pending.as_ref(),
        Some(&point.id)
    );
    assert_eq!(root.trace().remaining_random_script, None);
    let a = play(Some(&point.candidates[0].value));
    let b = play(Some(&point.candidates[1].value));
    assert_eq!(a.trace().random[point.cursor as usize].selected, 0);
    assert_eq!(b.trace().random[point.cursor as usize].selected, 1);
    assert_ne!(a.snapshot().bp, b.snapshot().bp);
    assert_eq!(
        (streak(&a), streak(&b), streak(&root)),
        (Some(0.0), Some(5.0), Some(4.0))
    );
    assert_eq!(
        observation(&b),
        observation(&play(Some(&point.candidates[1].value)))
    );
    assert_eq!(
        observation(&a),
        observation(&play(Some(&point.candidates[0].value)))
    );
    let (_, rebuilt) = replay_axis(root.config, loader, std::slice::from_ref(step), 71);
    let mut natural = play(None);
    assert_eq!(observation(&natural), observation(&rebuilt.unwrap()));
    let basic = cast(natural.decision().unwrap(), ActionKind::Basic);
    let receipt = natural.submit(&basic).unwrap();
    let Command::Cast { targets, .. } = &basic.command else {
        unreachable!()
    };
    assert_eq!(receipt.executed_targets.as_ref(), Some(targets));
    assert_eq!(targets.len(), 1);
    let trace = natural.trace();
    let hits = &trace.damage[receipt.dmg_log_start..receipt.dmg_log_end];
    assert!(hits.iter().any(|hit| hit.target == targets[0]));
    assert!(hits.iter().any(|hit| hit.target != targets[0]));
    assert_eq!(paused, observation(&root));
}
