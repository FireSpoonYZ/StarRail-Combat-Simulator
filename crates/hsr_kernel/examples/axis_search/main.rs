//! JSON-lines host for fixed prefixes. The host enumerates draws, never player inputs.
use hsr_data::{ExcelTables, GameDataLoader};
use hsr_kernel::{
    axis::{
        coverage::{enable_all_pauses, validate_candidates},
        session::{Boundary, EntryControls, Session, Step},
        BattleInput, Endgame, PreparedBattle,
    },
    entity::DeathState,
    simulator::strict::{Command, Decision},
    stage::modes::{ModeScore, NativeOutcome, NodeProgress},
    vm::random::{RandomCandidate, RandomId, RandomPoint, RandomSource},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    io::{self, BufRead, Write},
    path::PathBuf,
    thread,
    time::Instant,
};

#[derive(Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Button {
    step: Step,
    binding: Option<Command>,
}

impl Button {
    fn matches(&self, d: &Decision) -> bool {
        self.step.anchor == d.anchor
            && d.legal.contains(&self.step.command)
            && self.binding == d.confirmation
    }
}

#[derive(Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Focus {
    after: usize,
    id: RandomId,
    value: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Probe {
    buttons: Vec<Button>,
    cap: usize,
    focus: Vec<Focus>,
    detail: bool,
    cold: bool,
}

#[derive(Deserialize)]
enum Request {
    Load(Box<BattleInput>),
    Probe(Probe),
}

#[derive(Clone, Serialize)]
struct Point {
    after: usize,
    id: RandomId,
    candidates: Vec<RandomCandidate>,
}

#[derive(Default, Clone, Serialize)]
struct Row {
    w: f64,
    at: usize,
    trail: Vec<(usize, usize)>,
    status: &'static str,
    view: Option<usize>,
    av: Option<f64>,
    turns: Vec<u32>,
    detail: Option<String>,
}

#[derive(Default, Serialize)]
struct Stats {
    chances: usize,
    submitted: usize,
    resumed: usize,
    replayed: usize,
    seconds: f64,
}

#[derive(Clone, Serialize)]
struct Window {
    min_av: f64,
    max_av: f64,
}

#[derive(Default, Serialize)]
struct Frame {
    points: Vec<Point>,
    rows: Vec<Row>,
    views: Vec<Value>,
    menus: Vec<Vec<Button>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    windows: Option<Vec<Option<Window>>>,
    stats: Stats,
}

// Budget/truncation is never part of a reusable frontier. Keep the actual worlds,
// including concealed state, separate even if all their PlayerViews coincide.
const MAX_CACHED_WORLDS: usize = 96;
struct Frontier<'cfg> {
    buttons: Vec<Button>,
    focus: Vec<Focus>,
    points: Vec<Point>,
    rows: Vec<Row>,
    worlds: Vec<Session<'cfg>>,
}

struct Query<'cfg, 'req> {
    req: &'req Probe,
    config: &'cfg BattleInput,
    frame: Frame,
    keep: Option<Vec<Session<'cfg>>>,
}

impl<'cfg> Query<'cfg, '_> {
    fn stop(&mut self, mut row: Row, status: &'static str, detail: impl Into<String>) {
        if status == "budget" {
            self.keep = None;
        }
        row.status = status;
        row.detail = Some(detail.into());
        self.frame.rows.push(row);
    }

    fn menu(&mut self, s: Session<'cfg>, d: Decision, mut row: Row) {
        let Some(mut player) = s.player_view() else {
            return self.stop(row, "unknown", "missing player view");
        };
        player.prefix.clear();
        let view = json!(player);
        let index = self
            .frame
            .views
            .iter()
            .enumerate()
            .position(|(i, v)| self.frame.menus[i][0].step.anchor == d.anchor && *v == view)
            .unwrap_or_else(|| {
                self.frame.menus.push(
                    d.legal
                        .into_iter()
                        .map(|command| Button {
                            step: Step {
                                anchor: d.anchor.clone(),
                                command,
                            },
                            binding: d.confirmation.clone(),
                        })
                        .collect(),
                );
                self.frame.views.push(view);
                self.frame.views.len() - 1
            });
        row.status = "menu";
        row.view = Some(index);
        self.frame.rows.push(row);
        if let Some(worlds) = &mut self.keep {
            if worlds.len() < MAX_CACHED_WORLDS {
                worlds.push(s);
            } else {
                self.keep = None;
            }
        }
    }

    fn terminal(&mut self, s: &Session<'cfg>, score: ModeScore, mut row: Row) {
        let snapshot = s.snapshot();
        if snapshot.random_cursor != row.trail.len() as u64
            || snapshot.pending_random.is_some()
            || !snapshot.av.is_finite()
            || snapshot.av < 0.0
        {
            return self.stop(row, "unknown", "inconsistent terminal cursor or clock");
        }
        let won = score.outcome() == NativeOutcome::Win;
        let (stage, clean) = match score {
            ModeScore::Challenge(c) => {
                let NodeProgress::MemoryOfChaos {
                    wave_turns,
                    avatar_deaths,
                    incapacitated,
                } = c.node.progress
                else {
                    return self.stop(row, "unknown", "no native cycle count");
                };
                row.turns = wave_turns;
                (
                    c.node.stage_id,
                    avatar_deaths.is_empty() && incapacitated.is_empty(),
                )
            }
            ModeScore::Peak(p) => {
                row.turns.push(p.cycles);
                (p.stage_id, p.avatar_deaths.is_empty())
            }
        };
        if stage != self.config.stage_id || row.turns.is_empty() {
            return self.stop(row, "unknown", "missing native stage or cycles");
        }
        let alive = snapshot.avatar_deaths.is_empty()
            && self.config.avatars.iter().all(|a| {
                let name = format!("UID_{}", a.id);
                snapshot
                    .units
                    .iter()
                    .any(|u| u.entity.name == name && u.death_state == DeathState::Alive)
            });
        row.status = if row.at < self.req.buttons.len() {
            "early"
        } else if won && clean && alive {
            "win"
        } else {
            "loss"
        };
        row.av = Some(snapshot.av);
        self.frame.rows.push(row);
    }

    fn split(&mut self, s: Session<'cfg>, pt: RandomPoint, row: Row) {
        if pt.cursor != row.trail.len() as u64
            || row.trail.iter().any(|&(i, _)| {
                let prev = &self.frame.points[i];
                prev.after == row.at && prev.id == pt.id
            })
        {
            return self.stop(row, "unknown", "inconsistent random identity or cursor");
        }
        if let Some(e) = validate_candidates(&pt.id, &pt.candidates, None) {
            return self.stop(row, "unknown", e);
        }
        if self.frame.stats.chances >= self.req.cap {
            return self.stop(row, "budget", "split cap");
        }
        // Bound recursion on pathological configurations even with a large split budget.
        if row.trail.len() >= 256 {
            return self.stop(row, "budget", "draw depth limit");
        }
        self.frame.stats.chances += 1;
        let idx = self
            .frame
            .points
            .iter()
            .position(|p| p.after == row.at && p.id == pt.id && p.candidates == pt.candidates)
            .unwrap_or_else(|| {
                self.frame.points.push(Point {
                    after: row.at,
                    id: pt.id.clone(),
                    candidates: pt.candidates.clone(),
                });
                self.frame.points.len() - 1
            });
        let mut choices: Vec<_> = pt
            .candidates
            .iter()
            .enumerate()
            .filter(|(_, c)| c.probability > 0.)
            .collect();
        let sum: f64 = choices.iter().map(|(_, c)| c.probability).sum();
        choices.sort_by(|(_, a), (_, b)| b.probability.total_cmp(&a.probability));
        let mut choices = choices.into_iter().peekable();
        let mut parent = Some(s);
        while let Some((j, c)) = choices.next() {
            let mut child = row.clone();
            child.w *= c.probability / sum;
            child.trail.push((idx, j));
            if self
                .req
                .focus
                .iter()
                .any(|f| f.after == row.at && f.id == pt.id && f.value != c.value)
            {
                self.stop(child, "off_focus", "not explored under focus");
                continue;
            }
            let mut world = if choices.peek().is_none() {
                parent.take().unwrap()
            } else {
                parent.as_ref().unwrap().fork()
            };
            if let Err(e) = world.resolve_random(&pt.id, Some(&c.value)) {
                self.stop(child, "unknown", format!("resolve_random: {e:?}"));
                continue;
            }
            let trace = world.trace();
            if trace.random.len() != child.trail.len()
                || !trace.random.last().is_some_and(|ev| {
                    ev.cursor == pt.cursor
                        && ev.id == pt.id
                        && ev.selected == j
                        && ev.candidates == pt.candidates
                        && ev.source == RandomSource::Forced
                        && ev.continuous.is_none()
                })
            {
                self.stop(child, "unknown", "missing forced draw receipt");
                continue;
            }
            drop(trace);
            self.walk(world, child);
        }
    }

    fn walk(&mut self, mut s: Session<'cfg>, mut row: Row) {
        loop {
            let boundary = s.advance();
            if s.trace().random.len() != row.trail.len() || s.prefix().len() != row.at {
                return self.stop(row, "unknown", "unaccounted draw or input");
            }
            let d = match boundary {
                Boundary::Chance(pt) => return self.split(s, pt, row),
                Boundary::Terminal(score) => return self.terminal(&s, score, row),
                Boundary::Unknown(g) => {
                    return self.stop(row, "unknown", format!("{}: {}", g.source, g.detail))
                }
                Boundary::Truncated => return self.stop(row, "unknown", "native maxTurns reached"),
                Boundary::Decision(d) => d,
            };
            if d.anchor.source.is_none() || d.legal.is_empty() {
                return self.stop(row, "unknown", "incomplete decision");
            }
            let Some(button) = self.req.buttons.get(row.at) else {
                return self.menu(s, d, row);
            };
            if !button.matches(&d) {
                return self.stop(row, "illegal", "anchor, command or confirmation mismatch");
            }
            let av = self
                .frame
                .windows
                .as_ref()
                .and_then(|_| s.player_view())
                .map(|v| v.av);
            let receipt = match s.submit(&button.step) {
                Ok(receipt) => receipt,
                Err(e) => return self.stop(row, "unknown", format!("submit: {e:?}")),
            };
            if let (Some(windows), Some(t)) = (&mut self.frame.windows, av) {
                let w = windows[row.at].get_or_insert(Window {
                    min_av: t,
                    max_av: t,
                });
                w.min_av = w.min_av.min(t);
                w.max_av = w.max_av.max(t);
            }
            row.at += 1;
            self.frame.stats.submitted += 1;
            if receipt.command != button.step.command || receipt.confirmation != button.binding {
                return self.stop(row, "unknown", "submit receipt mismatch");
            }
        }
    }

    fn start(&mut self, prepared: &PreparedBattle<'cfg>) {
        self.frame.stats.replayed = 1;
        let row = Row {
            w: 1.,
            ..Row::default()
        };
        // Session requires a seed; no natural draw is accepted, including entry effects.
        match Session::from_prepared_before_entry(prepared, 0, EntryControls::default()) {
            Err(g) => self.stop(row, "unknown", g.detail),
            Ok(mut s) => match enable_all_pauses(&mut s) {
                Err(e) => self.stop(row, "unknown", format!("enable_all_pauses: {e:?}")),
                Ok(()) => self.walk(s, row),
            },
        }
    }

    fn resume(&mut self, prefix: &Frontier<'cfg>) {
        self.frame.points.clone_from(&prefix.points);
        let mut worlds = prefix.worlds.iter();
        for mut row in prefix.rows.iter().cloned() {
            if row.status == "menu" {
                self.frame.stats.resumed += 1;
                row.view = None;
                self.walk(worlds.next().unwrap().fork(), row);
            } else {
                if matches!(row.status, "win" | "loss") {
                    row.status = "early";
                }
                self.frame.rows.push(row);
            }
        }
    }
}

fn probe<'cfg>(
    config: &'cfg BattleInput,
    prepared: &PreparedBattle<'cfg>,
    cache: &mut VecDeque<Frontier<'cfg>>,
    req: Probe,
) -> Frame {
    let start = Instant::now();
    let mut q = Query {
        req: &req,
        config,
        frame: Frame {
            windows: (req.cold && req.detail).then(|| vec![None; req.buttons.len()]),
            ..Frame::default()
        },
        keep: (!req.cold).then(Vec::new),
    };
    let prefix = cache
        .iter()
        .rev()
        .filter(|c| {
            !req.cold
                && c.buttons.len() < req.buttons.len()
                && req.buttons.starts_with(&c.buttons)
                && req.focus == c.focus
        })
        .max_by_key(|c| c.buttons.len());
    if let Some(c) = prefix {
        q.resume(c);
    } else {
        q.start(prepared);
    }
    let Query {
        mut frame, keep, ..
    } = q;
    if let Some(worlds) = keep.filter(|worlds| !worlds.is_empty()) {
        let mut total = worlds.len() + cache.iter().map(|c| c.worlds.len()).sum::<usize>();
        while total > MAX_CACHED_WORLDS {
            total -= cache.pop_front().unwrap().worlds.len();
        }
        cache.push_back(Frontier {
            buttons: req.buttons,
            focus: req.focus,
            rows: frame.rows.clone(),
            points: frame.points.clone(),
            worlds,
        });
    }
    frame.stats.seconds = start.elapsed().as_secs_f64();
    frame
}

fn send(out: &mut impl Write, value: &impl Serialize) -> io::Result<()> {
    serde_json::to_writer(&mut *out, value)?;
    writeln!(out)?;
    out.flush()
}

fn run() -> io::Result<()> {
    let root = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| "target/tbg-480".into());
    // BattleInput::prepare loads a missing index read-only (no shared cache writes).
    let mut loader = GameDataLoader {
        tables: ExcelTables::compact(root),
        ability_index: None,
    };
    let mut input = io::stdin().lock().lines();
    let mut out = io::BufWriter::new(io::stdout().lock());
    let mut next = None;
    loop {
        let config = match next.take() {
            Some(c) => c,
            None => {
                let Some(line) = input.next() else {
                    return Ok(());
                };
                match serde_json::from_str::<Request>(&line?) {
                    Ok(Request::Load(c)) => c,
                    Ok(_) => {
                        send(&mut out, &json!({"error":"load a BattleInput first"}))?;
                        continue;
                    }
                    Err(e) => {
                        send(&mut out, &json!({"error": e.to_string()}))?;
                        continue;
                    }
                }
            }
        };
        if !config.challenge_history.is_empty() {
            send(&mut out, &json!({"error": "single-route search does not accept challengeHistory"}))?;
            continue;
        }
        if matches!(config.endgame, Endgame::ApocalypticShadow(_)) {
            send(
                &mut out,
                &json!({"error":"APOCALYPTIC_SHADOW has no native cycle target"}),
            )?;
            continue;
        }
        let prepared = match config.prepare(&mut loader) {
            Ok(p) => p,
            Err(e) => {
                send(&mut out, &json!({"error": e}))?;
                continue;
            }
        };
        send(&mut out, &json!({"ok":true}))?;
        let mut cache = VecDeque::new();
        loop {
            let Some(line) = input.next() else {
                return Ok(());
            };
            match serde_json::from_str::<Request>(&line?) {
                Ok(Request::Load(c)) => {
                    next = Some(c);
                    break;
                }
                Ok(Request::Probe(req)) => {
                    send(&mut out, &probe(&config, &prepared, &mut cache, req))?
                }
                Err(e) => send(&mut out, &json!({"error": e.to_string()}))?,
            }
        }
    }
}

fn main() -> io::Result<()> {
    thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(run)?
        .join()
        .unwrap()
}
