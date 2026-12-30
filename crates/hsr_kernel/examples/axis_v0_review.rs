//! Natural-seed review for frozen MoC steps; unlike axis_replay summaries, keep AV per seed.
//! One request per line. No policy, menu selection, RNG overrides, or prefix caches.
use hsr_data::{ExcelTables, GameDataLoader};
use hsr_kernel::{
    axis::{
        session::{Boundary, Session, Step},
        BattleInput, Endgame, PreparedBattle,
    },
    entity::DeathState,
    simulator::strict::{Command, Reject},
    stage::modes::{ModeScore, NativeOutcome, NodeProgress},
    vm::random::RandomSource,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    io::{self, BufRead, Write},
    path::PathBuf,
    thread,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    config: BattleInput,
    axes: Vec<Vec<Step>>,
    seeds: Vec<u64>,
}

fn review(input: &BattleInput, prepared: &PreparedBattle, steps: &[Step], seed: u64) -> Value {
    let mut session = match Session::from_prepared(prepared, seed) {
        Ok(s) => s,
        Err(g) => return json!({"status":"unknown", "at":0, "reason":g.detail}),
    };
    loop {
        let at = session.prefix().len();
        let stop = |status: &str| json!({"status":status,"at":at});
        let gap = |reason: &str| json!({"status":"unknown","at":at,"reason":reason});
        match session.advance() {
            Boundary::Decision(d) => {
                let Some(step) = steps.get(at) else {
                    return stop("exhausted");
                };
                if step.anchor != d.anchor {
                    return stop("wrong_anchor");
                }
                match session.submit(step) {
                    Ok(_) => (),
                    Err(Reject::Gap(_)) => continue,
                    Err(Reject::Illegal(_)) => return stop("illegal"),
                    Err(Reject::WrongAnchor) => return stop("wrong_anchor"),
                }
            }
            Boundary::Terminal(ModeScore::Challenge(score)) => {
                if at < steps.len() {
                    return stop("early");
                }
                let NodeProgress::MemoryOfChaos {
                    wave_turns,
                    avatar_deaths,
                    incapacitated,
                } = score.node.progress
                else {
                    return gap("not MoC");
                };
                let trace = session.trace();
                let snapshot = session.snapshot();
                if wave_turns.is_empty()
                    || score.node.stage_id != input.stage_id
                    || !snapshot.av.is_finite()
                    || snapshot.av < 0.
                    || !trace.controls.is_empty()
                    || trace.pending_random.is_some()
                    || trace.remaining_random_script.is_some()
                    || trace.random.len() as u64 != snapshot.random_cursor
                    || trace
                        .random
                        .iter()
                        .any(|e| e.source != RandomSource::Natural)
                {
                    return gap("inconsistent terminal or non-natural RNG");
                }
                let clean = avatar_deaths.is_empty()
                    && incapacitated.is_empty()
                    && snapshot.avatar_deaths.is_empty()
                    && input.avatars.iter().all(|a| {
                        let name = format!("UID_{}", a.id);
                        snapshot
                            .units
                            .iter()
                            .any(|u| u.entity.name == name && u.death_state == DeathState::Alive)
                    });
                let win = score.node.outcome == NativeOutcome::Win && clean;
                return json!({"status": if win {"win"} else {"loss"}, "at":at,
                             "av":snapshot.av, "turns":wave_turns});
            }
            Boundary::Unknown(g) => return gap(&g.detail),
            Boundary::Truncated => return gap("maxTurns"),
            _ => return gap("unexpected mode or controlled draw"),
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let root = PathBuf::from(std::env::args_os().nth(1).ok_or("missing data root")?);
    let mut loader = GameDataLoader {
        tables: ExcelTables::compact(root),
        ability_index: None,
    };
    let mut out = io::BufWriter::new(io::stdout().lock());
    for line in io::stdin().lock().lines() {
        let req: Request = serde_json::from_str(&line?)?;
        if !matches!(req.config.endgame, Endgame::MemoryOfChaos(_))
            || !req.config.challenge_history.is_empty()
            || req.seeds.is_empty()
            || req.seeds.iter().collect::<HashSet<_>>().len() != req.seeds.len()
            || req.axes.is_empty()
            || req.axes.iter().any(|axis| {
                axis.is_empty()
                    || axis
                        .iter()
                        .any(|s| s.anchor.source.is_none() || s.command == Command::Confirm)
            })
        {
            return Err(
                "expected distinct seeds, single-route MoC and sourced, confirmation-free axes"
                    .into(),
            );
        }
        let prepared = req.config.prepare(&mut loader)?;
        for axis in &req.axes {
            let rows: Vec<_> = req
                .seeds
                .iter()
                .map(|&seed| review(&req.config, &prepared, axis, seed))
                .collect();
            serde_json::to_writer(&mut out, &rows)?;
            writeln!(out)?;
        }
        out.flush()?;
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(run)?
        .join()
        .expect("review worker panicked")
}
