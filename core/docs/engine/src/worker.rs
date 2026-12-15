//! Threads with room for WordCraft's stack (the pattern of `senko_sheets_engine::worker`).
//!
//! WordCraft reads XML elements up to 256 deep, nests tables up to 24 deep and lays them out
//! recursively. A 512 KiB thread (the iOS default for secondary threads) is too small to be sure
//! of, and `catch_unwind` can't catch a stack overflow. So every call into WordCraft runs on a
//! thread with [`STACK_BYTES`], as Sheets' calls into GridCraft do.
//!
//! [`DocsDocument`](crate::DocsDocument) does this itself through [`run`]: a call made on a
//! worker (a thread from [`spawn`]) runs in place, and a call from any other thread runs on a
//! new scoped worker that it waits for. The bridge keeps one worker from [`spawn`] and calls from
//! it, so no call starts a thread.
use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::thread::{Builder, JoinHandle};

use crate::{Error, Result};

/// The stack of every thread that calls WordCraft. Only touched pages are committed.
pub const STACK_BYTES: usize = 16 << 20;

const NAME: &str = "senko-wordcraft";

thread_local! {
    static WORKER: Cell<bool> = const { Cell::new(false) };
}

#[cfg(test)]
thread_local! {
    /// Makes [`run`] behave as if no thread could start, on this thread.
    static REFUSE_SPAWN: Cell<bool> = const { Cell::new(false) };
}

fn stopped() -> Error {
    Error::engine("Senko's document code stopped unexpectedly.")
}

/// Whether the current thread came from [`spawn`] or [`run`], so it has [`STACK_BYTES`].
pub fn is_worker() -> bool {
    WORKER.with(Cell::get)
}

/// Starts a worker: a thread with [`STACK_BYTES`] of stack on which [`run`] calls in place.
pub fn spawn<F, T>(f: F) -> std::io::Result<JoinHandle<T>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    Builder::new().name(NAME.into()).stack_size(STACK_BYTES).spawn(move || {
        WORKER.with(|w| w.set(true));
        f()
    })
}

/// Runs `f` on a worker and returns its result: in place when this thread is one, otherwise on a
/// new worker that borrows from the caller and is joined before returning. A panic in `f`
/// becomes an `engine` error either way; a thread that can't start, an `engine` error too.
pub fn run<T, F>(f: F) -> Result<T>
where
    F: FnOnce() -> Result<T> + Send,
    T: Send,
{
    if is_worker() {
        return catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| Err(stopped()));
    }
    #[cfg(test)]
    if REFUSE_SPAWN.with(Cell::get) {
        return Err(Error::engine("Senko couldn't start a thread for the document: refused by a test"));
    }
    std::thread::scope(|scope| {
        let handle = Builder::new()
            .name(NAME.into())
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, move || {
                WORKER.with(|w| w.set(true));
                f()
            })
            .map_err(|e| Error::engine(format!("Senko couldn't start a thread for the document: {e}")))?;
        handle.join().unwrap_or_else(|_| Err(stopped()))
    })
}

/// Frees `value` on a worker: a document's blocks, tables and layouts are trees that are freed
/// recursively. If no worker can start, `value` is leaked, with a line on stderr, rather than
/// freed on this thread's stack, which may be too small.
pub fn free<T: Send>(value: T) {
    let mut slot = Some(value);
    if let Err(error) = run(|| {
        drop(slot.take());
        Ok(())
    }) && let Some(value) = slot.take()
    {
        eprintln!("senko-core: leaked a document instead of freeing it on a small stack: {}", error.message);
        std::mem::forget(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ErrorCode;

    #[test]
    fn runs_in_place_on_a_worker_and_moves_to_one_otherwise() {
        assert!(!is_worker());
        let here = std::thread::current().id();
        let (moved, worker) = run(|| Ok((std::thread::current().id() != here, is_worker()))).expect("run");
        assert!(moved && worker);
        assert!(!is_worker(), "only the worker is marked");
        let stays = spawn(|| {
            let there = std::thread::current().id();
            run(|| Ok(std::thread::current().id() == there && is_worker())).expect("run")
        })
        .expect("spawn")
        .join()
        .expect("join");
        assert!(stays);
    }

    /// Records where it was dropped: 1 off a worker, 2 on one.
    struct Dropped(std::sync::Arc<std::sync::atomic::AtomicU8>);
    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.store(if is_worker() { 2 } else { 1 }, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[test]
    fn frees_on_a_worker_or_leaks() {
        use std::sync::atomic::{AtomicU8, Ordering};
        let freed = std::sync::Arc::new(AtomicU8::new(0));
        free(Dropped(freed.clone()));
        assert_eq!(freed.load(Ordering::SeqCst), 2, "freed on a worker");
        let leaked = std::sync::Arc::new(AtomicU8::new(0));
        REFUSE_SPAWN.with(|r| r.set(true));
        free(Dropped(leaked.clone()));
        let refused = run(|| Ok(())).unwrap_err();
        REFUSE_SPAWN.with(|r| r.set(false));
        assert_eq!(leaked.load(Ordering::SeqCst), 0, "leaked, not freed on this thread");
        assert_eq!(refused.code, ErrorCode::Engine);
    }
}
