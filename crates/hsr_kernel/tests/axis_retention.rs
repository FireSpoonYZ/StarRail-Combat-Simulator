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
use hsr_kernel::vm::random::{RandomKind, RandomPoint};
use std::{collections::HashSet, path::PathBuf, time::Instant};

#[test]
#[ignore = "requires fixed 4.8.0 tables and a large Rust stack"]
fn shared_checkpoints_and_distinct_live_forks() {
    let data = std::env::var_os("HSR_AXIS_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480"));
    let index = AbilityIndex::load_with_cache(&data, None).unwrap();
    let mut loader = GameDataLoader::with_ability_index(data, index.into());
    let input: BattleInput =
        serde_json::from_str(include_str!("../examples/axis480-peak-12-extreme-max.json")).unwrap();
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
