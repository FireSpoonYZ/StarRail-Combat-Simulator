//! Opt in with the fixed 4.8.0 tables; run this test alone for process-private byte counts.

mod common;

#[allow(dead_code)]
#[path = "fixtures/axis_sources.rs"]
mod axis_sources;

use common::private_bytes;
use hsr_data::{AbilityIndex, GameDataLoader};
use hsr_kernel::axis::pool::{PoolError, WorldPool};
use hsr_kernel::axis::session::{Boundary, Session};
use hsr_kernel::axis::BattleInput;
use hsr_kernel::simulator::strict::Reject;
use hsr_kernel::vm::random::{RandomKind, RandomPoint, RandomSource};
use std::{collections::HashSet, path::PathBuf, time::Instant};

fn fixture() -> (GameDataLoader, BattleInput) {
    let data = std::env::var_os("HSR_AXIS_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480"));
    let index = AbilityIndex::load_with_cache(&data, None).unwrap();
    let loader = GameDataLoader::with_ability_index(data, index.into());
    let input: BattleInput =
        serde_json::from_str(include_str!("../examples/axis480-peak-12-extreme-max.json")).unwrap();
    (loader, input)
}

#[test]
#[ignore = "requires fixed 4.8.0 tables and a large Rust stack"]
fn shared_checkpoints_and_distinct_live_forks() {
    let (mut loader, input) = fixture();
    let mut root = Session::new(&input, &mut loader, 71).unwrap();
    let mut paused = root.fork();
    paused.pause_bounces(true).unwrap();
    let Boundary::Chance(first) = paused.advance() else {
        panic!("expected a live bounce")
    };
    assert_eq!(first.id.kind, RandomKind::Bounce);
    assert_eq!(first.id.occurrence, 0);
    shared_handles(&paused);
    distinct_bounces(&paused, &first);
    assert_eq!(paused.advance(), Boundary::Chance(first));

    let steps = axis_sources::peak_timeout();
    assert!(matches!(root.advance(), Boundary::Decision(_)));
    assert_eq!(WorldPool::new(0).insert(&root), Err(PoolError::Full));
    let mut pool = WorldPool::new(2);
    let id = pool.insert(&root).unwrap();
    let peer = pool.fork(id).unwrap();
    let mut other = WorldPool::new(1);
    let foreign = other.insert(&root).unwrap();
    assert_eq!(pool.release(foreign), Err(PoolError::InvalidWorld(foreign)));
    let mut wrong = steps[0].clone();
    wrong.anchor.occurrence += 1;
    let rows = pool.advance_batch([
        (id, Some(&wrong)),
        (foreign, None),
        (peer, Some(&steps[0])),
        (id, Some(&steps[0])),
        (peer, Some(&steps[1])),
    ]);
    assert_eq!(rows[0], Err(PoolError::Rejected(Reject::WrongAnchor)));
    assert_eq!(rows[1], Err(PoolError::InvalidWorld(foreign)));
    assert_eq!(rows[2], rows[3]);
    assert!(matches!(&rows[4], Ok(Boundary::Decision(d)) if d.anchor == steps[2].anchor));
    assert_eq!(pool.get(peer).unwrap().prefix(), &steps[..2]);
    assert_eq!(pool.get(id).unwrap().prefix(), &steps[..1]);
    assert!(root.prefix().is_empty());
}

fn shared_handles(paused: &Session<'_>) {
    let mut pool = WorldPool::new(100_000);
    let root = pool.insert(paused).unwrap();
    let before = private_bytes();
    let t = Instant::now();
    let mut ids = Vec::with_capacity(pool.capacity());
    ids.push(root);
    for _ in 1..pool.capacity() {
        ids.push(pool.fork(root).unwrap());
    }
    let fork = t.elapsed();
    let held = private_bytes();
    assert_eq!(pool.len(), 100_000);
    assert_eq!(pool.fork(root), Err(PoolError::Full));
    assert!(ids
        .iter()
        .all(|&id| std::ptr::eq(pool.get(root).unwrap(), pool.get(id).unwrap())));
    let t = Instant::now();
    for id in ids {
        pool.release(id).unwrap();
    }
    let release = t.elapsed();
    assert!(pool.is_empty());
    assert_eq!(pool.release(root), Err(PoolError::InvalidWorld(root)));
    let replacement = pool.insert(paused).unwrap();
    assert_ne!(replacement, root);
    assert!(
        matches!(pool.advance_batch([(root, None)]).as_slice(), [Err(PoolError::InvalidWorld(id))] if *id == root)
    );
    drop(pool);
    println!("shared=100000 fork_99999={fork:?} release_100000={release:?} before={before:?} held={held:?}");
}

fn distinct_bounces(paused: &Session<'_>, first: &RandomPoint) {
    // Explore the real three-way choices for four shots and retain all 3^4 histories at shot 5.
    let mut pool = WorldPool::new(82);
    let root = pool.insert(paused).unwrap();
    let before = private_bytes();
    let t = Instant::now();
    let ids: Vec<_> = (0..81).map(|_| pool.fork(root).unwrap()).collect();
    let mut points = vec![first.clone(); ids.len()];
    let mut stride = 1;
    for shot in 1..=4 {
        for (path, (&id, point)) in ids.iter().zip(&points).enumerate() {
            assert_eq!(point.candidates.len(), 3);
            let choice = &point.candidates[(path / stride) % 3].value;
            assert!(pool
                .get_mut(id)
                .unwrap()
                .resolve_random(&point.id, Some(choice))
                .unwrap()
                .is_none());
        }
        let rows = pool.advance_batch(ids.iter().map(|&id| (id, None)));
        assert_eq!(rows.len(), ids.len());
        for (point, row) in points.iter_mut().zip(rows) {
            let Ok(Boundary::Chance(next)) = row else {
                panic!("expected another bounce")
            };
            assert_eq!(next.id.kind, RandomKind::Bounce);
            assert_eq!(next.id.occurrence, shot);
            *point = next;
        }
        stride *= 3;
    }
    drop(points);
    let advance = t.elapsed();
    let held = private_bytes();
    let histories: HashSet<Vec<_>> = ids
        .iter()
        .map(|&id| {
            let world = pool.get(id).unwrap();
            assert_eq!(world.snapshot().random_cursor, first.cursor + 4);
            world
                .trace()
                .random
                .iter()
                .skip(first.cursor as usize)
                .map(|e| e.selected)
                .collect()
        })
        .collect();
    assert_eq!(histories.len(), 81);
    assert_eq!(pool.len(), 82);
    assert_eq!(
        pool.get(root).unwrap().snapshot().random_cursor,
        first.cursor
    );
    let t = Instant::now();
    for id in ids {
        pool.release(id).unwrap();
    }
    let release = t.elapsed();
    assert_eq!(pool.len(), 1);
    println!("distinct=81 shots=4 fork_and_advance={advance:?} release={release:?} before={before:?} held={held:?}");
}

#[test]
#[ignore = "run alone with fixed 4.8.0 tables and a large stack"]
fn live_root_after_loader_release() {
    let (mut loader, input) = fixture();
    let mut session = Session::new(&input, &mut loader, 71).unwrap();
    session.pause_bounces(true).unwrap();
    let Boundary::Chance(first) = session.advance() else {
        panic!("expected a live bounce")
    };
    let mut pool = WorldPool::new(1);
    let root = pool.insert(&session).unwrap();
    drop(session);
    let resume = |mut branch: Session<'_>| {
        branch.pause_bounces(false).unwrap();
        assert_eq!(branch.resolve_random(&first.id, None).unwrap(), None);
        assert!(matches!(branch.advance(), Boundary::Decision(_)));
        serde_json::to_vec(&(branch.snapshot(), branch.trace())).unwrap()
    };
    let reference = resume(pool.get(root).unwrap().fork()).into_boxed_slice();
    let loaded = common::process_bytes();
    let t = Instant::now();
    loader.release();
    let release = t.elapsed();
    let unloaded = common::process_and_peak_bytes();
    assert!(reference.as_ref() == resume(pool.get(root).unwrap().fork()));
    assert_eq!(
        pool.get_mut(root).unwrap().advance(),
        Boundary::Chance(first)
    );
    println!(
        "loaded_private_ws={loaded:?} loader_release={release:?} unloaded_private_ws={:?} \
         peak_paged_ws={:?} reference_bytes={}",
        unloaded.map(|m| m.0),
        unloaded.map(|m| m.1),
        reference.len()
    );
}

#[test]
#[ignore = "run alone with fixed 4.8.0 tables and a large stack"]
fn retained_243_bounce_histories() {
    assert_eq!(retained_histories(0, 5, RandomKind::Bounce), 243);
}

#[test]
#[ignore = "run alone with fixed 4.8.0 tables, a large stack and room for 2,187 live worlds"]
fn retained_2187_bounce_histories() {
    assert_eq!(retained_histories(0, 7, RandomKind::Bounce), 2187);
}

#[test]
#[ignore = "run alone with fixed 4.8.0 tables and a large stack"]
fn retained_27_item_histories_after_step_328() {
    assert_eq!(retained_histories(328, 3, RandomKind::RandomConfig), 27);
}

fn retained_histories(prefix: usize, draws: usize, kind: RandomKind) -> usize {
    let (mut loader, input) = fixture();
    let mut session = Session::new(&input, &mut loader, 71).unwrap();
    let axis = axis_sources::peak_verdict();
    let manual = kind == RandomKind::RandomConfig;
    if manual {
        assert!(matches!(session.advance(), Boundary::Decision(_)));
        for step in &axis[..prefix] {
            session.submit(step).unwrap();
            assert!(matches!(session.advance(), Boundary::Decision(_)));
        }
        session.pause_random_configs(true).unwrap();
    } else {
        session.pause_bounces(true).unwrap();
        assert!(matches!(session.advance(), Boundary::Chance(p) if p.id.occurrence == 0));
    }
    let cursor = session.snapshot().random_cursor;
    // A guard against unbounded fan-out, not a source of candidates or a requested leaf count.
    let mut pool = WorldPool::new(4096);
    let root = pool.insert(&session).unwrap();
    drop(session);
    let before = common::process_bytes();
    let t = Instant::now();
    let mut leaves = vec![pool.fork(root).unwrap()];
    for i in 0..draws {
        let mut next = Vec::new();
        for parent in leaves {
            let branch = pool.get_mut(parent).unwrap();
            if manual {
                assert!(!branch.submit(&axis[prefix + i]).unwrap().completed);
            }
            let Boundary::Chance(point) = branch.advance() else {
                panic!("missing draw")
            };
            assert_eq!((point.id.kind, point.cursor), (kind, cursor + i as u64));
            for (j, choice) in point.candidates.iter().enumerate() {
                // Reuse the parent only for the last candidate, after forking all siblings.
                let id = if j + 1 == point.candidates.len() {
                    parent
                } else {
                    pool.fork(parent).unwrap()
                };
                let child = pool.get_mut(id).unwrap();
                let receipt = child
                    .resolve_random(&point.id, Some(&choice.value))
                    .unwrap();
                if manual {
                    assert!(receipt.unwrap().completed);
                    assert!(
                        matches!(child.advance(), Boundary::Decision(d) if d.anchor == axis[prefix + i + 1].anchor)
                    );
                } else {
                    assert!(receipt.is_none());
                    if i + 1 == draws {
                        assert!(
                            matches!(child.advance(), Boundary::Chance(p) if p.id.kind == kind && p.id.occurrence == draws as u64)
                        );
                    }
                }
                next.push(id);
            }
        }
        leaves = next;
    }
    let advance = t.elapsed();
    // Measure only live worlds and their handles, before creating any diagnostic traces.
    let held = common::process_bytes();
    let t = Instant::now();
    let distinct = leaves.len();
    let mut paths = HashSet::new();
    let mut addresses = HashSet::new();
    for &id in &leaves {
        let world = pool.get(id).unwrap();
        assert!(addresses.insert(std::ptr::from_ref(world)));
        let trace = world.trace();
        assert_eq!(trace.random.len(), cursor as usize + draws);
        let path: Vec<_> = trace
            .random
            .iter()
            .skip(cursor as usize)
            .map(|event| {
                assert_eq!(event.source, RandomSource::Forced);
                event.selected
            })
            .collect();
        assert!(paths.insert(path));
        std::hint::black_box(&trace);
    }
    assert_eq!(paths.len(), distinct);
    drop((paths, addresses));
    let trace_check = t.elapsed();
    assert_eq!(pool.len(), distinct + 1);
    // Any lazily flattened histories still held by the worlds count here, not the checks above.
    let observed = common::process_bytes();
    let t = Instant::now();
    for &id in &leaves {
        let world = pool.get_mut(id).unwrap();
        if manual {
            let step = prefix + draws;
            assert!(world.submit(&axis[step]).unwrap().completed);
            assert!(
                matches!(world.advance(), Boundary::Decision(d) if d.anchor == axis[step + 1].anchor)
            );
        } else {
            let Boundary::Chance(point) = world.advance() else {
                panic!("lost paused bounce")
            };
            assert_eq!(point.cursor, cursor + draws as u64);
            assert!(world.resolve_random(&point.id, None).unwrap().is_none());
            assert!(
                matches!(world.advance(), Boundary::Chance(p) if p.id.kind == kind && p.cursor == point.cursor + 1)
            );
        }
    }
    let resume = t.elapsed();
    let resumed = common::process_bytes();
    let t = Instant::now();
    for id in leaves {
        pool.release(id).unwrap();
    }
    let release = t.elapsed();
    let end = common::process_and_peak_bytes();
    let released = end.map(|m| m.0);
    let peak = end.map(|m| m.1);
    assert_eq!(pool.len(), 1);
    let original = pool.get(root).unwrap();
    assert_eq!(original.snapshot().random_cursor, cursor);
    assert_eq!(original.prefix(), &axis[..prefix]);
    let total = advance + trace_check + resume + release;
    println!(
        "prefix={prefix} distinct={distinct} fork_advance={advance:?} trace_check={trace_check:?} \
         resume={resume:?} release={release:?} total={total:?} before_private_ws={before:?} \
         held_private_ws={held:?} observed_private_ws={observed:?} resumed_private_ws={resumed:?} \
         released_private_ws={released:?} peak_paged_ws={peak:?}"
    );
    distinct
}
