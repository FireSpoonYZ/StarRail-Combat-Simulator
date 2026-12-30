//! Repeatable CLI for native-track random branch coverage audits.
//! See `docs/axis-branch-audit.md` for fast/strict modes, exit codes, and JSON schema.

use hsr_data::{AbilityIndex, GameDataLoader};
use hsr_kernel::axis::coverage::{
    audit_branch_coverage, AuditVerdict, BranchAuditOptions, BranchAuditReport,
};
use hsr_kernel::axis::session::{Boundary, EntryControls, Session, Step};
use hsr_kernel::axis::BattleInput;
use hsr_kernel::priority_table::ActionKind;
use hsr_kernel::simulator::strict::Command;
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process,
};

#[allow(dead_code)]
#[path = "../tests/fixtures/axis_sources.rs"]
mod axis_sources;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecordingFile {
    config: BattleInput,
    #[serde(default)]
    search_seeds: Vec<u64>,
    #[serde(default)]
    steps: Vec<Step>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SuiteEntry {
    name: String,
    exit_code: i32,
    report: BranchAuditReport,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SuiteReport {
    cases: usize,
    clean: usize,
    clean_with_baseline_gap: usize,
    regressions: usize,
    exit_code: i32,
    results: Vec<SuiteEntry>,
}

const USAGE: &str = "\
usage:
  axis_branch_audit --recording RECORDING.json [--seed N] [options]
  axis_branch_audit --config CONFIG.json [--steps STEPS.json] --seed N [options]
  axis_branch_audit --suite [--feedback-dir DIR] [options]

options:
  --data DIR              4.8.0 data directory (default: $HSR_AXIS_DATA or target/tbg-480)
  --expected-crit         enable EntryControls.expected_crit
  --round-robin-all       enable EntryControls.round_robin_all
  --no-static             skip bounded static reachability hint (fast mode)
  --no-immutability       skip fork immutability probes at paused boundaries (fast mode)
  --allow-baseline-gap    exit 0 (instead of 2) on CleanWithBaselineGap
  --summary-only          print concise text summaries instead of JSON
  -h, --help              show this help

exit codes:
  0  Clean (or CleanWithBaselineGap with --allow-baseline-gap)
  1  Regression (uncaught draw, unsupported pause/kind, candidate error, paused failure, divergence)
  2  CleanWithBaselineGap in strict mode (known baseline gap or non-clean baseline stop)
  3  CLI usage, I/O, or JSON decode error";

#[derive(Default)]
struct Args {
    recording: Option<PathBuf>,
    config: Option<PathBuf>,
    steps: Option<PathBuf>,
    seed: Option<u64>,
    data_dir: Option<PathBuf>,
    suite: bool,
    feedback_dir: Option<PathBuf>,
    expected_crit: bool,
    round_robin_all: bool,
    include_static: bool,
    check_immutability: bool,
    allow_baseline_gap: bool,
    summary_only: bool,
}

fn parse_args() -> Result<Option<Args>, String> {
    let mut args = Args {
        include_static: true,
        check_immutability: true,
        ..Default::default()
    };
    let mut it = env::args().skip(1);
    while let Some(arg) = it.next() {
        let next = |it: &mut std::iter::Skip<env::Args>, flag: &str| {
            it.next().ok_or_else(|| format!("{flag} requires a value"))
        };
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(None);
            }
            "--recording" => args.recording = Some(PathBuf::from(next(&mut it, "--recording")?)),
            "--config" => args.config = Some(PathBuf::from(next(&mut it, "--config")?)),
            "--steps" => args.steps = Some(PathBuf::from(next(&mut it, "--steps")?)),
            "--seed" => {
                let s = next(&mut it, "--seed")?;
                args.seed = Some(s.parse::<u64>().map_err(|e| format!("invalid --seed {s}: {e}"))?);
            }
            "--data" => args.data_dir = Some(PathBuf::from(next(&mut it, "--data")?)),
            "--feedback-dir" => args.feedback_dir = Some(PathBuf::from(next(&mut it, "--feedback-dir")?)),
            "--suite" => args.suite = true,
            "--expected-crit" => args.expected_crit = true,
            "--round-robin-all" => args.round_robin_all = true,
            "--no-static" => args.include_static = false,
            "--no-immutability" => args.check_immutability = false,
            "--allow-baseline-gap" => args.allow_baseline_gap = true,
            "--summary-only" => args.summary_only = true,
            other => return Err(format!("unknown argument: {other}\n\n{USAGE}")),
        }
    }
    if !args.suite && args.recording.is_none() && args.config.is_none() {
        return Err(format!("expected --recording, --config, or --suite\n\n{USAGE}"));
    }
    Ok(Some(args))
}

fn load_data(custom: Option<&Path>) -> Result<GameDataLoader, String> {
    let root = custom
        .map(Path::to_path_buf)
        .or_else(|| env::var_os("HSR_AXIS_DATA").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480"));
    let index = AbilityIndex::load_with_cache(&root, None)
        .map_err(|e| format!("failed to load 4.8 data from {}: {e}", root.display()))?;
    Ok(GameDataLoader::with_ability_index(root, index.into()))
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    let bytes = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("decode {}: {e}", path.display()))
}

fn record_moc_30128041(config: &BattleInput, loader: &mut GameDataLoader, seed: u64) -> Result<Vec<Step>, String> {
    let mut session = Session::new(config, loader, seed).map_err(|g| g.detail)?;
    loop {
        match session.advance() {
            Boundary::Decision(d) => {
                let n = session.prefix().len();
                let key = ["Skill02", "Skill21", "Skill21", "Skill11"][n];
                session
                    .submit(&Step {
                        anchor: d.anchor,
                        command: Command::Cast {
                            actor: "UID_1501".into(),
                            kind: if n == 3 { ActionKind::Basic } else { ActionKind::Skill },
                            skill_key: key.into(),
                            targets: vec!["Monster_5013010".into()],
                        },
                    })
                    .map_err(|e| format!("submit step {n} failed: {e:?}"))?;
            }
            Boundary::Terminal(_) | Boundary::Truncated | Boundary::Unknown(_) => break,
            Boundary::Chance(_) => return Err("unexpected Chance in uncontrolled recorder".into()),
        }
    }
    Ok(session.prefix().to_vec())
}

fn run_suite(args: &Args, loader: &mut GameDataLoader, opts: BranchAuditOptions) -> Result<i32, String> {
    let fail_on_gap = !args.allow_baseline_gap;
    let peak_cfg: BattleInput =
        serde_json::from_str(include_str!("axis480-peak-12-extreme-max.json"))
            .map_err(|e| e.to_string())?;
    let mut entries = Vec::new();
    let mut push = |name: String, report: BranchAuditReport| {
        entries.push(SuiteEntry {
            name,
            exit_code: report.exit_code(fail_on_gap),
            report,
        });
    };

    // Built-in core scenarios (full regression matrix lives in tests/axis_branch_audit.rs).
    let moc_cfg = axis_sources::moc_30128041(peak_cfg.clone());
    let moc_steps = record_moc_30128041(&moc_cfg, loader, 117)?;
    push("moc_30128041_entry_wave_auto".into(), audit_branch_coverage(&moc_cfg, loader, &moc_steps, 117, opts));

    let mut moc_exp = moc_cfg;
    moc_exp.stage_id = 30128021;
    let exp_opts = BranchAuditOptions {
        entry_controls: EntryControls { expected_crit: true, round_robin_all: false },
        ..opts
    };
    push("moc_30128021_expected_crit".into(), audit_branch_coverage(&moc_exp, loader, &[], 117, exp_opts));

    let peak_steps = axis_sources::peak_current_verdict();
    push("peak_437_native".into(), audit_branch_coverage(&peak_cfg, loader, &peak_steps, 71, opts));

    let rr_opts = BranchAuditOptions {
        entry_controls: EntryControls { expected_crit: false, round_robin_all: true },
        ..opts
    };
    push("peak_round_robin_all_policy".into(), audit_branch_coverage(&peak_cfg, loader, &peak_steps[..8], 71, rr_opts));

    // Optional external feedback recordings (missing dir/files fail strictly with exit 3).
    if let Some(dir) = &args.feedback_dir {
        if !dir.is_dir() {
            return Err(format!("--feedback-dir does not exist or is not a directory: {}", dir.display()));
        }
        for sub in ["moc-entry-crit-5d77eee6", "moc-retarget-7f31ea53", "peak-weight-b7652b24"] {
            let path = dir.join(sub).join("recording.json");
            if !path.is_file() {
                return Err(format!("--feedback-dir missing required recording: {}", path.display()));
            }
            let rec: RecordingFile = read_json(&path)?;
            let seed = rec.search_seeds.first().copied().ok_or_else(|| format!("{}: missing searchSeeds", path.display()))?;
            push(format!("feedback:{sub}"), audit_branch_coverage(&rec.config, loader, &rec.steps, seed, opts));
        }
    }

    let (mut clean, mut with_gap, mut regressions, mut combined_exit) = (0, 0, 0, 0);
    for e in &entries {
        match e.report.verdict {
            AuditVerdict::Clean => clean += 1,
            AuditVerdict::CleanWithBaselineGap => with_gap += 1,
            AuditVerdict::Regression => regressions += 1,
        }
        if e.exit_code == 1 || (e.exit_code == 2 && combined_exit == 0) {
            combined_exit = e.exit_code;
        }
        eprintln!("[{}] {}", e.name, e.report.summary_line());
    }
    if !args.summary_only {
        let suite = SuiteReport {
            cases: entries.len(),
            clean,
            clean_with_baseline_gap: with_gap,
            regressions,
            exit_code: combined_exit,
            results: entries,
        };
        println!("{}", serde_json::to_string(&suite).map_err(|e| e.to_string())?);
    }
    Ok(combined_exit)
}

fn run_cli() -> Result<i32, String> {
    let Some(args) = parse_args()? else { return Ok(0) };
    let mut loader = load_data(args.data_dir.as_deref())?;
    let opts = BranchAuditOptions {
        entry_controls: EntryControls {
            expected_crit: args.expected_crit,
            round_robin_all: args.round_robin_all,
        },
        include_static: args.include_static,
        check_fork_immutability: args.check_immutability,
    };

    let code = if args.suite {
        run_suite(&args, &mut loader, opts)?
    } else {
        let (config, steps, seed) = if let Some(path) = &args.recording {
            let rec: RecordingFile = read_json(path)?;
            let seed = args
                .seed
                .or_else(|| rec.search_seeds.first().copied())
                .ok_or("missing --seed (and recording has empty searchSeeds)")?;
            (rec.config, rec.steps, seed)
        } else {
            let config: BattleInput = read_json(args.config.as_ref().ok_or("missing --config")?)?;
            let steps: Vec<Step> = match &args.steps {
                Some(path) => read_json(path)?,
                None => Vec::new(),
            };
            (config, steps, args.seed.ok_or("missing --seed")?)
        };
        let report = audit_branch_coverage(&config, &mut loader, &steps, seed, opts);
        let code = report.exit_code(!args.allow_baseline_gap);
        eprintln!("{}", report.summary_line());
        if !args.summary_only {
            println!("{}", serde_json::to_string(&report).map_err(|e| e.to_string())?);
        }
        code
    };
    loader.release();
    Ok(code)
}

fn main() {
    let result = std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(run_cli)
        .expect("spawn audit worker thread")
        .join()
        .unwrap_or_else(|_| Err("axis_branch_audit worker thread panicked".into()));
    match result {
        Ok(code) => process::exit(code),
        Err(err) => {
            eprintln!("error: {err}");
            process::exit(3);
        }
    }
}
