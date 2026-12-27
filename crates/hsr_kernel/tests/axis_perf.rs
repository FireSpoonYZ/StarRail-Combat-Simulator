//! Opt-in wall times for the fixed 4.8.0 axis. Run alone; see docs/axis-performance.md.
#[allow(dead_code)]
#[path = "fixtures/axis_sources.rs"]
mod axis_sources;

use hsr_data::{AbilityIndex, GameDataLoader};
use hsr_kernel::{
    axis::{
        session::{verify_axis, Boundary, Outcome, Session, Step},
        BattleInput,
    },
    diag::DamageDiagRecord,
    stage::modes::NativeOutcome,
    vm::random::{RandomEvent, RandomSource},
};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

fn timed<T>(label: &str, run: impl FnOnce() -> T) -> T {
    let t = Instant::now();
    let result = run();
    let elapsed = t.elapsed();
    println!("{label}={elapsed:?}");
    result
}

fn play(session: &mut Session<'_>, axis: &[Step]) {
    for step in axis {
        assert!(matches!(session.advance(), Boundary::Decision(_)));
        session.submit(step).unwrap();
    }
    assert!(
        matches!(session.advance(), Boundary::Terminal(score) if score.outcome() == NativeOutcome::Win)
    );
}

fn trials(root: &Session<'_>, axis: &[Step], n: usize) {
    let mut fork = Duration::ZERO;
    let mut advance = Duration::ZERO;
    let mut release = Duration::ZERO;
    for _ in 0..32 {
        let t = Instant::now();
        let mut branch = root.fork();
        fork += t.elapsed();
        let t = Instant::now();
        branch.submit(&axis[n]).unwrap();
        let next = branch.advance();
        advance += t.elapsed();
        assert!(matches!(&next, Boundary::Decision(d) if d.anchor == axis[n + 1].anchor));
        let t = Instant::now();
        drop((next, branch));
        release += t.elapsed();
    }
    assert_eq!(root.prefix(), &axis[..n]);
    assert_eq!(root.decision().unwrap().anchor, axis[n].anchor);
    let total = fork + advance + release;
    println!("trials32_at_{n}={total:?} fork={fork:?} submit_advance={advance:?} drop={release:?}");
}

#[test]
#[ignore = "requires fixed 4.8.0 data and a large test stack"]
fn peak_axis_wall_times() {
    let data = std::env::var_os("HSR_AXIS_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480"));
    let config: BattleInput =
        serde_json::from_str(include_str!("../examples/axis480-peak-12-extreme-max.json")).unwrap();
    let axis = axis_sources::peak_verdict();
    // Same v2 holdouts and exclusions as `axis_replay --peak-431 --holdouts`.
    let old: std::collections::BTreeMap<String, Vec<u64>> =
        serde_json::from_str(include_str!("fixtures/axis480-peak-verdict-seeds.json")).unwrap();
    let search: Vec<_> = old.into_values().flatten().collect();
    let seeds: Vec<_> = (0..32u64)
        .map(|i| 0x0301_54e9_886c_1abd + (i << 59))
        .collect();
    assert_eq!((axis.len(), search.len()), (431, 88));

    println!(
        "available_parallelism={:?}",
        std::thread::available_parallelism()
    );
    let index = timed("index", || {
        AbilityIndex::load_with_cache(&data, None).unwrap()
    });
    let mut loader = GameDataLoader::with_ability_index(data, index.into());
    let mut root = timed("first_new", || {
        Session::new(&config, &mut loader, 71).unwrap()
    });
    timed("new_drop32", || {
        for &seed in &seeds {
            drop(Session::new(&config, &mut loader, seed).unwrap());
        }
    });
    let rows = timed("verify32", || {
        verify_axis(&config, &mut loader, &axis, &search, &seeds).unwrap()
    });
    assert!(rows.iter().map(|r| r.seed).eq(seeds.iter().copied()));
    assert_eq!(rows.iter().map(|r| r.consumed).sum::<usize>(), 1491);
    assert_eq!(
        rows.iter()
            .filter(|r| matches!(r.outcome, Outcome::WrongAnchor { .. }))
            .count(),
        31
    );
    assert_eq!(
        rows.iter()
            .filter(|r| matches!(r.outcome, Outcome::Illegal { .. }))
            .count(),
        1
    );

    let mut session = timed("new71", || Session::new(&config, &mut loader, 71).unwrap());
    timed("advance431", || play(&mut session, &axis));
    let trace = timed("trace431", || std::hint::black_box(session.trace()));
    let json = timed("json431", || serde_json::to_vec(&trace).unwrap());
    println!("trace_json_bytes={}", json.len());
    timed("drop_json431", || drop(json));
    assert_eq!(trace.prefix, axis);
    assert_eq!(
        (trace.turns.len(), trace.damage.len(), trace.random.len()),
        (432, 5774, 3709)
    );
    assert!(trace
        .random
        .iter()
        .all(|e| e.source == RandomSource::Natural));
    timed("drop_trace431", || drop(trace));
    timed("drop71", || drop(session));

    // Reach each live root outside the timers. Never replay a prefix inside a trial.
    assert!(matches!(root.advance(), Boundary::Decision(_)));
    trials(&root, &axis, 0);
    for step in &axis[..327] {
        root.submit(step).unwrap();
        assert!(matches!(root.advance(), Boundary::Decision(_)));
    }
    trials(&root, &axis, 327);
    // The ultimate itself deals no hits. The following basic appends 34 to the long log.
    root.submit(&axis[327]).unwrap();
    assert!(matches!(root.advance(), Boundary::Decision(_)));
    trials(&root, &axis, 328);
    // A view, contiguous diagnostics, and a complete export are different workloads.
    timed("plain71", || {
        let mut session = Session::new(&config, &mut loader, 71).unwrap();
        play(&mut session, &axis);
    });
    let mut session = Session::new(&config, &mut loader, 71).unwrap();
    play(&mut session, &axis);
    let trace = timed("trace_slices431", || {
        let trace = session.trace();
        std::hint::black_box((
            &trace.prefix[..],
            &trace.receipts[..],
            &trace.turns[..],
            &trace.damage[..],
            &trace.random[..],
            &trace.target_selections[..],
        ));
        trace
    });
    timed("drop_slices431", || drop(trace));
    drop(session);

    // Consuming iteration moves the old Vec fields or materializes the new views.
    let mut session = Session::new(&config, &mut loader, 71).unwrap();
    play(&mut session, &axis);
    let (damage, random): (Vec<DamageDiagRecord>, Vec<RandomEvent>) =
        timed("trace_owned431", || {
            let trace = std::hint::black_box(session.trace());
            (
                trace.damage.into_iter().collect(),
                trace.random.into_iter().collect(),
            )
        });
    drop(session);
    assert_eq!((damage.len(), random.len()), (5774, 3709));
    assert!(!damage[0].actor.is_empty() && !random[0].candidates.is_empty());
    timed("drop_owned431", || drop((damage, random)));
    drop(root);

    // Prepared API only. The measurements above also compile on the original engine.
    let start = Instant::now();
    let prepared = config.prepare(&mut loader).unwrap();
    let prepare = start.elapsed();
    let first = prepared.verify_axis(&axis, &search, &seeds).unwrap();
    let verified = start.elapsed();
    drop(prepared);
    let total = start.elapsed();
    println!(
        "prepare_verify_drop32={total:?} prepare={prepare:?} verify={:?} drop={:?}",
        verified - prepare,
        total - verified
    );
    assert_eq!(first, rows);

    let start = Instant::now();
    let prepared = config.prepare(&mut loader).unwrap();
    let ready = start.elapsed();
    for &seed in &seeds {
        drop(Session::from_prepared(&prepared, seed).unwrap());
    }
    let restarted = start.elapsed();
    drop(prepared);
    let total = start.elapsed();
    println!(
        "prepare_new_drop32={total:?} prepared_new_drop32={:?}",
        restarted - ready
    );

    let prepared = config.prepare(&mut loader).unwrap();
    assert_eq!(prepared.verify_axis(&axis, &search, &seeds).unwrap(), rows);
    let repeated = timed("prepared_verify32", || {
        prepared.verify_axis(&axis, &search, &seeds).unwrap()
    });
    assert_eq!(repeated, rows);
    // One seed per call forces serial execution and repeats the input checks each time.
    let serial = timed("prepared_verify_32x1", || {
        seeds
            .iter()
            .flat_map(|seed| {
                prepared
                    .verify_axis(&axis, &search, std::slice::from_ref(seed))
                    .unwrap()
            })
            .collect::<Vec<_>>()
    });
    assert_eq!(serial, rows);
    drop(prepared);
    timed("drop_loader", || drop(loader));
}
