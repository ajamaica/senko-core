//! Test hook for the engine's slow steps. A test names what a thread does when it reaches one
//! (wait at a barrier, signal another thread), which makes tests of calls that overlap
//! deterministic without sleeps. Nothing is installed outside tests; a step then costs one
//! thread-local read.

use std::cell::RefCell;

type Hook = Box<dyn FnMut(&'static str)>;

thread_local! {
    static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
}

/// Test hook: `hook` runs on this thread at each named step, before the step's work:
/// `"load"` (a file is read to open it), `"save"` (a save writes its file), `"save-temp"`
/// (a save or copy has written its temporary file and is about to rename it), `"saved"` (a
/// save has renamed its file and not yet recorded it), `"save-turn"` (the bridge: a save is
/// about to wait for its turn), `"scan"` (a
/// rescan reads a folder), `"find"` (an in-file find starts), `"copy"` (a copy of a buffer
/// is written) and `"search"` (a project search opens a file). `None` removes it.
#[doc(hidden)]
pub fn __set_hook(hook: Option<Hook>) {
    HOOK.with(|h| *h.borrow_mut() = hook);
}

/// For the bridge's own steps.
#[doc(hidden)]
pub fn __at(step: &'static str) {
    at(step);
}

pub(crate) fn at(step: &'static str) {
    HOOK.with(|h| {
        // A hook that reaches a step itself is not run again inside itself.
        if let Ok(mut hook) = h.try_borrow_mut()
            && let Some(hook) = hook.as_mut()
        {
            hook(step);
        }
    });
}
