//! Threads with room for GridCraft's stack.
//!
//! GridCraft parses some formulas recursively (`1+1+…`, `1%%%…`, functions nested 256 deep), and
//! recalculation and freeing a formula recurse the same way. At 8,192 characters the worst shape
//! needs 2 to 3 MiB of stack in a release build and 8 to 10 MiB in a debug build; a 512 KiB
//! thread (the iOS default for secondary threads) aborts the process, and `catch_unwind` can't
//! catch a stack overflow. So every call into GridCraft runs on a thread with [`STACK_BYTES`].
//!
//! [`SheetsWorkbook`](crate::SheetsWorkbook) does this itself through [`run`]: a call made on a
//! worker (a thread from [`spawn`]) runs in place, and a call from any other thread runs on a
//! new scoped worker that it waits for. A host that calls often (the bridge) keeps one worker
//! from [`spawn`] and calls from it, so no call starts a thread. Anything else that calls
//! GridCraft directly (`policy::open`, `numfmt::format`) wraps the call in [`run`].
//!
//! GridCraft's per-thread state, such as the patched reader's `read-stats` counters, lives on
//! the worker that ran the call.
use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::thread::{Builder, JoinHandle};

use crate::{Error, Result};

/// The stack of every thread that calls GridCraft. Only touched pages are committed.
pub const STACK_BYTES: usize = 16 << 20;

const NAME: &str = "senko-gridcraft";

thread_local! {
    static WORKER: Cell<bool> = const { Cell::new(false) };
}

#[cfg(test)]
thread_local! {
    /// Makes [`run`] behave as if no thread could start, on this thread.
    static REFUSE_SPAWN: Cell<bool> = const { Cell::new(false) };
}

fn stopped() -> Error {
    Error::engine("Senko's workbook code stopped unexpectedly.")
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
/// becomes an `engine` error either way; a thread that can't start, an `engine` error too (and
/// `f` is dropped unrun on this thread, so `f` should own nothing deep: see [`free`]).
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
        return Err(Error::engine("Senko couldn't start a thread for the workbook: refused by a test"));
    }
    std::thread::scope(|scope| {
        let handle = Builder::new()
            .name(NAME.into())
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, move || {
                WORKER.with(|w| w.set(true));
                f()
            })
            .map_err(|e| Error::engine(format!("Senko couldn't start a thread for the workbook: {e}")))?;
        handle.join().unwrap_or_else(|_| Err(stopped()))
    })
}

/// Frees `value` on a worker: the longest formula GridCraft keeps is freed on a small stack
/// (a test in Senko patch 0010), but a workbook also holds other recursive structures. If no
/// worker can start, `value` is leaked, with a line on stderr, rather than freed on this
/// thread's stack, which may be too small. Leaking is the lesser harm: it costs memory until
/// the process ends.
pub fn free<T: Send>(value: T) {
    let mut slot = Some(value);
    if let Err(error) = run(|| {
        drop(slot.take());
        Ok(())
    }) && let Some(value) = slot.take()
    {
        eprintln!("senko-core: leaked a workbook instead of freeing it on a small stack: {}", error.message);
        std::mem::forget(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ErrorCode;

    /// Panics these tests cause on purpose start with this.
    const EXPECTED: &str = "expected by a test:";

    /// Keeps the panics these tests cause on purpose out of the test output; any other panic
    /// still prints through the hook that was installed before.
    fn quiet_expected_panics() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let previous = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                if !info.payload().downcast_ref::<&str>().is_some_and(|m| m.starts_with(EXPECTED)) {
                    previous(info);
                }
            }));
        });
    }

    #[test]
    fn runs_in_place_on_a_worker_and_moves_to_one_otherwise() {
        quiet_expected_panics();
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
        let panicked = run::<(), _>(|| panic!("expected by a test: boom")).unwrap_err();
        assert_eq!(panicked.code, ErrorCode::Engine);
        // In place too.
        let in_place =
            spawn(|| run::<(), _>(|| panic!("expected by a test: boom in place")).unwrap_err().code).expect("spawn").join().expect("join");
        assert_eq!(in_place, ErrorCode::Engine);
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
        REFUSE_SPAWN.with(|r| r.set(false));
        assert_eq!(leaked.load(Ordering::SeqCst), 0, "leaked, not freed on this thread");
    }
}
