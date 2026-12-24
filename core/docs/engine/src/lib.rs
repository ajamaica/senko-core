//! Senko's mobile wrapper over the pinned WordCraft engine (Docs, design §7).
//! One `DocsDocument` per open file. Call it from one thread at a time; it runs WordCraft on a
//! 16 MiB [`worker`] (in place when the caller is one).
#![forbid(unsafe_code)]

pub mod agent;
pub mod ai;
pub mod commands;
pub mod display;
pub mod document;
pub mod editor;
pub mod error;
pub mod fontneeds;
pub mod fonts;
pub mod policy;
pub mod worker;

pub use document::{Command, DocsDocument, HitRequest, PageOutput, PageRequest, SaveOutput};
pub use error::{Error, ErrorCode, Reason, Result};

/// The WordCraft commit this engine is built and tested against.
pub const WORDCRAFT_REV: &str = "e059dd7ec2d5477a367195d7789ad085a39a8368";

#[cfg(test)]
mod tests {
    /// `WORDCRAFT_REV` picks which WordCraft commit `deps/prepare_wordcraft_patched.sh` checks
    /// out and patches, so it must be the commit the workspace pins. Every WordCraft crate in the
    /// lock comes from the patched tree (no git source left), never from the pin directly.
    #[test]
    fn wordcraft_rev_matches_the_workspace_pin() {
        let manifest = include_str!("../../../Cargo.toml");
        let pins: Vec<&str> = manifest.lines().filter(|l| l.contains("wordcraft.git")).collect();
        assert_eq!(pins.len(), 7, "the seven WordCraft crates in Cargo.toml");
        let rev = format!("rev = \"{}\"", super::WORDCRAFT_REV);
        for line in pins {
            assert!(line.contains(&rev), "Cargo.toml pins another commit than WORDCRAFT_REV: {line}");
        }
        let patched: Vec<&str> = manifest.lines().filter(|l| l.contains("deps/.cache/wordcraft-patched/crates/")).collect();
        assert_eq!(patched.len(), 10, "the ten WordCraft crates in the build, all from the patched tree");
        let lock = include_str!("../../../Cargo.lock");
        assert!(!lock.contains("wordcraft.git"), "Cargo.lock takes a WordCraft crate from git, not from the patched tree");
        assert_eq!(lock.matches("name = \"wordcraft-").count(), 10, "Cargo.lock holds the ten WordCraft crates once each");
    }
}
