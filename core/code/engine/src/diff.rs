//! Line diffs of two texts, for Senko's edit cards (`SE_TEXT_DIFF`). Myers through `similar`;
//! line ends are normalized for the diff only, and lines never carry their endings.

use serde::Serialize;
use similar::{Algorithm, DiffOp, TextDiff as Similar};
use std::time::{Duration, Instant};

/// Larger inputs (either side) are not diffed: `truncated`, no hunks.
pub const MAX_DIFF_BYTES: usize = 2 << 20;
/// Hunks kept; past this the answer is `truncated` (the counts still cover the whole diff).
pub const MAX_DIFF_HUNKS: usize = 200;
/// Context lines asked for above this are capped here.
pub const MAX_DIFF_CONTEXT: u32 = 10;
/// Past this the diff gives up on a minimal answer and finishes with a coarser one.
const DIFF_TIMEOUT: Duration = Duration::from_millis(500);

/// One change, with up to `context` unchanged lines on each side. `old_start`/`new_start` are the
/// 0-based lines where `old` starts in the old text and `new` in the new one. Changes closer than
/// twice the context share one hunk, so `old`/`new` can hold unchanged lines between them, and
/// no two hunks share a line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hunk {
    pub old_start: u32,
    pub new_start: u32,
    pub old: Vec<String>,
    pub new: Vec<String>,
    pub before: Vec<String>,
    pub after: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TextDiff {
    pub hunks: Vec<Hunk>,
    /// Lines inserted and deleted over the whole diff (a changed line counts once in each).
    /// When `truncated` because the diff hit its time limit, the hunks and counts are a coarse
    /// (larger) answer.
    pub added: u32,
    pub removed: u32,
    pub truncated: bool,
}

fn normalized(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains('\r') {
        text.replace("\r\n", "\n").into()
    } else {
        text.into()
    }
}

fn line(s: &str) -> String {
    s.strip_suffix('\n').unwrap_or(s).to_string()
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

pub fn diff_text(old: &str, new: &str, context: u32) -> TextDiff {
    if old.len() > MAX_DIFF_BYTES || new.len() > MAX_DIFF_BYTES {
        return TextDiff {
            hunks: Vec::new(),
            added: 0,
            removed: 0,
            truncated: true,
        };
    }
    let context = context.min(MAX_DIFF_CONTEXT) as usize;
    let (old, new) = (normalized(old), normalized(new));
    let started = Instant::now();
    let diff = Similar::configure()
        .algorithm(Algorithm::Myers)
        .timeout(DIFF_TIMEOUT)
        .diff_lines(old.as_ref(), new.as_ref());
    let (old_lines, new_lines) = (diff.old_slices(), diff.new_slices());
    let (mut added, mut removed) = (0usize, 0usize);
    for op in diff.ops() {
        let (_, old_range, new_range) = op.as_tag_tuple();
        if !matches!(op, DiffOp::Equal { .. }) {
            removed += old_range.len();
            added += new_range.len();
        }
    }
    let groups = diff.grouped_ops(context);
    // Past the deadline the diff is coarse (fewer, larger hunks; counts too high): say so.
    let truncated = groups.len() > MAX_DIFF_HUNKS || started.elapsed() >= DIFF_TIMEOUT;
    let hunks = groups
        .iter()
        .take(MAX_DIFF_HUNKS)
        .filter_map(|group| {
            // Leading and trailing Equal ops are the context; the rest is the change.
            let changed: Vec<&DiffOp> = group
                .iter()
                .filter(|op| !matches!(op, DiffOp::Equal { .. }))
                .collect();
            let (first, last) = (changed.first()?, changed.last()?);
            let old_start = first.old_range().start;
            let new_start = first.new_range().start;
            let old_end = last.old_range().end;
            let new_end = last.new_range().end;
            let take = |lines: &[&str], range: std::ops::Range<usize>| -> Vec<String> {
                lines[range].iter().map(|s| line(s)).collect()
            };
            let before_start = old_start.saturating_sub(context);
            let after_end = (old_end + context).min(old_lines.len());
            Some(Hunk {
                old_start: count(old_start),
                new_start: count(new_start),
                old: take(old_lines, old_start..old_end),
                new: take(new_lines, new_start..new_end),
                before: take(old_lines, before_start..old_start),
                after: take(old_lines, old_end..after_end),
            })
        })
        .collect();
    TextDiff {
        hunks,
        added: count(added),
        removed: count(removed),
        truncated,
    }
}
