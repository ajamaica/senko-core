//! Senko Code engine: text buffers, edits, revisions and undo over a project folder, built on the
//! forked Lapce editing core (see `../vendor/lapce/UPSTREAM.md`). A `Workspace` is used by one
//! thread at a time; the slow steps (reading a file to open it, writing a save, reading folders
//! for a rescan, finding in a buffer, searching the project) are split off so they can run
//! without it: see `ProjectSearch`, `SaveTicket` and `TextSnapshot`. Positions are `{line, col}` with `col` in UTF-16 code units.
#![forbid(unsafe_code)]

pub(crate) mod buffer;
pub mod clone;
pub mod commands;
pub(crate) mod confined;
pub mod diff;
pub mod fallback;
pub mod git;
pub mod hooks;
pub mod languages;
pub mod lsp;
pub(crate) mod paths;
pub mod policy;
pub mod progress;
pub mod project;
pub mod remote;
pub mod search;
pub mod suggest;
pub mod syntax;
pub(crate) mod visible;
pub mod workspace;
