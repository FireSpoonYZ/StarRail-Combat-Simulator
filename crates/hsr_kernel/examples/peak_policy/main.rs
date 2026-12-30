//! Silver Wolf, Peak 30512022. Run from the workspace root; see examples/peak-policy/.
mod policy;
#[cfg(test)]
mod tests;

#[allow(dead_code)]
#[path = "../../tests/fixtures/axis_sources.rs"]
mod axis_sources;

use hsr_data::{AbilityIndex, GameDataLoader};
use hsr_kernel::{
    axis::{
        session::{Boundary, Session, Step},
        BattleInput, PreparedBattle,
    },
    simulator::strict::Reject,
    stage::modes::{ModeScore, NativeOutcome, PeakScore},
};
use policy::{Menu, Network, BOSS};
use serde::{Deserialize, Serialize};
use std::{
    env,
    fs::File,
    io::{BufWriter, Write},
    path::PathBuf,
    sync::Mutex,
    thread,
    time::Instant,
};

type Error = Box<dyn std::error::Error + Send + Sync>;
const CONFIG: &str = include_str!("../axis480-peak-12-extreme-max.json");
const STACK: usize = 32 * 1024 * 1024;

#[derive(Default)]
struct Args {
    policy: String,
    seed: u64,
    count: usize,
    tries: usize,
    jobs: usize,
    temperature: f32,
    samples: Option<String>,
    save: Option<String>,
    teacher: Option<String>,
}

fn parse() -> Result<Args, Error> {
    let mut args = Args {
        seed: 20261228,
        count: 1,
        tries: 1,
        jobs: 6,
        temperature: 0.9,
        ..Args::default()
    };
    let mut iter = env::args().skip(1);
    while let Some(flag) = iter.next() {
        let v = iter
            .next()
            .ok_or_else(|| format!("expected value for {flag}"))?;
        match flag.as_str() {
            "--policy" => args.policy = v,
            "--teacher" => args.teacher = Some(v),
            "--seed" => args.seed = v.parse()?,
            "--count" => args.count = v.parse()?,
            "--tries" => args.tries = v.parse()?,
            "--jobs" => args.jobs = v.parse()?,
            "--temperature" => args.temperature = v.parse()?,
            "--samples" => args.samples = Some(v),
            "--save" => args.save = Some(v),
            _ => return Err(format!("unknown option: {flag}").into()),
        }
    }
    if args.count == 0
        || args.tries == 0
        || args.jobs == 0
        || args.jobs > 16
        || !args.temperature.is_finite()
        || args.temperature <= 0.
    {
        return Err("positive count, tries, temperature and 1..16 jobs required".into());
    }
    args.seed
        .checked_add(args.count as u64 - 1)
        .ok_or("seed range overflow")?;
    if args.save.is_some() && args.count != 1 {
        return Err("--save requires --count 1".into());
    }
    if args.samples.is_some() && args.samples == args.save {
        return Err("--samples and --save must be different files".into());
    }
    if args.teacher.is_some() && !args.policy.is_empty() {
        return Err("choose --teacher or --policy, not both".into());
    }
    if args.policy == "expert" && args.seed != 71 {
        return Err("the 431-step training example requires --seed 71".into());
    }
    if (args.teacher.is_some() || args.policy == "expert") && (args.count != 1 || args.tries != 1) {
        return Err("demonstration collection requires a single run".into());
    }
    if args.policy.is_empty() {
        args.policy = "examples/peak-policy/model.json".into();
    }
    for output in [&args.samples, &args.save].into_iter().flatten() {
        if output == &args.policy || Some(output) == args.teacher.as_ref() {
            return Err("cannot overwrite the policy or teacher with demo output".into());
        }
    }
    Ok(args)
}

enum Policy {
    Expert(Vec<Step>),
    First,
    Uniform,
    Learned(Network),
}

// Model sampling uses the same trial streams on every seed, separate from the battle RNG.
struct Sampler(u64);
impl Sampler {
    fn uniform(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 12) as f64 + 0.5) / (1u64 << 52) as f64
    }

    fn select(&mut self, scores: &[f32], noise: f32) -> usize {
        let mut best = 0;
        let mut max = f64::NEG_INFINITY;
        for (i, &logit) in scores.iter().enumerate() {
            let gumbel = if noise == 0. {
                0.
            } else {
                -(-self.uniform().ln()).ln()
            };
            let value = logit as f64 + noise as f64 * gumbel;
            if value > max {
                best = i;
                max = value;
            }
        }
        best
    }
}

#[derive(Serialize)]
struct Example {
    #[serde(flatten)]
    menu: Menu,
    label: usize,
}

#[derive(Serialize)]
struct ResultRow {
    seed: u64,
    trial: usize,
    status: &'static str,
    av: f64,
    phase: i32,
    remaining: f64,
    inputs: usize,
    choices: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    cycles: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hard: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gap: Option<String>,
}

#[derive(Serialize)]
struct Run {
    row: ResultRow,
    score: Option<PeakScore>,
    steps: Vec<Step>,
    timing: Vec<f64>,
    #[serde(skip)]
    samples: Vec<Example>,
}

impl Run {
    fn better_than(&self, other: &Self) -> bool {
        let rank = |r: &ResultRow| (r.status == "win", r.hard == Some(true), r.phase);
        let (a, b) = (&self.row, &other.row);
        rank(a) > rank(b)
            || (rank(a) == rank(b)
                && if a.status == "win" {
                    (a.cycles, a.av, a.inputs) < (b.cycles, b.av, b.inputs)
                } else {
                    a.remaining < b.remaining
                })
    }
}

fn play(
    prepared: &PreparedBattle,
    policy: &Policy,
    args: &Args,
    seed: u64,
    trial: usize,
) -> Result<Run, Error> {
    let mut s = Session::from_prepared(prepared, seed).map_err(|g| g.detail)?;
    let mut rng = Sampler(0x91ab_e417_1563_89cd_u64.wrapping_mul(trial as u64 + 1));
    let mut samples = Vec::new();
    let mut timing = Vec::new();
    let mut choices = 0;
    if matches!(policy, Policy::Uniform) {
        // Avoid testing the exact same random opening for every baseline battle.
        rng.0 = rng
            .0
            .wrapping_add(seed.wrapping_mul(0xd134_2543_de82_ef95))
            .max(1);
    }
    let (status, score, gap) = loop {
        let d = match s.advance() {
            Boundary::Decision(_) if s.prefix().len() >= 768 => break ("truncated", None, None),
            Boundary::Decision(d) => d,
            Boundary::Terminal(ModeScore::Peak(score)) => {
                let won = score.outcome == NativeOutcome::Win;
                break (if won { "win" } else { "loss" }, Some(score), None);
            }
            Boundary::Unknown(g) => break ("unknown", None, Some(g.detail)),
            Boundary::Truncated => break ("truncated", None, None),
            _ => return Err("unexpected control or wrong mode".into()),
        };
        let v = s.player_view().ok_or("missing player view")?;
        if v.legal.is_empty() {
            return Err("empty decision menu".into());
        }
        if args.save.is_some() {
            timing.push(v.av);
        }
        let need_features = args.samples.is_some() || matches!(policy, Policy::Learned(_));
        let menu = (v.legal.len() > 1 && need_features).then(|| Menu::from(&v));
        let label = if let Policy::Expert(axis) = policy {
            let step = axis.get(v.prefix.len()).ok_or("extra expert decision")?;
            if step.anchor != d.anchor {
                return Err("training axis anchor mismatch".into());
            }
            v.legal
                .iter()
                .position(|c| *c == step.command)
                .ok_or("illegal training action")?
        } else if v.legal.len() == 1 {
            0
        } else {
            match policy {
                Policy::Learned(net) => {
                    let noise = if trial == 0 { 0. } else { args.temperature };
                    rng.select(&net.scores(menu.as_ref().unwrap()), noise)
                }
                Policy::Uniform => (rng.uniform() * v.legal.len() as f64) as usize,
                Policy::First => 0,
                Policy::Expert(_) => unreachable!(),
            }
        };
        if v.legal.len() > 1 {
            choices += 1;
            if args.samples.is_some() {
                samples.push(Example {
                    menu: menu.unwrap(),
                    label,
                });
            }
        }
        let step = Step {
            anchor: d.anchor,
            command: v.legal[label].clone(),
        };
        match s.submit(&step) {
            Ok(_) | Err(Reject::Gap(_)) => (),
            Err(e) => return Err(format!("rejected legal action: {e:?}").into()),
        }
    };
    if let Policy::Expert(axis) = policy {
        if s.prefix() != axis || status != "win" {
            return Err("training axis failed".into());
        }
    }
    let snap = s.snapshot();
    let (phase, remaining) = snap
        .units
        .iter()
        .find(|u| u.entity.name == BOSS)
        .map_or((1, 1.), |u| {
            (u.entity.monster_phase, u.entity.current_hp / u.max_hp)
        });
    let row = ResultRow {
        seed,
        trial,
        status,
        av: snap.av,
        phase,
        remaining,
        choices,
        inputs: s.prefix().len(),
        cycles: score.as_ref().map(|s| s.cycles),
        hard: score.as_ref().and_then(|s| s.hard_target),
        gap,
    };
    let steps = if args.save.is_some() {
        s.prefix().to_vec()
    } else {
        Vec::new()
    };
    Ok(Run {
        row,
        steps,
        timing,
        samples,
        score,
    })
}

fn read_steps(path: &str) -> Result<Vec<Step>, Error> {
    #[derive(Deserialize)]
    struct Recording {
        steps: Vec<Step>,
    }
    Ok(serde_json::from_slice::<Recording>(&std::fs::read(path)?)?.steps)
}

fn run() -> Result<(), Error> {
    if matches!(env::args().nth(1).as_deref(), Some("-h" | "--help")) {
        println!(
            "peak_policy [--policy WEIGHTS.json|first|random|expert | --teacher RECORDING.json]
  [--seed N] [--count N] [--tries N] [--temperature T] [--jobs N]
  [--save RUN.json] [--samples TRAIN.jsonl]
Defaults: examples/peak-policy/model.json, seed 20261228, one greedy battle.
More tries sample extra trajectories on the same seed. See examples/peak-policy/README.md."
        );
        return Ok(());
    }
    let args = parse()?;
    let policy = if let Some(path) = &args.teacher {
        Policy::Expert(read_steps(path)?)
    } else {
        match args.policy.as_str() {
            "expert" => Policy::Expert(axis_sources::peak_verdict()),
            "first" => Policy::First,
            "random" => Policy::Uniform,
            path => Policy::Learned(Network::load(path)?),
        }
    };
    let root = env::var_os("HSR_AXIS_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| "target/tbg-480".into());
    let index = AbilityIndex::load_with_cache(&root, None)?;
    let mut loader = GameDataLoader::with_ability_index(root, index.into());
    let cfg: BattleInput = serde_json::from_str(CONFIG)?;
    let prepared = cfg.prepare(&mut loader)?;
    loader.release();
    let out = Mutex::new(
        args.samples
            .as_ref()
            .map(File::create)
            .transpose()?
            .map(BufWriter::new),
    );
    let start = Instant::now();
    let workers = args.jobs.min(args.count);
    let work = |prepared: PreparedBattle, worker: usize| -> Result<(), Error> {
        for i in (worker..args.count).step_by(workers) {
            let mut best: Option<Run> = None;
            let mut rows = Vec::new();
            for trial in 0..args.tries {
                let rollout = play(&prepared, &policy, &args, args.seed + i as u64, trial)?;
                rows.push(serde_json::to_string(&rollout.row)?);
                if best.as_ref().is_none_or(|b| rollout.better_than(b)) {
                    best = Some(rollout);
                }
            }
            let best = best.unwrap();
            if let Some(path) = &args.save {
                let mut file = BufWriter::new(File::create(path)?);
                serde_json::to_writer(&mut file, &best)?;
                file.flush()?;
            }
            if best.row.status == "win" {
                if let Some(w) = out.lock().unwrap().as_mut() {
                    serde_json::to_writer(&mut *w, &(&best.row, &best.samples))?;
                    writeln!(w)?;
                }
            }
            println!("{}", rows.join("\n"));
        }
        Ok(())
    };
    thread::scope(|scope| -> Result<(), Error> {
        let mut handles = Vec::new();
        for worker in 0..workers {
            let p = prepared.clone();
            let work = &work;
            handles.push(
                thread::Builder::new()
                    .stack_size(STACK)
                    .spawn_scoped(scope, move || work(p, worker))?,
            );
        }
        for h in handles {
            h.join().map_err(|_| "worker panicked")??;
        }
        Ok(())
    })?;
    if let Some(w) = out.into_inner().unwrap().as_mut() {
        w.flush()?;
    }
    eprintln!(
        "{} seeds × {} tries, {:.2}s after setup",
        args.count,
        args.tries,
        start.elapsed().as_secs_f64()
    );
    Ok(())
}

fn main() -> Result<(), Error> {
    thread::Builder::new()
        .stack_size(STACK)
        .spawn(run)?
        .join()
        .map_err(|_| "worker panicked")?
}
