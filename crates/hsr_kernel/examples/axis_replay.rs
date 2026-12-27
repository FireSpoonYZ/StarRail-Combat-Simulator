//! Without arguments print the first strict boundary for 71/99. See docs/axis-replay.md.

use hsr_data::{AbilityIndex, GameDataLoader};
use hsr_kernel::axis::session::{replay_axis, verify_axis, Step};
use hsr_kernel::axis::BattleInput;
use serde::Deserialize;
use serde_json::json;
use std::{env, fs, path::PathBuf};

#[allow(dead_code)]
#[path = "../tests/fixtures/axis_sources.rs"]
mod axis_sources;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Review {
    steps: Vec<Step>,
    search_seeds: Vec<u64>,
    verification_seeds: Vec<u64>,
    trace_seed: Option<u64>,
}

fn peak_review(holdouts: bool) -> Result<Review, String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Seeds {
        search_seeds: Vec<u64>,
        verification_seeds: Vec<u64>,
    }
    let seeds = if holdouts {
        let mut previous: Seeds = serde_json::from_str(include_str!(
            "../tests/fixtures/axis480-peak-verdict-seeds.json"
        ))
        .map_err(|e| e.to_string())?;
        previous
            .search_seeds
            .append(&mut previous.verification_seeds);
        Seeds {
            search_seeds: previous.search_seeds,
            verification_seeds: (0u64..32)
                .map(|i| 0x0301_54e9_886c_1abd + (i << 59))
                .collect(),
        }
    } else {
        // Reproducing two development runs is not an independent holdout review.
        Seeds {
            search_seeds: vec![],
            verification_seeds: vec![71, 99],
        }
    };
    Ok(Review {
        steps: axis_sources::peak_verdict(),
        search_seeds: seeds.search_seeds,
        verification_seeds: seeds.verification_seeds,
        trace_seed: None,
    })
}

fn run() -> Result<(), String> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let usage = "usage: axis_replay [review.json [config.json] | --peak-431 [--holdouts]]";
    let (review, config_path) = match args.as_slice() {
        [] => (None, None),
        [flag] if flag == "--peak-431" => (Some(peak_review(false)?), None),
        [flag, option] if flag == "--peak-431" && option == "--holdouts" => {
            (Some(peak_review(true)?), None)
        }
        [path] | [path, _] if path != "--peak-431" => {
            let data = fs::read(path).map_err(|e| e.to_string())?;
            (
                Some(serde_json::from_slice(&data).map_err(|e| e.to_string())?),
                args.get(1),
            )
        }
        _ => return Err(usage.into()),
    };
    let config: BattleInput = match config_path {
        Some(path) => serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?),
        None => serde_json::from_str(include_str!("axis480-peak-12-extreme-max.json")),
    }
    .map_err(|e| e.to_string())?;
    let root = env::var_os("HSR_AXIS_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| "target/tbg-480".into());
    let index = AbilityIndex::load_with_cache(&root, None).map_err(|e| e.to_string())?;
    let mut loader = GameDataLoader::with_ability_index(root, index.into());
    let result = review_with_loader(&config, &mut loader, review);
    loader.release();
    result
}

fn review_with_loader(
    config: &BattleInput,
    loader: &mut GameDataLoader,
    review: Option<Review>,
) -> Result<(), String> {
    let Some(review) = review else {
        for seed in [71, 99] {
            let (summary, session) = replay_axis(config, loader, &[], seed);
            let decision = session.as_ref().and_then(|s| s.decision());
            let player_view = session.as_ref().and_then(|s| s.player_view());
            println!(
                "{}",
                json!({"summary": summary, "decision": decision, "playerView": player_view})
            );
        }
        return Ok(());
    };
    if review
        .trace_seed
        .is_some_and(|s| !review.verification_seeds.contains(&s))
    {
        return Err("traceSeed must be a verification seed".into());
    }
    for row in verify_axis(
        config,
        loader,
        &review.steps,
        &review.search_seeds,
        &review.verification_seeds,
    )? {
        if review.trace_seed == Some(row.seed) {
            let (again, session) = replay_axis(config, loader, &review.steps, row.seed);
            if again != row {
                return Err(format!("replay mismatch at seed {}", row.seed));
            }
            println!(
                "{}",
                json!({"summary": row, "snapshot": session.as_ref().map(|s| s.snapshot()), "trace": session.as_ref().map(|s| s.trace()), "playerView": session.as_ref().and_then(|s| s.player_view())})
            );
        } else {
            println!("{}", json!({"summary": row}));
        }
    }
    Ok(())
}

#[test]
fn peak_review_keeps_the_frozen_order_and_separates_development_seeds() {
    let baseline = peak_review(false).unwrap();
    let independent = peak_review(true).unwrap();
    assert_eq!(baseline.steps.len(), 431);
    assert_eq!(baseline.steps, independent.steps);
    assert!(baseline
        .steps
        .iter()
        .enumerate()
        .all(|(i, s)| s.anchor.occurrence == i as u64 && s.anchor.source.is_some()));
    assert_eq!(baseline.verification_seeds, [71, 99]);
    assert!(baseline
        .verification_seeds
        .iter()
        .all(|s| independent.search_seeds.contains(s)));
    assert_eq!(independent.search_seeds.len(), 88);
    assert_eq!(independent.verification_seeds.len(), 32);
    let distinct = independent
        .search_seeds
        .iter()
        .chain(&independent.verification_seeds)
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(distinct.len(), 120);
    for (i, &seed) in independent.verification_seeds.iter().enumerate() {
        assert_eq!(seed, 0x0301_54e9_886c_1abd + ((i as u64) << 59));
    }
}

fn main() -> Result<(), String> {
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(run)
        .map_err(|e| e.to_string())?
        .join()
        .map_err(|_| "axis replay panicked".to_string())?
}
