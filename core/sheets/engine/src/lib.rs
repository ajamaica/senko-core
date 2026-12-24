//! Senko's mobile wrapper over the pinned GridCraft engine.
//! One `SheetsWorkbook` per open file. Call it from one thread at a time; it runs GridCraft on a
//! 16 MiB [`worker`] (in place when the caller is one).
#![forbid(unsafe_code)]

pub mod agent;
pub mod autorows;
pub mod charts;
pub mod commands;
pub mod error;
pub mod layout;
pub mod locale;
pub mod names;
pub mod numfmt;
pub mod params;
pub mod pdf;
pub mod pivots;
pub mod policy;
pub mod series;
mod stored;
pub mod style;
pub mod tools;
pub mod viewport;
pub mod warnings;
pub mod workbook;
pub mod worker;

pub use error::{Error, ErrorCode, Reason, Result};
pub use locale::SheetLocale;
pub use warnings::{Effect, Warning};
pub use workbook::{Command, SaveOutput, SheetsWorkbook};

/// The GridCraft commit this engine is built and tested against.
pub const GRIDCRAFT_REV: &str = "fc9fd456b70041e7beced6d295085b83349c3ea3";

#[cfg(test)]
mod tests {
    /// `GRIDCRAFT_REV` picks which GridCraft commit `deps/prepare_gridcraft_patched.sh` checks
    /// out and patches, so it must be the commit the workspace pins. Every GridCraft crate in the
    /// lock comes from the patched tree (no git source left), never from the pin directly.
    #[test]
    fn gridcraft_rev_matches_the_workspace_pin() {
        let manifest = include_str!("../../../Cargo.toml");
        let pins: Vec<&str> = manifest.lines().filter(|l| l.contains("gridcraft.git")).collect();
        assert_eq!(pins.len(), 9, "the nine GridCraft crates in Cargo.toml");
        let rev = format!("rev = \"{}\"", super::GRIDCRAFT_REV);
        for line in pins {
            assert!(line.contains(&rev), "Cargo.toml pins another commit than GRIDCRAFT_REV: {line}");
        }
        let patched: Vec<&str> = manifest.lines().filter(|l| l.contains("deps/.cache/gridcraft-patched/crates/")).collect();
        assert_eq!(patched.len(), 11, "the eleven GridCraft crates in the build, all from the patched tree");
        let lock = include_str!("../../../Cargo.lock");
        assert!(!lock.contains("gridcraft.git"), "Cargo.lock takes a GridCraft crate from git, not from the patched tree");
        assert_eq!(lock.matches("name = \"gridcraft-").count(), 11, "Cargo.lock holds the eleven GridCraft crates once each");
    }
}
