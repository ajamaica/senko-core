//! Previews of definition and references locations in closed project files (Task 7a), read
//! by `LspHub::wait` after it has let go of the hub's lock (a location in an open file got its
//! preview from the buffer when the answer was shaped).
//!
//! Only project files are read, through the engine's confinement: the path must be one a
//! tool may touch (nothing in `.git`, `git::worktree::safe_path`), its folders are opened by
//! handle from the root without following a link (`confined`: a link anywhere on the way gives
//! no preview), and the file itself is opened without following a link and must be regular.
//! Bounded: at most `MAX_PREVIEW_FILES` files per answer, `MAX_PREVIEW_READ_BYTES` read from
//! each and `MAX_PREVIEW_TOTAL_BYTES` in all, lines cut at `MAX_PREVIEW_CHARS` characters; a
//! file with a NUL in what was read is binary (no preview).
//! A location that cannot be previewed keeps no `preview`; nothing else changes.

use super::results::preview_line;
use super::{ClientId, Event};
use crate::confined;
use crate::git::worktree::safe_path;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

/// Most closed files read for one answer's previews.
pub const MAX_PREVIEW_FILES: usize = 256;
/// Most bytes read from one file for previews (lines past it get none).
pub const MAX_PREVIEW_READ_BYTES: u64 = 1 << 20;
/// Most bytes read for one answer's previews in all (review m9).
pub const MAX_PREVIEW_TOTAL_BYTES: u64 = 8 << 20;

/// Fills in the previews of closed project files in every definition or references result of
/// `events`; `roots` is each answering client's project folder (canonical).
pub(crate) fn fill_previews(events: &mut [Event], roots: &BTreeMap<ClientId, PathBuf>) {
    for event in events {
        let Event::Result { client, result, .. } = event else {
            continue;
        };
        let Some(root) = roots.get(client) else {
            continue;
        };
        let Some(locations) = result.get_mut("locations").and_then(Value::as_array_mut) else {
            continue;
        };
        // The lines wanted, per file.
        let mut wanted: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
        for l in locations.iter() {
            if let (Some(path), None) = (l.get("path").and_then(Value::as_str), l.get("preview"))
                && let Some(line) = l["range"]["start"]["line"].as_u64()
            {
                wanted
                    .entry(path.to_string())
                    .or_default()
                    .insert(line as usize);
            }
        }
        let mut read: BTreeMap<String, BTreeMap<usize, String>> = BTreeMap::new();
        let mut budget = MAX_PREVIEW_TOTAL_BYTES;
        for (path, lines) in wanted.into_iter().take(MAX_PREVIEW_FILES) {
            if budget == 0 {
                break;
            }
            if let Some(found) = lines_of(root, &path, &lines, &mut budget) {
                read.insert(path, found);
            }
        }
        for l in locations.iter_mut() {
            let found = l
                .get("path")
                .and_then(Value::as_str)
                .and_then(|p| read.get(p));
            let line = l["range"]["start"]["line"].as_u64();
            if l.get("preview").is_none()
                && let (Some(found), Some(line)) = (found, line)
                && let Some(text) = found.get(&(line as usize))
                && let Some(map) = l.as_object_mut()
            {
                map.insert("preview".into(), Value::String(text.clone()));
            }
        }
    }
}

/// The previews of `lines` of project file `rel`, or `None` when it may not or cannot be read.
fn lines_of(
    root: &Path,
    rel: &str,
    lines: &BTreeSet<usize>,
    budget: &mut u64,
) -> Option<BTreeMap<usize, String>> {
    if !safe_path(rel) {
        return None;
    }
    // By folder handles, the file itself opened without following a link (review m9): a link
    // anywhere on the way gives no preview.
    let file = confined::entry(root, rel).ok()?.open().ok()?;
    let last = *lines.iter().next_back()?;
    let limit = MAX_PREVIEW_READ_BYTES.min(*budget);
    let mut reader = BufReader::new(file.take(limit));
    let mut out = BTreeMap::new();
    let mut buf = Vec::new();
    for n in 0..=last {
        buf.clear();
        let got = reader.read_until(b'\n', &mut buf).ok()?;
        *budget = budget.saturating_sub(got as u64);
        if got == 0 {
            break;
        }
        if buf.contains(&0) {
            return None;
        }
        // A line cut by the read limit is still shown (it is cut for display anyway).
        if lines.contains(&n) {
            let text = String::from_utf8_lossy(&buf);
            let text = text.trim_end_matches(['\n', '\r']);
            out.insert(n, preview_line(text));
        }
    }
    Some(out)
}
