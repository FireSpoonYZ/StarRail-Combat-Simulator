//! Single-threaded live checkpoints. The caller chooses which branches to retain.

use super::session::{advance_one, Boundary, Session, Step};
use crate::simulator::strict::Reject;
use rustc_hash::FxHashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Opaque, process-local handle. A released handle cannot name another world or pool.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct WorldId(usize);

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PoolError {
    Full,
    IdExhausted,
    InvalidWorld(WorldId),
    Rejected(Reject),
}

/// Capacity counts live handles, not bytes. No worlds are preallocated.
pub struct WorldPool<'cfg> {
    capacity: usize,
    worlds: FxHashMap<WorldId, Rc<Session<'cfg>>>,
}

impl<'cfg> WorldPool<'cfg> {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            worlds: FxHashMap::default(),
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn len(&self) -> usize {
        self.worlds.len()
    }

    pub fn is_empty(&self) -> bool {
        self.worlds.is_empty()
    }

    fn next_id(&self) -> Result<WorldId, PoolError> {
        if self.len() >= self.capacity {
            return Err(PoolError::Full);
        }
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map(WorldId)
            .map_err(|_| PoolError::IdExhausted)
    }

    /// Keep a checkpoint of an external session without consuming the caller's world.
    pub fn insert(&mut self, session: &Session<'cfg>) -> Result<WorldId, PoolError> {
        let id = self.next_id()?;
        self.worlds.insert(id, Rc::new(session.fork()));
        Ok(id)
    }

    /// No kernel state is copied until either handle is written.
    pub fn fork(&mut self, parent: WorldId) -> Result<WorldId, PoolError> {
        let session = self
            .worlds
            .get(&parent)
            .ok_or(PoolError::InvalidWorld(parent))?;
        let id = self.next_id()?;
        self.worlds.insert(id, Rc::clone(session));
        Ok(id)
    }

    pub fn get(&self, id: WorldId) -> Result<&Session<'cfg>, PoolError> {
        self.worlds
            .get(&id)
            .map(Rc::as_ref)
            .ok_or(PoolError::InvalidWorld(id))
    }

    /// Use for random controls and continuation as well as manual commands.
    pub fn get_mut(&mut self, id: WorldId) -> Result<&mut Session<'cfg>, PoolError> {
        self.worlds
            .get_mut(&id)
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
        self.worlds
            .remove(&id)
            .map(drop)
            .ok_or(PoolError::InvalidWorld(id))
    }
}
