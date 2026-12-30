//! Repeatable random-branch coverage audit tests (synthetic + self-contained 4.8.0 fixtures).

#[allow(dead_code)]
#[path = "fixtures/axis_sources.rs"]
mod axis_sources;

use hsr_data::{AbilityIndex, GameDataLoader};
use hsr_kernel::{
    axis::{
        coverage::{
            audit_branch_coverage, audit_prepared_branch_coverage, enable_all_pauses,
            probe_paused_immutability, scan_static_random_sites, validate_candidates,
            validate_continuous_sample, AuditVerdict, BranchAuditOptions, BranchAuditReport,
            DrawPhase, IssueCategory, OutcomeLabel,
        },
        session::{Boundary, EntryControls, Session, Step},
        BattleInput, ChallengeOptions, Endgame, PeakOptions, Tier,
    },
    priority_table::ActionKind,
    simulator::strict::{Command, Decision},
    vm::random::{
        ContinuousSample, RandomCandidate, RandomEvent, RandomId, RandomKind, RandomSource,
    },
};
use serde_json::json;
use std::{path::PathBuf, sync::Arc};

fn with_large_stack<F, R>(f: F) -> R
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(f)
        .expect("spawn 32MiB test thread")
        .join()
        .expect("test thread panicked")
}

fn data_root() -> PathBuf {
    std::env::var_os("HSR_AXIS_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480"))
}

fn fixture() -> (GameDataLoader, BattleInput) {
    let root = data_root();
    let index = AbilityIndex::load_with_cache(&root, None).unwrap();
    let loader = GameDataLoader::with_ability_index(root, index.into());
    let config: BattleInput =
        serde_json::from_str(include_str!("../examples/axis480-peak-12-extreme-max.json")).unwrap();
    (loader, config)
}

fn record_steps(
    config: &BattleInput,
    loader: &mut GameDataLoader,
    seed: u64,
    limit: Option<usize>,
    mut pick: impl FnMut(usize, &Decision) -> Command,
) -> Vec<Step> {
    let mut session = Session::new(config, loader, seed).unwrap();
    loop {
        let n = session.prefix().len();
        if limit.is_some_and(|lim| n >= lim) {
            break;
        }
        match session.advance() {
            Boundary::Decision(d) => {
                let command = pick(n, &d);
                session.submit(&Step { anchor: d.anchor, command }).unwrap();
            }
            Boundary::Terminal(_) | Boundary::Truncated | Boundary::Unknown(_) => break,
            other => panic!("unexpected {other:?}"),
        }
    }
    session.prefix().to_vec()
}

fn wait_or_basic(_: usize, d: &Decision) -> Command {
    d.legal
        .iter()
        .find(|c| matches!(c, Command::Wait))
        .or_else(|| {
            d.legal
                .iter()
                .find(|c| matches!(c, Command::Cast { kind: ActionKind::Basic, .. }))
        })
        .unwrap()
        .clone()
}

fn moc_30128041_cmd(n: usize, _: &Decision) -> Command {
    let key = ["Skill02", "Skill21", "Skill21", "Skill11"][n];
    Command::Cast {
        actor: "UID_1501".into(),
        kind: if n == 3 { ActionKind::Basic } else { ActionKind::Skill },
        skill_key: key.into(),
        targets: vec!["Monster_5013010".into()],
    }
}

#[test]
fn prepare_failure_reports_baseline_gap_and_strict_nonzero_exit() {
    let mut config: BattleInput =
        serde_json::from_str(include_str!("../examples/axis480-peak-12-extreme-max.json")).unwrap();
    config.elation_damage = false;
    let mut loader = GameDataLoader::new_memory();
    let report = audit_branch_coverage(&config, &mut loader, &[], 71, BranchAuditOptions::default());
    assert_eq!(report.verdict, AuditVerdict::CleanWithBaselineGap);
    assert_eq!((report.exit_code(true), report.exit_code(false)), (2, 0));
    assert!(!report.is_clean(true) && report.is_clean(false));
    assert_eq!(report.dynamic.baseline.outcome, OutcomeLabel::Unknown);
    assert_eq!(report.dynamic.first_issue.as_ref().unwrap().category, IssueCategory::BaselineGap);
    assert_eq!(report.dynamic.by_kind.len(), 10);

    let encoded = serde_json::to_string(&report).unwrap();
    let decoded: BranchAuditReport = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, report);
    assert!(!report.summary_line().contains('%'));
}

#[test]
fn candidate_and_continuous_validation_public_contract() {
    let id = RandomId {
        kind: RandomKind::RandomConfig,
        wave: 1,
        turn: 1,
        attack: 1,
        actor: "UID_1501".into(),
        spawn: 1,
        ability: "TestAb".into(),
        path: vec![0],
        target: None,
        target_spawn: 0,
        occurrence: 0,
    };
    let single = vec![
        RandomCandidate { value: "0".into(), probability: 0.0 },
        RandomCandidate { value: "1".into(), probability: 1.0 },
    ];
    assert!(validate_candidates(&id, &single, Some(1)).is_none());
    assert!(validate_candidates(&id, &single, Some(0)).is_some());

    let mut crit_id = id.clone();
    crit_id.kind = RandomKind::Crit;
    let tiny = vec![
        RandomCandidate { value: "true".into(), probability: 1e-18 },
        RandomCandidate { value: "false".into(), probability: 1.0 },
    ];
    assert!(validate_candidates(&crit_id, &tiny, Some(1)).is_none());
    assert!(validate_candidates(&crit_id, &tiny, Some(0)).is_none());
    assert!(validate_candidates(
        &crit_id,
        &[
            RandomCandidate { value: "true".into(), probability: 0.0 },
            RandomCandidate { value: "false".into(), probability: 1.0 },
        ],
        Some(1),
    ).is_some());
    assert!(validate_candidates(
        &crit_id,
        &[
            RandomCandidate { value: "true".into(), probability: 1e-10 },
            RandomCandidate { value: "false".into(), probability: 1.0 },
        ],
        Some(1),
    ).is_some());

    let mut cont_id = id;
    cont_id.kind = RandomKind::SetDynamicValueByRandom;
    let sample = ContinuousSample { min: 0.0, max: 1.0, value: 0.25 };
    let cont_draw = RandomEvent {
        id: cont_id,
        cursor: 0,
        candidates: vec![RandomCandidate { value: "0.25".into(), probability: 0.0 }],
        selected: 0,
        source: RandomSource::Natural,
        continuous: Some(sample.clone()),
    };
    assert!(cont_draw.selected_candidate().is_none());
    assert!(validate_continuous_sample(&cont_draw, &sample).is_none());
    let mut bad_kind = cont_draw.clone();
    bad_kind.id.kind = RandomKind::Crit;
    assert!(validate_continuous_sample(&bad_kind, &sample).is_some());
    let mut bad_val = cont_draw;
    bad_val.candidates[0].value = "0.5".into();
    assert!(validate_continuous_sample(&bad_val, &sample).is_some());
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
fn moc_30128041_entry_wave_auto_100pct_nodraw_and_non_consumption() {
    with_large_stack(|| {
        let (mut loader, base_cfg) = fixture();
        let original = axis_sources::moc_30128041(base_cfg);
        let steps = record_steps(&original, &mut loader, 117, None, moc_30128041_cmd);
        assert_eq!(steps.len(), 4);

        let prepared = original.prepare(&mut loader).unwrap();
        let before_snap = serde_json::to_value(
            Session::from_prepared(&prepared, 117).unwrap().snapshot(),
        )
        .unwrap();

        let static_scan = scan_static_random_sites(&prepared);
        assert!(static_scan.bounded && static_scan.scanned_abilities > 0 && static_scan.by_kind["Crit"] > 0);

        let report =
            audit_prepared_branch_coverage(&prepared, &steps, 117, BranchAuditOptions::default());
        assert_eq!(report.verdict, AuditVerdict::Clean, "{}", report.summary_line());
        assert_eq!(report.dynamic.baseline.outcome, OutcomeLabel::Victory);
        assert_eq!(report.dynamic.baseline.entry_draws, 3);
        assert_eq!(report.dynamic.baseline.natural_draws, 37);
        assert_eq!(report.dynamic.paused.paused_stops, 37);
        assert!(report.dynamic.issues.is_empty());
        assert!(!report.dynamic.immutability_checks.is_empty());
        assert!(report.dynamic.immutability_checks.iter().all(|c| c.passed));

        let phase_paused = |p: DrawPhase| {
            report.dynamic.by_phase.iter().find(|x| x.phase == p).unwrap().paused
        };
        assert_eq!(phase_paused(DrawPhase::Entry), 3);
        assert!(phase_paused(DrawPhase::WaveTransition) > 0);
        assert!(phase_paused(DrawPhase::Auto) > 0);
        assert!(phase_paused(DrawPhase::PlayerAction) > 0);
        assert!(report.static_reachability.as_ref().is_some_and(|s| s.bounded));

        // PreparedBattle remains untouched after static scan + paired audit.
        let after_snap = serde_json::to_value(
            Session::from_prepared(&prepared, 117).unwrap().snapshot(),
        )
        .unwrap();
        assert_eq!(before_snap, after_snap);

        // 100%-crit Sparxie removes entry draws (0/1 deterministic no-draw is not missed).
        let mut hundred = original;
        let subs = &mut hundred.avatars[1].relics[5].subs;
        for (i, count) in [(1, 3), (2, 1)] {
            subs[i].count = count;
            subs[i].steps = count;
        }
        let steps_100 = record_steps(&hundred, &mut loader, 117, None, moc_30128041_cmd);
        let r100 = audit_branch_coverage(&hundred, &mut loader, &steps_100, 117, BranchAuditOptions::default());
        assert_eq!(r100.verdict, AuditVerdict::Clean, "{}", r100.summary_line());
        assert_eq!((r100.dynamic.baseline.entry_draws, r100.dynamic.baseline.natural_draws, r100.dynamic.paused.paused_stops), (0, 7, 7));
        assert_eq!(r100.kind_stats(RandomKind::Crit).unwrap().uncaught, 0);
        assert!(r100.dynamic.deterministic_no_draw.deterministic_no_draw_hits > 0);
    });
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
fn moc_30128021_expected_crit_zero_crit_and_real_range_audit() {
    with_large_stack(|| {
        let root = data_root();
        let base_cfg: BattleInput =
            serde_json::from_str(include_str!("../examples/axis480-peak-12-extreme-max.json")).unwrap();
        let mut config = axis_sources::moc_30128041(base_cfg);
        config.stage_id = 30128021;

        // 1. Positive: expected_crit mode (ordinary hits skip RNG, real wave-2 crits still pause).
        {
            let mut loader = GameDataLoader::with_ability_index(
                root.clone(),
                Arc::new(AbilityIndex::load_with_cache(&root, None).unwrap()),
            );
            let r = audit_branch_coverage(
                &config,
                &mut loader,
                &[],
                117,
                BranchAuditOptions {
                    entry_controls: EntryControls { expected_crit: true, round_robin_all: false },
                    ..Default::default()
                },
            );
            assert_eq!(r.verdict, AuditVerdict::Clean, "{}", r.summary_line());
            assert_eq!((r.dynamic.baseline.natural_draws, r.dynamic.paused.paused_stops), (18, 18));
            assert!(r.dynamic.deterministic_no_draw.expected_crit_hits > 0);
        }

        // 2. Positive: 0% crit hit audited as deterministic no-draw via first_zero_crit.
        let mut zero_idx = AbilityIndex::load_with_cache(&root, None).unwrap();
        let technique = "Avatar_Sparxie_00_SkillMazeInLevel";
        zero_idx.abilities.get_mut(technique).unwrap()["Modifiers"]["MAvatar_Sparxie_00_Maze_Damage"]["_CallbackList"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "Event": "OnBeforeHit",
                "CallbackConfig": [{ "$type": "RPG.GameCore.ModifyDamageData", "Attacker_FixedCriticalChance": 0.0 }]
            }));
        {
            let mut loader = GameDataLoader::with_ability_index(root.clone(), Arc::new(zero_idx));
            let r = audit_branch_coverage(&config, &mut loader, &[], 117, BranchAuditOptions::default());
            assert_eq!(r.verdict, AuditVerdict::Clean, "{}", r.summary_line());
            let zero = r.dynamic.deterministic_no_draw.first_zero_crit.as_ref().expect("zero-crit record");
            assert_eq!((zero.id.ability.as_str(), zero.rate), (technique, 0.0));
        }

        // 3. Positive: discrete SetDynamicValueByRandom (IsInt=true) pauses & resumes cleanly.
        let target_ab = "Avatar_Sparxie_00_Skill04_Phase02";
        let mut int_idx = AbilityIndex::load_with_cache(&root, None).unwrap();
        int_idx.abilities.get_mut(target_ab).unwrap()["OnStart"].as_array_mut().unwrap().insert(
            0,
            json!({
                "$type": "RPG.GameCore.SetDynamicValueByRandom",
                "DynamicKey": "AuditIntRange",
                "IsInt": true,
                "Min": { "FixedValue": { "Value": 1.0 } },
                "Max": { "FixedValue": { "Value": 4.0 } }
            }),
        );
        {
            let mut loader = GameDataLoader::with_ability_index(root.clone(), Arc::new(int_idx));
            let r = audit_branch_coverage(&config, &mut loader, &[], 117, BranchAuditOptions::default());
            assert_eq!(r.verdict, AuditVerdict::Clean, "{}", r.summary_line());
            let kc = r.kind_stats(RandomKind::SetDynamicValueByRandom).unwrap();
            assert_eq!((kc.natural, kc.paused, kc.uncaught), (1, 1, 0));
        }

        // 4. Real-engine NEGATIVE (#55): continuous SetDynamicValueByRandom (IsInt=false)
        // succeeds in baseline with ContinuousSample metadata, stops before draw when paused.
        let mut cont_idx = AbilityIndex::load_with_cache(&root, None).unwrap();
        cont_idx.abilities.get_mut(target_ab).unwrap()["OnStart"].as_array_mut().unwrap().insert(
            0,
            json!({
                "$type": "RPG.GameCore.SetDynamicValueByRandom",
                "DynamicKey": "AuditContRange",
                "IsInt": false,
                "Min": { "FixedValue": { "Value": 0.0 } },
                "Max": { "FixedValue": { "Value": 1.0 } }
            }),
        );
        let mut cont_loader = GameDataLoader::with_ability_index(root, Arc::new(cont_idx));
        let neg = audit_branch_coverage(&config, &mut cont_loader, &[], 117, BranchAuditOptions::default());
        assert_eq!(neg.verdict, AuditVerdict::Regression);
        assert_eq!((neg.exit_code(true), neg.exit_code(false)), (1, 1));
        assert_eq!((neg.dynamic.baseline.outcome, neg.dynamic.paused.outcome), (OutcomeLabel::Victory, OutcomeLabel::Unknown));
        let kc = neg.kind_stats(RandomKind::SetDynamicValueByRandom).unwrap();
        assert_eq!((kc.continuous, kc.uncaught, kc.issues), (1, 0, 1));
        let first = neg.dynamic.first_issue.as_ref().unwrap();
        assert_eq!(first.category, IssueCategory::UnsupportedPause);
        assert_eq!(first.cursor, Some(3));
        assert_eq!(first.position.ability.as_deref(), Some(target_ab));
    });
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
fn peak_437_native_and_round_robin_all_and_knight_and_unicorn_live_immutability() {
    with_large_stack(|| {
        let (mut loader, peak_cfg) = fixture();
        let peak_steps = axis_sources::peak_current_verdict();
        assert_eq!(peak_steps.len(), 437);

        let peak = audit_branch_coverage(&peak_cfg, &mut loader, &peak_steps, 71, BranchAuditOptions::default());
        assert_eq!(peak.verdict, AuditVerdict::Clean, "{}", peak.summary_line());
        for run in [&peak.dynamic.baseline, &peak.dynamic.paused] {
            assert_eq!(run.outcome, OutcomeLabel::Victory);
            assert_eq!((run.consumed_steps, run.damage_hits, run.auto_ultras), (437, 5890, 2));
            assert_eq!(run.final_cursor, Some(3645));
        }
        assert_eq!((peak.dynamic.baseline.natural_draws, peak.dynamic.paused.paused_stops), (3645, 3645));
        for (kind, expected) in [
            (RandomKind::Bounce, 3037),
            (RandomKind::Crit, 54),
            (RandomKind::RandomConfig, 325),
            (RandomKind::ByRandomChance, 216),
            (RandomKind::EnemyTarget, 13),
        ] {
            let stats = peak.kind_stats(kind).unwrap();
            assert_eq!((stats.natural, stats.paused, stats.uncaught), (expected, expected, 0));
        }
        assert_eq!(peak.dynamic.immutability_checks.len(), 5);
        assert!(peak.dynamic.immutability_checks.iter().all(|c| c.passed));

        // RoundRobinAll policy draws are counted as policy, not uncaught.
        let rr = audit_branch_coverage(
            &peak_cfg,
            &mut loader,
            &peak_steps[..8],
            71,
            BranchAuditOptions {
                entry_controls: EntryControls { expected_crit: false, round_robin_all: true },
                ..Default::default()
            },
        );
        assert_eq!(rr.verdict, AuditVerdict::Clean, "{}", rr.summary_line());
        assert_eq!(rr.dynamic.baseline.outcome, OutcomeLabel::Exhausted);
        assert!(rr.kind_stats(RandomKind::Bounce).unwrap().policy > 0);
        assert_eq!(rr.kind_stats(RandomKind::Bounce).unwrap().uncaught, 0);

        // Knight 30512012 (ModifierChance + Retarget).
        let mut knight_cfg = peak_cfg.clone();
        knight_cfg.stage_id = 30512012;
        knight_cfg.endgame = Endgame::AnomalyArbitration(PeakOptions {
            tier: Tier::Knight,
            cycle_limit: 7,
            rage_window_cycles: 4,
            reset_cycle_gauge_on_wave_switch: false,
            tag_buff_ids: vec![3033090],
            selected_buff_id: None,
        });
        let knight_steps = record_steps(&knight_cfg, &mut loader, 3301, None, wait_or_basic);
        let knight = audit_branch_coverage(&knight_cfg, &mut loader, &knight_steps, 3301, BranchAuditOptions::default());
        assert_eq!(knight.verdict, AuditVerdict::Clean, "{}", knight.summary_line());
        assert_eq!(
            (knight.dynamic.baseline.outcome, knight.dynamic.paused.outcome),
            (OutcomeLabel::Defeat, OutcomeLabel::Defeat)
        );
        assert_eq!((knight.dynamic.baseline.consumed_steps, knight.dynamic.paused.consumed_steps), (382, 382));
        assert_eq!(
            (
                knight.dynamic.baseline.natural_draws,
                knight.dynamic.paused.paused_stops,
                knight.dynamic.baseline.final_cursor,
                knight.dynamic.paused.final_cursor,
            ),
            (637, 637, Some(637), Some(637))
        );
        assert_eq!((knight.dynamic.baseline.damage_hits, knight.dynamic.paused.damage_hits), (797, 797));
        assert_eq!(knight.dynamic.by_kind.values().filter(|k| k.natural > 0 || k.paused > 0).count(), 6);
        for (kind, expected) in [
            (RandomKind::Bounce, 280),
            (RandomKind::Crit, 125),
            (RandomKind::ByRandomChance, 26),
            (RandomKind::EnemyTarget, 32),
            (RandomKind::ModifierChance, 86),
            (RandomKind::Retarget, 88),
        ] {
            let stats = knight.kind_stats(kind).unwrap();
            assert_eq!(
                (stats.natural, stats.paused, stats.uncaught, stats.issues),
                (expected, expected, 0, 0),
                "knight kind={kind:?}"
            );
        }
        assert_eq!(knight.dynamic.immutability_checks.len(), 6);
        assert!(knight.dynamic.immutability_checks.iter().all(|c| {
            c.passed && c.wrong_anchor_rejected && c.illegal_choice_rejected && c.state_unchanged
        }));

        // Unicorn 30128101 live paused session non-consumption proof.
        let mut unicorn_cfg = peak_cfg;
        unicorn_cfg.stage_id = 30128101;
        unicorn_cfg.pre_battle = None;
        unicorn_cfg.endgame = Endgame::MemoryOfChaos(ChallengeOptions {
            group_id: 1038,
            tierce: false,
            selected_buff_id: None,
        });
        let unicorn_steps = record_steps(&unicorn_cfg, &mut loader, 3301, Some(13), wait_or_basic);
        let mut live = Session::new_before_entry(&unicorn_cfg, &mut loader, 3301, EntryControls::default()).unwrap();
        enable_all_pauses(&mut live).unwrap();
        let retarget_point = loop {
            match live.advance() {
                Boundary::Decision(_) => {
                    live.submit(&unicorn_steps[live.prefix().len()]).unwrap();
                }
                Boundary::Chance(p) if p.id.kind == RandomKind::Retarget => break p,
                Boundary::Chance(p) => {
                    live.resolve_random(&p.id, None).unwrap();
                }
                other => panic!("unexpected {other:?}"),
            }
        };
        assert_eq!((live.prefix().len(), retarget_point.cursor), (13, 29));
        let draw = &live.trace().random[28];
        assert_eq!(draw.id.kind, RandomKind::EnemyTarget);
        assert_eq!(draw.id.ability, "Monster_W4_Unicorn_00_Skill03_Phase01");
        assert_eq!(retarget_point.id.path, [0, 2, 0]);
        let snap_before = serde_json::to_value(live.snapshot()).unwrap();
        let imm = probe_paused_immutability(&live);
        assert!(imm.passed && imm.wrong_anchor_rejected && imm.illegal_choice_rejected && imm.state_unchanged);
        assert_eq!(imm.cursor, retarget_point.cursor);
        assert_eq!(serde_json::to_value(live.snapshot()).unwrap(), snap_before);
        assert_eq!(live.advance(), Boundary::Chance(retarget_point));
    });
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
fn builtin_known_baseline_gap_catches_prior_draws_and_exits_strictly() {
    with_large_stack(|| {
        let root = data_root();
        let mut index = AbilityIndex::load_with_cache(&root, None).unwrap();
        let base_cfg: BattleInput =
            serde_json::from_str(include_str!("../examples/axis480-peak-12-extreme-max.json")).unwrap();
        let config = axis_sources::moc_30128041(base_cfg);

        // Malformed RandomConfig in post-entry Skill04: 3 entry crits pause before shared baseline gap.
        let target_ab = "Avatar_Sparxie_00_Skill04_Phase02";
        index.abilities.get_mut(target_ab).unwrap()["OnStart"].as_array_mut().unwrap().insert(
            0,
            json!({ "$type": "RPG.GameCore.RandomConfig", "TaskList": [[], []] }),
        );
        let mut loader = GameDataLoader::with_ability_index(root, Arc::new(index));
        let r = audit_branch_coverage(&config, &mut loader, &[], 117, BranchAuditOptions::default());
        assert_eq!(r.verdict, AuditVerdict::CleanWithBaselineGap, "{}", r.summary_line());
        assert_eq!((r.exit_code(true), r.exit_code(false)), (2, 0));
        assert_eq!((r.dynamic.baseline.entry_draws, r.dynamic.baseline.natural_draws, r.dynamic.paused.paused_stops), (3, 3, 3));
        assert_eq!(r.kind_stats(RandomKind::Crit).unwrap().paused, 3);
        let issue = r.dynamic.first_issue.as_ref().unwrap();
        assert_eq!((issue.category, issue.cursor), (IssueCategory::BaselineGap, Some(3)));
        assert!(r.dynamic.baseline.gap.as_ref().unwrap().data_sources.contains_key(target_ab));
    });
}

#[test]
#[ignore = "requires fixed 4.8.0 battle data and a large test stack"]
fn moc_30128021_stage_common_rule_on_add_and_technique_entry_audit() {
    with_large_stack(|| {
        let root = data_root();
        let mut index = AbilityIndex::load_with_cache(&root, None).unwrap();
        let base_cfg: BattleInput =
            serde_json::from_str(include_str!("../examples/axis480-peak-12-extreme-max.json")).unwrap();
        let mut config = axis_sources::moc_30128041(base_cfg);
        config.stage_id = 30128021;

        let draw = json!({ "$type": "RPG.GameCore.RandomConfig", "OddsList": [1, 1], "TaskList": [[], []] });
        let stage_ab = "StageAbility_BattleCommonRule";
        let tech_ab = "Avatar_Sparxie_00_SkillMazeInLevel";
        index.abilities.get_mut(stage_ab).unwrap()["OnAdd"].as_array_mut().unwrap().insert(0, draw.clone());
        index.abilities.get_mut(tech_ab).unwrap()["OnStart"].as_array_mut().unwrap().insert(0, draw);

        let mut loader = GameDataLoader::with_ability_index(root, Arc::new(index));
        let prepared = config.prepare(&mut loader).unwrap();
        let r = audit_prepared_branch_coverage(&prepared, &[], 117, BranchAuditOptions::default());
        assert_eq!(r.verdict, AuditVerdict::Clean, "{}", r.summary_line());
        assert_eq!((r.dynamic.baseline.outcome, r.dynamic.paused.outcome), (OutcomeLabel::Victory, OutcomeLabel::Victory));
        assert!(r.dynamic.issues.is_empty());
        assert!(r.dynamic.baseline.entry_draws >= 2);
        let entry_phase = r.dynamic.by_phase.iter().find(|p| p.phase == DrawPhase::Entry).unwrap();
        assert_eq!(entry_phase.paused, r.dynamic.baseline.entry_draws);
        let rc = r.kind_stats(RandomKind::RandomConfig).unwrap();
        assert!(rc.natural >= 2 && rc.paused == rc.natural && rc.uncaught == 0);
        assert!(r.dynamic.immutability_checks.iter().all(|c| c.passed));
        assert!(r.dynamic.immutability_checks.iter().any(|c| {
            c.cursor == 0 && c.random_id.as_ref().is_some_and(|id| id.ability == stage_ab)
        }));

        // Verify consecutive OnAdd -> Technique stops both preserve immutability and fork cleanly.
        let direct = Session::from_prepared(&prepared, 117).unwrap();
        let mut live = Session::from_prepared_before_entry(&prepared, 117, EntryControls::default()).unwrap();
        enable_all_pauses(&mut live).unwrap();
        for (cursor, ability) in [(0, stage_ab), (1, tech_ab)] {
            let Boundary::Chance(point) = live.advance() else { panic!("expected {ability} draw") };
            assert_eq!((point.cursor, point.id.ability.as_str()), (cursor, ability));
            let imm = probe_paused_immutability(&live);
            assert!(imm.passed, "{imm:?}");
            let mut branch = live.fork();
            assert_eq!(branch.resolve_random(&point.id, Some(&point.candidates[0].value)), Ok(None));
            assert_eq!(branch.trace().random[cursor as usize].source, RandomSource::Forced);
            assert_eq!(live.resolve_random(&point.id, None), Ok(None));
        }
        assert!(direct.trace().random.len() >= 2);
        assert_eq!(live.trace().random[0].id.ability, stage_ab);
        assert_eq!(live.trace().random[1].id.ability, tech_ab);
    });
}
