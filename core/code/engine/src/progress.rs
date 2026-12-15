//! What a long operation (a bridge job: clone, fetch, push, sync, run) reports while it runs, and
//! how it is told to stop. The bridge owns the jobs; engine work takes these so it needs no
//! bridge type.

use serde::Serialize;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// How far a job has got. `phase` is one of `counting`, `receiving`, `resolving`, `sending`,
/// `syncing`, `running`; `done` of `total` units (objects, bytes or files, by phase; `total` 0
/// when unknown).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Progress {
    pub phase: String,
    pub done: u64,
    pub total: u64,
}

/// A job's stop flag: set once (`cancel`), read by its work between steps. Clones share it.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}
