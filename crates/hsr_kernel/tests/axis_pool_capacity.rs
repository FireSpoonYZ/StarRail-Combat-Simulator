//! Opt in with the fixed 4.8 tables. Run each capacity case in a fresh process, one at a time.
//! HSR_AXIS_COMPACT=1 enables the compact loader. HSR_POOL_SIZE may lower the number
//! of handles; these are not all distinct sessions.
//! HSR_POOL_CONSUME_LOADER=1 selects Session::new_compact independently of the Excel mode.
//! HSR_POOL_WRITE_ALL=1 writes one child per parent instead of 81 random children.

#[allow(dead_code)]
mod common;

use hsr_data::{AbilityIndex, GameDataLoader};
use hsr_kernel::axis::pool::{PoolError, WorldId, WorldPool};
use hsr_kernel::axis::session::{Boundary, Session};
use hsr_kernel::axis::BattleInput;
use hsr_kernel::vm::random::{RandomKind, RandomPoint};
use std::{
    collections::HashSet, hint::black_box, mem, path::PathBuf, ptr, sync::Arc, time::Instant,
};

fn fixture() -> (GameDataLoader, BattleInput) {
    let data = std::env::var_os("HSR_AXIS_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480"));
    let index = AbilityIndex::load_with_cache(&data, None).unwrap();
    let loader = if std::env::var("HSR_AXIS_COMPACT").as_deref() == Ok("1") {
        GameDataLoader {
            tables: hsr_data::ExcelTables::compact(data),
            ability_index: Some(index.into()),
        }
    } else {
        GameDataLoader::with_ability_index(data, index.into())
    };
    let input =
        serde_json::from_str(include_str!("../examples/axis480-peak-12-extreme-max.json")).unwrap();
    (loader, input)
}

fn chance(session: &mut Session<'_>) -> RandomPoint {
    let Boundary::Chance(point) = session.advance() else {
        panic!("expected a paused bounce")
    };
    assert_eq!(point.id.kind, RandomKind::Bounce);
    assert_eq!(point.candidates.len(), 3);
    point
}

fn paused(mut session: Session<'_>) -> Session<'_> {
    session.pause_bounces(true).unwrap();
    assert_eq!(chance(&mut session).id.occurrence, 0);
    session
}

// Reproducible non-monotone accesses, unrelated to battle randomness.
fn draw(state: &mut u64, limit: usize) -> usize {
    *state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
    ((*state >> 32) as usize) % limit
}

#[test]
#[ignore = "requires fixed 4.8 tables and a large stack"]
fn mixed_pages_release_and_isolation() {
    let (mut loader, input) = fixture();
    let mut session = paused(Session::new(&input, &mut loader, 71).unwrap());
    let first = chance(&mut session);
    let index = loader.ability_index.as_ref().unwrap();
    let mut other = WorldPool::new(usize::MAX);
    let foreign = other.insert(&session).unwrap();
    assert_eq!(
        other.fork_many(foreign, usize::MAX - 1).err(),
        Some(PoolError::IdExhausted)
    );
    assert_eq!(other.len(), 1);
    let before = Arc::strong_count(index);
    let mut pool = WorldPool::new(8192);
    let root = pool.insert(&session).unwrap();
    let peer = pool.insert(&session).unwrap();
    let extra = pool.fork_many(peer, 3).unwrap();
    assert_eq!(extra.len(), 3);
    assert_eq!(pool.len(), 5);
    let saved = extra.clone();
    drop(extra);
    let root_and_peer = Arc::strong_count(index);
    pool.release(peer).unwrap();
    for id in saved.clone().rev() {
        assert_eq!(Arc::strong_count(index), root_and_peer);
        pool.release(id).unwrap();
    }
    assert!(Arc::strong_count(index) < root_and_peer);
    let stale = saved.clone().next().unwrap();
    assert_eq!(pool.fork(stale), Err(PoolError::InvalidWorld(stale)));

    // Ten contiguous IDs force at least five distinct sessions onto one page, even across a seam.
    let only_root = Arc::strong_count(index);
    let direct = pool.fork_many(root, 10).unwrap();
    for id in direct.clone() {
        assert_eq!(chance(pool.get_mut(id).unwrap()), first);
    }
    for id in direct.rev() {
        let count = Arc::strong_count(index);
        pool.release(id).unwrap();
        assert!(Arc::strong_count(index) < count);
    }
    assert_eq!(Arc::strong_count(index), only_root);
    let child = pool.fork(root).unwrap();
    let point = chance(pool.get_mut(child).unwrap());
    assert_eq!(point, first);
    pool.get_mut(child)
        .unwrap()
        .resolve_random(&point.id, None)
        .unwrap();
    let second = chance(pool.get_mut(child).unwrap());
    assert_eq!(second.cursor, first.cursor + 1);
    let mut ids = Vec::new();
    for n in [1, 63, 64, 65, 511, 512, 513, 1025] {
        for parent in [root, child] {
            let block = pool.fork_many(parent, n).unwrap();
            assert_eq!(block.len(), n);
            let mut probe = block.clone();
            assert_eq!(probe.nth(n / 2), block.clone().nth_back(n - 1 - n / 2));
            assert_eq!(probe.len(), n - 1 - n / 2);
            assert_eq!(probe.nth_back(usize::MAX), None);
            assert_eq!(probe.len(), 0);
            assert_eq!(block.clone().nth(n), None);
            ids.extend(block.map(|id| (id, parent)));
            let stale = other.fork(foreign).unwrap();
            assert!(matches!(pool.get_mut(stale), Err(PoolError::InvalidWorld(id)) if id == stale));
            other.release(stale).unwrap();
        }
    }
    while pool.len() < pool.capacity() {
        let parent = if pool.len() % 3 == 0 { child } else { root };
        ids.push((pool.fork(parent).unwrap(), parent));
    }
    assert_eq!(
        pool.fork_many(foreign, 0).err(),
        Some(PoolError::InvalidWorld(foreign))
    );
    assert_eq!(
        pool.fork_many(foreign, usize::MAX).err(),
        Some(PoolError::InvalidWorld(foreign))
    );
    assert_eq!(pool.fork_many(root, 0).unwrap().len(), 0);
    assert_eq!(pool.fork_many(root, 1).err(), Some(PoolError::Full));
    assert_eq!(pool.fork(root), Err(PoolError::Full));
    assert_eq!(pool.insert(&session), Err(PoolError::Full));
    let mut rng = 91;
    let mut seen = HashSet::new();
    while !ids.is_empty() {
        let (id, parent) = ids.swap_remove(draw(&mut rng, ids.len()));
        assert!(seen.insert(id));
        assert!(ptr::eq(pool.get(id).unwrap(), pool.get(parent).unwrap()));
        if ids.len() % 109 == 0 {
            let boundary = Boundary::Chance(if parent == root {
                first.clone()
            } else {
                second.clone()
            });
            assert_eq!(
                pool.advance_batch([(id, None), (foreign, None), (id, None)]),
                [
                    Ok(boundary.clone()),
                    Err(PoolError::InvalidWorld(foreign)),
                    Ok(boundary)
                ]
            );
            assert!(!ptr::eq(pool.get(id).unwrap(), pool.get(parent).unwrap()));
        }
        pool.release(id).unwrap();
        assert_eq!(pool.release(id), Err(PoolError::InvalidWorld(id)));
        assert_eq!(pool.fork(id), Err(PoolError::InvalidWorld(id)));
        assert_eq!(pool.len(), ids.len() + 2);
    }
    assert_eq!(
        pool.fork_many(root, pool.capacity()).err(),
        Some(PoolError::Full)
    );
    assert_eq!(pool.len(), 2);
    let ptr = ptr::from_ref(pool.get(root).unwrap());
    assert_eq!(ptr, ptr::from_mut(pool.get_mut(root).unwrap()));
    assert_eq!(chance(pool.get_mut(root).unwrap()), first);
    assert_eq!(chance(pool.get_mut(child).unwrap()), second);
    pool.release(child).unwrap();
    pool.release(root).unwrap();
    assert!(pool.is_empty());
    assert_eq!(Arc::strong_count(index), before);
    let fresh = pool.insert(&session).unwrap();
    assert_ne!(fresh, root);
    for id in pool.fork_many(fresh, 8191).unwrap() {
        assert!(!seen.contains(&id));
        pool.release(id).unwrap();
    }
    assert_eq!(pool.len(), 1);
    pool.release(fresh).unwrap();
    assert_eq!(Arc::strong_count(index), before);
}

fn water(stage: &str) {
    println!(
        "{stage} private_ws_and_peak_paged_ws={:?}",
        common::process_and_peak_bytes()
    );
}

fn parents(pool: &mut WorldPool<'_>, root: WorldId, depth: usize) -> Vec<WorldId> {
    if depth == 0 {
        return vec![root];
    }
    let mut frontier = vec![pool.fork(root).unwrap()];
    for i in 0..depth {
        let mut next = Vec::new();
        for parent in frontier {
            let point = chance(pool.get_mut(parent).unwrap());
            for (j, choice) in point.candidates.iter().enumerate() {
                let id = if j + 1 == point.candidates.len() {
                    parent
                } else {
                    pool.fork(parent).unwrap()
                };
                let session = pool.get_mut(id).unwrap();
                assert_eq!(
                    session
                        .resolve_random(&point.id, Some(&choice.value))
                        .unwrap(),
                    None
                );
                assert_eq!(chance(session).id.occurrence, (i + 1) as u64);
                next.push(id);
            }
        }
        frontier = next;
    }
    let mut paths = HashSet::new();
    let mut addresses = HashSet::new();
    for &id in &frontier {
        let session = pool.get(id).unwrap();
        assert!(addresses.insert(ptr::from_ref(session)));
        let trace = session.trace();
        assert!(paths.insert(
            trace
                .random
                .iter()
                .map(|event| event.selected)
                .collect::<Vec<_>>()
        ));
    }
    assert_eq!(paths.len(), 3usize.pow(depth as u32));
    frontier
}

fn resume(session: &mut Session<'_>, mut path: usize) -> Vec<u8> {
    for _ in 0..4 {
        let point = chance(session);
        let choice = &point.candidates[path % 3].value;
        assert_eq!(
            session.resolve_random(&point.id, Some(choice)).unwrap(),
            None
        );
        path /= 3;
    }
    let point = chance(session);
    assert_eq!(session.resolve_random(&point.id, None).unwrap(), None);
    assert_eq!(chance(session).cursor, point.cursor + 1);
    serde_json::to_vec(&(session.snapshot(), session.trace())).unwrap()
}

fn capacity(depth: usize, explicit_ids: bool) {
    let count = std::env::var("HSR_POOL_SIZE").map_or(100_000_000, |s| s.parse().unwrap());
    assert!((1_000_000..=100_000_000).contains(&count));
    let (mut loader, input) = fixture();
    let mut pool = WorldPool::new(count);
    let consume = std::env::var("HSR_POOL_CONSUME_LOADER").as_deref() == Ok("1");
    let (session, loader) = if consume {
        (Session::new_compact(&input, loader, 71).unwrap(), None)
    } else {
        (Session::new(&input, &mut loader, 71).unwrap(), Some(loader))
    };
    let root = pool.insert(&paused(session)).unwrap();
    let original = pool.get(root).unwrap().snapshot().random_cursor;
    if let Some(loader) = loader {
        water("loaded");
        loader.release();
    }
    water("root");
    let parents = parents(&mut pool, root, depth);
    let remaining = count - pool.len();
    let mut batches = Vec::with_capacity(parents.len());
    let mut ids = Vec::new();
    water("parents");
    let start = Instant::now();
    if explicit_ids {
        assert_eq!(parents, [root]);
        ids = Vec::with_capacity(count);
        ids.push(root);
        for _ in 1..count {
            ids.push(pool.fork(root).unwrap());
        }
    } else {
        for (i, &id) in parents.iter().enumerate() {
            let n = remaining / parents.len() + usize::from(i < remaining % parents.len());
            batches.push(pool.fork_many(id, n).unwrap());
        }
    }
    let fork = start.elapsed();
    assert_eq!(pool.len(), count);
    assert_eq!(pool.fork(root), Err(PoolError::Full));
    println!("count={count} parents={} depth={depth} extra_root={} explicit_ids={}B batches={}B fork={fork:?}",
        parents.len(), usize::from(depth > 0), ids.capacity() * mem::size_of::<WorldId>(), mem::size_of_val(batches.as_slice()));
    water("live");
    let start = Instant::now();
    if explicit_ids {
        let original = pool.get(root).unwrap();
        for &id in &ids {
            assert!(ptr::eq(
                black_box(pool.get(black_box(id)).unwrap()),
                original
            ));
        }
    } else {
        assert_eq!(
            batches.iter().map(ExactSizeIterator::len).sum::<usize>(),
            remaining
        );
        for (&parent, batch) in parents.iter().zip(&batches) {
            let original = pool.get(parent).unwrap();
            for id in batch.clone() {
                assert!(ptr::eq(
                    black_box(pool.get(black_box(id)).unwrap()),
                    original
                ));
            }
        }
    }
    let verify = start.elapsed();
    let start = Instant::now();
    let mut rng = 37;
    let mut writes = HashSet::new();
    let mut addresses = HashSet::new();
    let mut paths = HashSet::new();
    let write_all = depth != 0 && std::env::var("HSR_POOL_WRITE_ALL").as_deref() == Ok("1");
    let write_count = if write_all { parents.len() } else { 81 };
    while writes.len() < write_count {
        let i = if write_all {
            writes.len()
        } else {
            draw(&mut rng, parents.len())
        };
        let (id, peer) = if explicit_ids {
            let k = 1 + draw(&mut rng, remaining - 1);
            (ids[k], ids[k + 1])
        } else {
            let mut range = batches[i].clone();
            let k = draw(&mut rng, range.len() - 1);
            (range.nth(k).unwrap(), range.next().unwrap())
        };
        if writes.contains(&peer) || !writes.insert(id) {
            continue;
        }
        let parent = parents[i];
        let expected = resume(&mut pool.get(parent).unwrap().fork(), writes.len() - 1);
        assert!(resume(pool.get_mut(id).unwrap(), writes.len() - 1) == expected);
        let written = pool.get(id).unwrap();
        assert!(addresses.insert(ptr::from_ref(written)));
        let trace = written.trace();
        assert!(paths.insert(
            trace
                .random
                .iter()
                .skip(original as usize)
                .map(|event| event.selected)
                .collect::<Vec<_>>()
        ));
        assert!(ptr::eq(pool.get(peer).unwrap(), pool.get(parent).unwrap()));
        assert_eq!(
            pool.get(parent).unwrap().snapshot().random_cursor,
            original + depth as u64
        );
    }
    assert_eq!(pool.len(), count);
    assert_eq!(pool.get(root).unwrap().snapshot().random_cursor, original);
    println!(
        "verify={verify:?} sparse_writes={} continue_and_compare={:?}",
        writes.len(),
        start.elapsed()
    );
    water("written");
    let start = Instant::now();
    if explicit_ids {
        for id in ids.into_iter().skip(1) {
            pool.release(id).unwrap();
        }
    } else {
        for batch in batches {
            for id in batch {
                pool.release(id).unwrap();
            }
        }
    }
    for id in parents {
        if id != root {
            pool.release(id).unwrap();
        }
    }
    assert_eq!(pool.len(), 1);
    println!("release_to_root={:?}", start.elapsed());
    water("root_only");
    let session = pool.get_mut(root).unwrap();
    let point = chance(session);
    assert_eq!(point.cursor, original);
    assert_eq!(session.resolve_random(&point.id, None).unwrap(), None);
    assert_eq!(chance(session).cursor, original + 1);
    pool.release(root).unwrap();
    assert!(pool.is_empty());
    assert_eq!(pool.release(root), Err(PoolError::InvalidWorld(root)));
    drop(pool);
    water("released");
}

#[test]
#[ignore = "100M shared handles; run alone with fixed 4.8 tables, a large stack and >=2 GiB free"]
fn one_parent_compact_ids() {
    capacity(0, false);
}

#[test]
#[ignore = "100M shared handles; run alone with fixed 4.8 tables, a large stack and >=2 GiB free"]
fn many_parents_compact_ids() {
    capacity(6, false);
}

#[test]
#[ignore = "100M single forks + 800 MB of IDs; run alone with fixed 4.8 tables and >=3 GiB free"]
fn one_parent_explicit_ids() {
    capacity(0, true);
}
