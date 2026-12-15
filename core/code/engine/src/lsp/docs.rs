//! The hub's own record of the open buffers, so it can tell servers about them without ever
//! calling into the workspace: each buffer's path, language, revision and text (a rope, shared
//! with the buffer, so a copy costs nothing), and the changes made since the clients were last
//! told. The workspace's hooks write here under this table's own small lock, never the hub's,
//! so typing never waits for a server's bytes being parsed.
//!
//! Sync. There is at most one `didChange` per revision (ruled 2026-11-30): the revisions made
//! since the clients were last told are folded into one `didChange` whose `version` is the
//! latest revision and whose changes are every revision's, in order. Within a revision the
//! changes are incremental (UTF-16 ranges in the text before them, sent last-first so each range
//! is still valid when the server applies it) unless the revision inserted more than
//! `MAX_INCREMENTAL_BYTES`, touched more than `MAX_INCREMENTAL_SPANS` places, or more than
//! `MAX_PENDING_STEPS` revisions piled up between two sends: then the whole text goes. A text
//! larger than `MAX_SYNC_BYTES` is not opened on a server at all.
//!
//! Positions. Columns count UTF-16 units, as everywhere in the engine. Lines are split on `\n`
//! only, as the buffer splits them. A lone `\r` is a line break to a server but not to the
//! buffer, so a text that has one is not opened on a server at all (like an oversized one).

use super::Diagnostic;
use crate::workspace::Pos;
use lapce_xi_rope::Rope;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// A text larger than this is not opened on a language server (requests on it: `noServer`).
pub const MAX_SYNC_BYTES: usize = 4 << 20;
/// A revision that inserts more text than this is sent as the whole text.
pub const MAX_INCREMENTAL_BYTES: usize = 64 << 10;
/// A revision that changes more places than this is sent as the whole text.
pub const MAX_INCREMENTAL_SPANS: usize = 1_000;
/// More revisions than this waiting to be sent are sent as the whole text.
pub const MAX_PENDING_STEPS: usize = 64;

/// One place a revision changed: bytes `start..end` of the text before it became `text`.
#[derive(Debug, Clone)]
pub(crate) struct Span {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

/// What one revision did, as the buffer recorded it.
#[derive(Debug, Clone)]
pub(crate) enum Step {
    /// Sorted, non-overlapping spans in `old`, the text before the revision.
    Spans { old: Rope, spans: Vec<Span> },
    /// Too much to send piece by piece (or not known): the whole text goes.
    Full,
}

impl Step {
    /// A revision that replaced `ranges` (sorted byte ranges of `old`, with their new text).
    pub(crate) fn of(old: &Rope, ranges: &[(usize, usize, &str)]) -> Step {
        let bytes: usize = ranges.iter().map(|r| r.2.len()).sum();
        if bytes > MAX_INCREMENTAL_BYTES || ranges.len() > MAX_INCREMENTAL_SPANS {
            return Step::Full;
        }
        Step::Spans {
            old: old.clone(),
            spans: ranges
                .iter()
                .map(|&(start, end, text)| Span {
                    start,
                    end,
                    text: text.to_string(),
                })
                .collect(),
        }
    }
}

/// The number of lines in `rope` (newlines plus one).
pub(crate) fn line_count(rope: &Rope) -> usize {
    rope.line_of_offset(rope.len()) + 1
}

/// Line `line`'s text without its line ending; `None` past the last line.
pub(crate) fn line_text(rope: &Rope, line: usize) -> Option<String> {
    if line >= line_count(rope) {
        return None;
    }
    let start = rope.offset_of_line(line);
    let end = rope.offset_of_line(line + 1);
    let text = rope.slice_to_cow(start..end);
    let text = text.strip_suffix('\n').unwrap_or(&text);
    Some(text.strip_suffix('\r').unwrap_or(text).to_string())
}

/// The LSP position of byte `offset` (a character boundary) in `rope`.
pub(crate) fn pos_at(rope: &Rope, offset: usize) -> Pos {
    let offset = offset.min(rope.len());
    let line = rope.line_of_offset(offset);
    let start = rope.offset_of_line(line);
    let col = rope.slice_to_cow(start..offset).encode_utf16().count();
    Pos {
        line: line as u32,
        col: col.min(u32::MAX as usize) as u32,
    }
}

fn lsp_pos(p: Pos) -> Value {
    json!({"line": p.line, "character": p.col})
}

/// A `didChange`'s `contentChanges` for `steps`, applied in order to the text the server has;
/// `None` when the whole text must go.
pub(crate) fn content_changes(steps: &[Step]) -> Option<Vec<Value>> {
    let mut out = Vec::new();
    for step in steps {
        let Step::Spans { old, spans } = step else {
            return None;
        };
        // Last first: an earlier span's positions in `old` stay right after a later one changed.
        for span in spans.iter().rev() {
            let range = json!({"start": lsp_pos(pos_at(old, span.start)), "end": lsp_pos(pos_at(old, span.end))});
            out.push(json!({"range": range, "text": span.text}));
        }
    }
    Some(out)
}

/// The line edits `steps` made, last-first within each step, in order across steps:
/// `(first, last, delta)`: old lines `first..=last` were touched and the lines after `last`
/// moved by `delta`. `None` when not known (a full step).
pub(crate) fn line_edits(steps: &[Step]) -> Option<Vec<(u32, u32, i64)>> {
    let mut out = Vec::new();
    for step in steps {
        let Step::Spans { old, spans } = step else {
            return None;
        };
        for span in spans.iter().rev() {
            let first = old.line_of_offset(span.start.min(old.len()));
            let last = old.line_of_offset(span.end.min(old.len()));
            let delta = span.text.matches('\n').count() as i64 - (last - first) as i64;
            out.push((first as u32, last as u32, delta));
        }
    }
    Some(out)
}

/// Clamps a server's position into `rope`: `None` when its line is past the end; a column past
/// the line becomes the line's end, one inside a surrogate pair the pair's start.
pub(crate) fn clamp_pos(rope: &Rope, p: Pos) -> Option<Pos> {
    let line = line_text(rope, p.line as usize)?;
    let mut units = 0u32;
    for ch in line.chars() {
        let next = units + ch.len_utf16() as u32;
        if next > p.col {
            return Some(Pos {
                line: p.line,
                col: units,
            });
        }
        units = next;
    }
    Some(Pos {
        line: p.line,
        col: units,
    })
}

/// Clamps a diagnostic into `rope`; `false` when it must be dropped (it starts past the end).
pub(crate) fn clamp(d: &mut Diagnostic, rope: &Rope) -> bool {
    let Some(start) = clamp_pos(rope, d.start) else {
        return false;
    };
    let last = (line_count(rope) - 1) as u32;
    let end = if d.end.line > last {
        Pos {
            line: last,
            col: u32::MAX,
        }
    } else {
        d.end
    };
    let end = clamp_pos(rope, end).unwrap_or(start);
    d.start = start;
    d.end = if (end.line, end.col) < (start.line, start.col) {
        start
    } else {
        end
    };
    true
}

/// One open buffer, as the hub knows it.
#[derive(Debug, Clone)]
pub(crate) struct Doc {
    pub rel: String,
    /// The LSP language id (`python`).
    pub language: &'static str,
    pub version: u64,
    pub text: Rope,
    /// The version the clients were last told about; `steps` lead from it to `version`.
    base: u64,
    steps: Vec<Step>,
    /// The changes since `base` are not known piece by piece.
    full: bool,
    /// Saves recorded (no `didSave` is sent: see `client.rs`; the count is the seam).
    pub saves: u64,
    /// The text has a `\r` not followed by `\n` (set by the hub when it takes the change in).
    pub lone_cr: bool,
}

/// What `take` hands the hub for one buffer.
#[derive(Debug, Clone)]
pub(crate) struct Taken {
    pub buffer: u64,
    pub doc: Doc,
    /// The version the clients had; `None` in `steps` means the whole text must go.
    pub base: u64,
    pub steps: Option<Vec<Step>>,
}

/// The table the workspace's hooks write (see the module doc).
#[derive(Debug, Default)]
pub(crate) struct Docs {
    map: BTreeMap<u64, Doc>,
    /// Moves on every change.
    pub generation: u64,
    /// Some client is not stopped: keep the changes piece by piece. Otherwise only the latest
    /// text matters.
    pub live: bool,
}

impl Docs {
    pub(crate) fn opened(
        &mut self,
        buffer: u64,
        rel: String,
        language: &'static str,
        version: u64,
        text: Rope,
    ) {
        let doc = Doc {
            rel,
            language,
            version,
            text,
            base: version,
            steps: Vec::new(),
            full: false,
            saves: 0,
            lone_cr: false,
        };
        self.map.insert(buffer, doc);
        self.generation += 1;
    }

    pub(crate) fn changed(&mut self, buffer: u64, version: u64, text: Rope, steps: Vec<Step>) {
        let live = self.live;
        let Some(d) = self.map.get_mut(&buffer) else {
            return;
        };
        d.version = version;
        d.text = text;
        if !live
            || d.full
            || d.steps.len() + steps.len() > MAX_PENDING_STEPS
            || steps.iter().any(|s| matches!(s, Step::Full))
        {
            d.full = true;
            d.steps.clear();
        } else {
            d.steps.extend(steps);
        }
        self.generation += 1;
    }

    pub(crate) fn saved(&mut self, buffer: u64) {
        if let Some(d) = self.map.get_mut(&buffer) {
            d.saves += 1;
            self.generation += 1;
        }
    }

    pub(crate) fn moved(&mut self, buffer: u64, rel: String, language: &'static str) {
        if let Some(d) = self.map.get_mut(&buffer) {
            d.rel = rel;
            d.language = language;
            self.generation += 1;
        }
    }

    pub(crate) fn closed(&mut self, buffer: u64) {
        if self.map.remove(&buffer).is_some() {
            self.generation += 1;
        }
    }

    /// Every open buffer's version now.
    pub(crate) fn versions(&self) -> BTreeMap<u64, u64> {
        self.map.iter().map(|(b, d)| (*b, d.version)).collect()
    }

    /// Every buffer with the changes since the last `take`; from now on the clients are taken
    /// to know the current versions.
    pub(crate) fn take(&mut self) -> Vec<Taken> {
        self.map
            .iter_mut()
            .map(|(&buffer, d)| {
                let steps = if d.full {
                    None
                } else {
                    Some(std::mem::take(&mut d.steps))
                };
                let base = d.base;
                d.base = d.version;
                d.full = false;
                d.steps.clear();
                Taken {
                    buffer,
                    doc: d.clone(),
                    base,
                    steps,
                }
            })
            .collect()
    }
}

/// The open buffers as of the hub's last `take`, by buffer and by path.
#[derive(Debug, Default)]
pub(crate) struct Mirror {
    pub generation: Option<u64>,
    pub docs: BTreeMap<u64, Doc>,
    pub by_path: BTreeMap<String, u64>,
}

impl Mirror {
    pub(crate) fn by_path(&self, rel: &str) -> Option<&Doc> {
        self.by_path.get(rel).and_then(|b| self.docs.get(b))
    }
}

/// Whether `rope` has a `\r` not followed by `\n`.
pub(crate) fn has_lone_cr(rope: &Rope) -> bool {
    let mut after_cr = false;
    for chunk in rope.iter_chunks(..) {
        for &b in chunk.as_bytes() {
            if after_cr && b != b'\n' {
                return true;
            }
            after_cr = b == b'\r';
        }
    }
    after_cr
}

/// Whether `steps` may have brought a lone `\r` in. The buffer writes every line break of
/// loaded and inserted text in its own line ending, and positions never fall between a `\r`
/// and its `\n`, so only inserted text could (and today never does): a span whose text has a
/// `\r` not followed by `\n` inside that text (or ends with one). A CRLF line break typed in a
/// CRLF file is not one, so Enter costs no scan of the whole text. A step not known piece by
/// piece is checked by its whole text.
pub(crate) fn touches_cr(steps: Option<&[Step]>) -> bool {
    let Some(steps) = steps else {
        return true;
    };
    steps.iter().any(|step| match step {
        Step::Full => true,
        Step::Spans { spans, .. } => spans.iter().any(|s| {
            let b = s.text.as_bytes();
            b.iter()
                .enumerate()
                .any(|(i, &c)| c == b'\r' && b.get(i + 1) != Some(&b'\n'))
        }),
    })
}

/// Two takes not yet sent, as one: each buffer's steps from the earlier take's base to the
/// later take's version, in order (`None`, the whole text, if either is). Buffers the later
/// take no longer has are closed; buffers only in it are new.
pub(crate) fn merge(earlier: Vec<Taken>, later: Vec<Taken>) -> Vec<Taken> {
    let mut earlier: BTreeMap<u64, Taken> = earlier.into_iter().map(|t| (t.buffer, t)).collect();
    later
        .into_iter()
        .map(|mut t| {
            if let Some(e) = earlier.remove(&t.buffer)
                && e.doc.version == t.base
            {
                t.base = e.base;
                t.steps = match (e.steps, t.steps) {
                    (Some(mut a), Some(b)) if a.len() + b.len() <= MAX_PENDING_STEPS => {
                        a.extend(b);
                        Some(a)
                    }
                    _ => None,
                };
            }
            t
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(text: &str) -> Step {
        Step::of(&Rope::from("x\r\ny\r\n"), &[(3, 3, text)])
    }

    /// Typing Enter in a CRLF file inserts `\r\n`: no scan of the whole text. Only a `\r` that
    /// is not followed by `\n` in the inserted text (or ends it) asks for one.
    #[test]
    fn crlf_line_breaks_need_no_scan() {
        assert!(!touches_cr(Some(&[step("\r\n")])));
        assert!(!touches_cr(Some(&[step("a\r\n  b"), step("")])));
        assert!(touches_cr(Some(&[step("a\rb")])));
        assert!(touches_cr(Some(&[step("\r\n\r")])));
        assert!(touches_cr(Some(&[Step::Full])));
        assert!(touches_cr(None));
    }
}
