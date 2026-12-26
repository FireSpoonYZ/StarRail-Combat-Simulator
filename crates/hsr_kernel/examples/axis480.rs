//! Inspect the 4.8 setup and first strict boundary without supplying any commands.
use hsr_data::GameDataLoader;
use hsr_kernel::axis::BattleInput;
use serde_json::json;
use std::{env, path::PathBuf};

fn probe() -> Result<(), String> {
    let root = env::var_os("HSR_AXIS_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480"));
    let mut loader = GameDataLoader::new(root);
    let input: BattleInput = serde_json::from_str(include_str!("axis480-peak-12-extreme-max.json"))
        .map_err(|e| e.to_string())?;
    for seed in [71, 99] {
        let result = input.build_with_summary(&mut loader, seed).and_then(|(mut sim, setup)| {
            sim.world.require_natural_rng()?;
            let boundary = sim.advance_strict(input.max_turns)?;
            let players: Vec<_> = sim.world.entities.iter()
                .filter(|e| !e.is_enemy && !e.is_battle_event)
                .map(|e| json!({"id":e.avatar_id, "hp":e.current_hp, "energy":e.energy, "extra":e.extra_special_sp}))
                .collect();
            Ok(json!({
                "setup":setup, "boundary":boundary, "av":sim.world.current_av,
                "players":players, "bp":sim.world.sp.get_summary(), "points":sim.world.elation_points,
                "cursor":sim.world.random_cursor(), "firstDraw":sim.world.random_events().first()
            }))
        });
        println!(
            "{}",
            json!({"stageId":input.stage_id, "seed":seed, "prefix":[], "result":result})
        );
    }
    Ok(())
}

fn main() -> Result<(), String> {
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(probe)
        .map_err(|e| e.to_string())?
        .join()
        .map_err(|_| "axis480 probe panicked".to_string())?
}
