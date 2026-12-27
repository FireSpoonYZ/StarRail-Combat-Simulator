//! Single-threaded live checkpoints. The caller chooses which branches to retain.

use super::session::{advance_one, Boundary, Session, Step};
use crate::simulator::strict::Reject;
use rustc_hash::FxHashMap;
use std::collections::hash_map::Entry;
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Opaque, process-local handle. A released handle cannot name another world or pool.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct WorldId(usize);

// A plain map(WorldId) must visit skipped inputs. Delegate nth to the integer range instead.
#[derive(Clone)]
struct WorldIds(Range<usize>);

impl Iterator for WorldIds {
    type Item = WorldId;

    fn next(&mut self) -> Option<WorldId> {
        self.0.next().map(WorldId)
    }

    fn nth(&mut self, n: usize) -> Option<WorldId> {
        self.0.nth(n).map(WorldId)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl DoubleEndedIterator for WorldIds {
    fn next_back(&mut self) -> Option<WorldId> {
        self.0.next_back().map(WorldId)
    }

    fn nth_back(&mut self, n: usize) -> Option<WorldId> {
        self.0.nth_back(n).map(WorldId)
    }
}

impl ExactSizeIterator for WorldIds {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PoolError {
    Full,
    IdExhausted,
    InvalidWorld(WorldId),
    Rejected(Reject),
}

const PAGE: usize = 512;

// One bit per handle sharing this exact Rc on a page. An interleaved pool may own
// other bits at the same offsets in its own table; neither stores the other's gaps.
struct Group<'cfg> {
    session: Rc<Session<'cfg>>,
    live: [u64; PAGE / 64],
}

impl<'cfg> Group<'cfg> {
    fn new(session: &Rc<Session<'cfg>>) -> Self {
        Self {
            session: Rc::clone(session),
            live: [0; PAGE / 64],
        }
    }

    fn contains(&self, id: WorldId) -> bool {
        self.live[id.0 % PAGE / 64] & (1 << (id.0 % 64)) != 0
    }

    fn mark(&mut self, mut offset: usize, mut count: usize) {
        while count != 0 {
            let shift = offset % 64;
            let bits = count.min(64 - shift);
            self.live[offset / 64] |= (u64::MAX >> (64 - bits)) << shift;
            offset += bits;
            count -= bits;
        }
    }

    /// Returns true if this was the last local handle to the session.
    fn clear(&mut self, id: WorldId) -> bool {
        let word = &mut self.live[id.0 % PAGE / 64];
        *word &= !(1 << (id.0 % 64));
        *word == 0 && self.live == [0; PAGE / 64]
    }
}

// Bound the scan even when every handle diverges. A page converts at most once;
// it then has one ordinary Rc per live handle and no extra group references.
enum Page<'cfg> {
    Shared(Vec<Group<'cfg>>),
    Direct {
        slots: Box<[Option<Rc<Session<'cfg>>>]>,
        len: usize,
    },
}

impl<'cfg> Page<'cfg> {
    fn add(&mut self, offset: usize, count: usize, session: &Rc<Session<'cfg>>) {
        match self {
            Self::Shared(groups) => {
                if let Some(group) = groups.iter_mut().find(|g| Rc::ptr_eq(&g.session, session)) {
                    group.mark(offset, count);
                } else {
                    let mut group = Group::new(session);
                    group.mark(offset, count);
                    groups.push(group);
                    self.promote_if_needed();
                }
            }
            Self::Direct { slots, len } => {
                slots[offset..offset + count].fill(Some(Rc::clone(session)));
                *len += count;
            }
        }
    }

    fn promote_if_needed(&mut self) {
        let Self::Shared(groups) = self else { return };
        if groups.len() <= 4 {
            return;
        }
        let mut slots = vec![None; PAGE].into_boxed_slice();
        let mut len = 0;
        for group in groups {
            for (i, &word) in group.live.iter().enumerate() {
                let mut bits = word;
                while bits != 0 {
                    slots[i * 64 + bits.trailing_zeros() as usize] =
                        Some(Rc::clone(&group.session));
                    bits &= bits - 1;
                    len += 1;
                }
            }
        }
        *self = Self::Direct { slots, len };
    }

    fn get(&self, id: WorldId) -> Option<&Rc<Session<'cfg>>> {
        match self {
            Self::Shared(groups) => groups.iter().find(|g| g.contains(id)).map(|g| &g.session),
            Self::Direct { slots, .. } => slots[id.0 % PAGE].as_ref(),
        }
    }

    fn get_mut(&mut self, id: WorldId) -> Option<&mut Rc<Session<'cfg>>> {
        if let Self::Shared(groups) = self {
            let group = groups.iter_mut().find(|g| g.contains(id))?;
            // Rc::make_mut only sees other groups. Split local siblings first.
            if group.clear(id) {
                group.mark(id.0 % PAGE, 1);
            } else {
                let mut branch = Group::new(&group.session);
                branch.mark(id.0 % PAGE, 1);
                groups.push(branch);
                self.promote_if_needed();
            }
        }
        match self {
            Self::Shared(groups) => groups
                .iter_mut()
                .find(|g| g.contains(id))
                .map(|g| &mut g.session),
            Self::Direct { slots, .. } => slots[id.0 % PAGE].as_mut(),
        }
    }

    /// None for an invalid ID; otherwise whether the page is now empty.
    fn remove(&mut self, id: WorldId) -> Option<bool> {
        match self {
            Self::Shared(groups) => {
                let i = groups.iter().position(|g| g.contains(id))?;
                if groups[i].clear(id) {
                    groups.swap_remove(i);
                }
                Some(groups.is_empty())
            }
            Self::Direct { slots, len } => {
                slots[id.0 % PAGE].take()?;
                *len -= 1;
                Some(*len == 0)
            }
        }
    }
}

/// Capacity counts live handles, not bytes. No worlds are preallocated.
/// Each 512-ID page stores up to four shared sessions with bitmaps. More distinct
/// sessions on a page switch it to direct slots until the page is empty. Group
/// same-parent forks together for density, especially when interleaving pools.
pub struct WorldPool<'cfg> {
    capacity: usize,
    len: usize,
    pages: FxHashMap<usize, Page<'cfg>>,
}

impl<'cfg> WorldPool<'cfg> {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            len: 0,
            pages: FxHashMap::default(),
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn reserve_ids(&self, count: usize) -> Result<Range<usize>, PoolError> {
        if count > self.capacity - self.len {
            return Err(PoolError::Full);
        }
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let start = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| {
                id.checked_add(count)
            })
            .map_err(|_| PoolError::IdExhausted)?;
        Ok(start..start + count)
    }

    fn add(&mut self, mut ids: Range<usize>, session: &Rc<Session<'cfg>>) {
        self.pages.reserve(ids.len() / PAGE);
        self.len += ids.len();
        while !ids.is_empty() {
            let offset = ids.start % PAGE;
            let count = ids.len().min(PAGE - offset);
            self.pages
                .entry(ids.start / PAGE)
                .or_insert_with(|| Page::Shared(Vec::with_capacity(1)))
                .add(offset, count, session);
            ids.start += count;
        }
    }

    fn session(&self, id: WorldId) -> Result<&Rc<Session<'cfg>>, PoolError> {
        self.pages
            .get(&(id.0 / PAGE))
            .and_then(|page| page.get(id))
            .ok_or(PoolError::InvalidWorld(id))
    }

    /// Keep a checkpoint of an external session without consuming the caller's world.
    pub fn insert(&mut self, session: &Session<'cfg>) -> Result<WorldId, PoolError> {
        let ids = self.reserve_ids(1)?;
        let id = WorldId(ids.start);
        self.add(ids, &Rc::new(session.fork()));
        Ok(id)
    }

    /// No kernel state is copied until either handle is written.
    pub fn fork(&mut self, parent: WorldId) -> Result<WorldId, PoolError> {
        Ok(self.fork_many(parent, 1)?.next().unwrap())
    }

    /// Create all `count` forks now or none on error. Even zero forks require a live parent.
    /// The compact iterator does not borrow the pool. Clone it to access `nth(i)` directly;
    /// consuming or dropping it neither releases handles nor keeps their sessions alive.
    /// Keep a copy to release all forks later, without collecting one ID per handle.
    pub fn fork_many(
        &mut self,
        parent: WorldId,
        count: usize,
    ) -> Result<
        impl ExactSizeIterator<Item = WorldId> + DoubleEndedIterator + Clone + use<>,
        PoolError,
    > {
        let session = Rc::clone(self.session(parent)?);
        let ids = self.reserve_ids(count)?;
        self.add(ids.clone(), &session);
        Ok(WorldIds(ids))
    }

    pub fn get(&self, id: WorldId) -> Result<&Session<'cfg>, PoolError> {
        self.session(id).map(Rc::as_ref)
    }

    /// Use for random controls and continuation as well as manual commands.
    pub fn get_mut(&mut self, id: WorldId) -> Result<&mut Session<'cfg>, PoolError> {
        self.pages
            .get_mut(&(id.0 / PAGE))
            .and_then(|page| page.get_mut(id))
            .map(Rc::make_mut)
            .ok_or(PoolError::InvalidWorld(id))
    }

    /// A repeated ID advances the same world again, in order. An error affects only its row.
    pub fn advance_batch<'s>(
        &mut self,
        requests: impl IntoIterator<Item = (WorldId, Option<&'s Step>)>,
    ) -> Vec<Result<Boundary<'cfg>, PoolError>> {
        requests
            .into_iter()
            .map(|(id, step)| advance_one(self.get_mut(id)?, step).map_err(PoolError::Rejected))
            .collect()
    }

    pub fn release(&mut self, id: WorldId) -> Result<(), PoolError> {
        let Entry::Occupied(mut page) = self.pages.entry(id.0 / PAGE) else {
            return Err(PoolError::InvalidWorld(id));
        };
        if page
            .get_mut()
            .remove(id)
            .ok_or(PoolError::InvalidWorld(id))?
        {
            page.remove();
        }
        self.len -= 1;
        Ok(())
    }
}
