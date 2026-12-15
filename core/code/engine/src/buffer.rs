// Modified by Senko: adapted from lapce-proxy/src/buffer.rs (Lapce, Apache-2.0, pin
// f66ffaa95387794205c35864517de70958b9ea8d). The LSP and RPC types are gone; loading detects
// the text encoding and classifies binary or oversized files; saving is atomic and checks for
// changes made on disk. See vendor/lapce/UPSTREAM.md.

use crate::workspace::{
    Code, Error, FileKind, MAX_EDIT_BYTES, MAX_LINE_BYTES, MAX_TEXT_BYTES, Origin, Pos,
    ReadOnlyReason, TextEdit,
};
use crate::{
    commands::{LineChange, line_change_of},
    languages::{Language, language_for},
    lsp::docs::{MAX_INCREMENTAL_BYTES, MAX_PENDING_STEPS, Step},
    syntax::{
        SyntaxState,
        edit::{input_edits, point_at_offset},
    },
};
use floem_editor_core::{
    buffer::{
        Buffer,
        rope_text::{RopeText, RopeTextRef},
    },
    editor::EditType,
    line_ending::LineEnding,
    selection::Selection,
};
use lapce_xi_rope::{Rope, RopeDelta};
use std::{
    borrow::Cow,
    cell::Cell,
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};

/// Files above this are refused outright; between `MAX_TEXT_BYTES` and this they open read-only.
const HARD_MAX_BYTES: u64 = 64 << 20;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Enc {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    Legacy(&'static encoding_rs::Encoding),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Stamp {
    mtime: Option<SystemTime>,
    len: u64,
}

impl Stamp {
    pub(crate) fn new(mtime: Option<SystemTime>, len: u64) -> Stamp {
        Stamp { mtime, len }
    }

    /// When the file was last modified, if the system says.
    pub(crate) fn modified(&self) -> Option<SystemTime> {
        self.mtime
    }
}

pub(crate) fn stamp_of(path: &Path) -> Option<Stamp> {
    let m = fs::metadata(path).ok()?;
    Some(Stamp {
        mtime: m.modified().ok(),
        len: m.len(),
    })
}

/// Reads the project file `rel` (relative to the canonical `root`) by folder handles, the file
/// itself opened without following a link (`confined`): a link on the way is `linkInPath`, a
/// path in `.git` `badPath`, and nothing is read. Its stamp is the opened file's.
pub(crate) fn load_at(root: &Path, rel: &str) -> Result<(Loaded, Option<Stamp>), Error> {
    crate::hooks::at("load");
    let file = crate::confined::entry(root, rel)?.open()?;
    let meta = file.metadata().map_err(io)?;
    if meta.len() > HARD_MAX_BYTES {
        return Err(Error::Limit(format!("file is {} bytes", meta.len())));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(HARD_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(io)?;
    let stamp = Stamp {
        mtime: meta.modified().ok(),
        len: meta.len(),
    };
    Ok((decode_bytes(bytes), Some(stamp)))
}

fn io(e: std::io::Error) -> Error {
    Error::Io(e.to_string())
}

pub(crate) struct Loaded {
    pub kind: FileKind,
    pub text: String,
    pub enc: Enc,
}

/// `text` with every line break (`\r\n`, `\n` or a lone `\r`) written as `le`, as floem's
/// `Buffer::edit` writes inserted text.
pub(crate) fn normalize_line_endings(le: LineEnding, text: &str) -> Cow<'_, str> {
    if !text.contains(['\r', '\n']) {
        return Cow::Borrowed(text);
    }
    Cow::Owned(String::from(le.normalize(&Rope::from(text))))
}

/// A file's bytes decoded: the encoding sniffed (UTF-8, with a BOM, UTF-16 by its BOM, else
/// Windows-1252), binary (a NUL outside UTF-16) and read-only (too large, a line too long)
/// told apart. Files are read by `load_at` (`confined`).
pub(crate) fn decode_bytes(bytes: Vec<u8>) -> Loaded {
    let size = bytes.len() as u64;
    let binary = || Loaded {
        kind: FileKind::Binary,
        text: String::new(),
        enc: Enc::Utf8,
    };
    let (text, enc) = if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        let le = bytes[0] == 0xFF;
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| {
                if le {
                    u16::from_le_bytes([c[0], c[1]])
                } else {
                    u16::from_be_bytes([c[0], c[1]])
                }
            })
            .collect();
        match String::from_utf16(&units) {
            Ok(s) if bytes.len().is_multiple_of(2) => {
                (s, if le { Enc::Utf16Le } else { Enc::Utf16Be })
            }
            _ => return binary(),
        }
    } else {
        if bytes.contains(&0) {
            return binary();
        }
        let (body, bom) = match bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
            Some(rest) => (rest, true),
            None => (&bytes[..], false),
        };
        match std::str::from_utf8(body) {
            Ok(s) => (s.to_string(), if bom { Enc::Utf8Bom } else { Enc::Utf8 }),
            Err(_) => {
                let (s, _, _) = encoding_rs::WINDOWS_1252.decode(&bytes);
                (s.into_owned(), Enc::Legacy(encoding_rs::WINDOWS_1252))
            }
        }
    };
    let kind = if size > MAX_TEXT_BYTES {
        FileKind::ReadOnly {
            reason: ReadOnlyReason::TooLarge,
        }
    } else if text.split('\n').any(|l| l.len() > MAX_LINE_BYTES) {
        FileKind::ReadOnly {
            reason: ReadOnlyReason::LongLine,
        }
    } else {
        FileKind::Text
    };
    Loaded { kind, text, enc }
}

pub(crate) fn encode(text: &str, enc: Enc) -> Result<Vec<u8>, Error> {
    Ok(match enc {
        Enc::Utf8 => text.as_bytes().to_vec(),
        Enc::Utf8Bom => {
            let mut v = vec![0xEF, 0xBB, 0xBF];
            v.extend_from_slice(text.as_bytes());
            v
        }
        Enc::Utf16Le | Enc::Utf16Be => {
            let le = enc == Enc::Utf16Le;
            let mut v = if le {
                vec![0xFF, 0xFE]
            } else {
                vec![0xFE, 0xFF]
            };
            for u in text.encode_utf16() {
                v.extend_from_slice(&if le { u.to_le_bytes() } else { u.to_be_bytes() });
            }
            v
        }
        Enc::Legacy(e) => {
            let (out, _, bad) = e.encode(text);
            if bad {
                return Err(Error::refused(
                    Code::Unencodable,
                    format!("text has characters {} cannot hold", e.name()),
                ));
            }
            out.into_owned()
        }
    })
}

/// A save's temporary file is `.<name>.senko-save-<pid>-<n>` next to the file.
pub(crate) const SAVE_TEMP: &str = ".senko-save-";
/// Save temporaries older than this were left by a process that died; opening the file
/// removes them. A younger one may be a save running now (another project, another process).
const SAVE_TEMP_STALE: Duration = Duration::from_secs(3600);
static NEXT_SAVE: AtomicU64 = AtomicU64::new(0);

/// Whether `entry` is a save's temporary file for the file named `name` in the same folder.
pub(crate) fn is_save_temp(entry: &std::ffi::OsStr, name: &std::ffi::OsStr) -> bool {
    let prefix = format!(".{}{SAVE_TEMP}", name.to_string_lossy());
    entry.to_string_lossy().starts_with(&prefix)
}

/// Removes the save temporaries of project file `rel` (see `SAVE_TEMP`) older than
/// `SAVE_TEMP_STALE`, in its folder reached by handles (`confined`: never through a link).
/// Errors are ignored: it is housekeeping.
fn sweep_save_temps(root: &Path, rel: &str) {
    let (folder, name) = match rel.rsplit_once('/') {
        Some((folder, name)) => (folder, name),
        None => ("", rel),
    };
    let prefix = format!(".{name}{SAVE_TEMP}");
    let Ok(Some(dir)) = crate::confined::folder(root, folder) else {
        return;
    };
    let Ok(entries) = crate::confined::listing(&dir) else {
        return;
    };
    for entry in entries {
        let old = entry.is_file()
            && entry.name.starts_with(&prefix)
            && entry
                .modified()
                .and_then(|m| m.elapsed().ok())
                .is_some_and(|age| age > SAVE_TEMP_STALE);
        if old {
            let _ = crate::confined::remove_in(&dir, &entry.name);
        }
    }
}

/// Writes a file by its path: a temporary file beside it, flushed, then renamed over it; on a
/// failure the old file is untouched and the temporary removed. Only for files outside the
/// project (a copy into the recovery folder); project files are written through `confined`.
pub(crate) fn save_atomic_with(
    path: &Path,
    write: impl FnOnce(&mut File) -> std::io::Result<()>,
) -> Result<(), Error> {
    let dir = path
        .parent()
        .ok_or_else(|| Error::refused(Code::BadPath, "no parent folder"))?;
    let name = path
        .file_name()
        .ok_or_else(|| Error::refused(Code::BadPath, "no file name"))?
        .to_string_lossy();
    let n = NEXT_SAVE.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{name}{SAVE_TEMP}{}-{n}", std::process::id()));
    let result = (|| {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        write(&mut f)?;
        f.sync_all()?;
        crate::hooks::at("save-temp");
        if let Ok(m) = fs::metadata(path) {
            fs::set_permissions(&tmp, m.permissions())?;
        }
        fs::rename(&tmp, path)
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(io(e));
    }
    Ok(())
}

/// The language for a file named `rel` whose first line is `first`. A shebang is short, so only
/// the first 256 bytes of the line reach the matcher, cut at a character boundary.
fn language_of(rel: &str, first: &str) -> Language {
    let cut = (0..=first.len().min(256))
        .rev()
        .find(|&i| first.is_char_boundary(i))
        .unwrap_or(0);
    language_for(rel, &first[..cut])
}

fn strip_eol(s: &str) -> &str {
    s.strip_suffix("\r\n")
        .or_else(|| s.strip_suffix('\n'))
        .unwrap_or(s)
}

pub(crate) struct DocBuffer {
    pub path: PathBuf,
    pub rel: String,
    pub kind: FileKind,
    pub enc: Enc,
    pub(crate) inner: Buffer,
    revision: u64,
    stamp: Option<Stamp>,
    /// Set when a panic was caught while this buffer was being changed; it must be reopened.
    pub poisoned: bool,
    pub lang: Language,
    pub(crate) syntax: Mutex<SyntaxState>,
    /// The typing run the last edit belonged to, if it was typing: the next keystroke joins its
    /// undo step only when it continues it (see `Typing`).
    pub(crate) typing: Option<Typing>,
    /// Held by each save of this buffer that is under way (`SaveTicket`).
    busy: Arc<()>,
    /// The text of the last save, when that save finished after the buffer had moved on to a
    /// newer revision. floem can only mark the current revision pristine, never a past one,
    /// so from then on "unsaved" is decided by comparing the text with this one, until a save
    /// of the current revision.
    saved_text: Option<Rope>,
    /// `dirty()` against `saved_text`, remembered for one revision.
    dirty_at: Cell<Option<(u64, bool)>>,
    /// What each revision since the workspace last looked did, for the language servers
    /// (`Workspace::with_buf` hands them to the hub). A rope copy costs nothing.
    pub(crate) steps: Vec<Step>,
    /// When the workspace last opened or changed this buffer (its own counter, larger is more
    /// recent): the no-server word completion reads the most recent buffers first.
    pub(crate) used: u64,
}

/// Whether two ropes hold the same bytes.
fn same_text(a: &Rope, b: &Rope) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut theirs = b.iter_chunks(..).map(str::as_bytes);
    let mut rest: &[u8] = &[];
    for chunk in a.iter_chunks(..) {
        let mut mine = chunk.as_bytes();
        while !mine.is_empty() {
            if rest.is_empty() {
                match theirs.next() {
                    Some(next) => rest = next,
                    None => return false,
                }
                continue;
            }
            let n = mine.len().min(rest.len());
            if mine[..n] != rest[..n] {
                return false;
            }
            mine = &mine[n..];
            rest = &rest[n..];
        }
    }
    true
}

/// What an edit, undo or redo did: the new revision, a caret (byte offset in the new text)
/// after each change, and the lines that changed.
pub(crate) struct Applied {
    pub revision: u64,
    pub carets: Vec<usize>,
    pub changed: Option<LineChange>,
}

/// What a save writes, taken from the buffer in one step so the file can be written without
/// the workspace: see `Workspace::save_begin`.
pub(crate) struct SaveSnapshot {
    pub revision: u64,
    pub text: Rope,
    pub enc: Enc,
    pub path: PathBuf,
    pub rel: String,
    pub stamp: Option<Stamp>,
    /// Keeps the buffer marked as being saved for as long as this lives.
    pub busy: Arc<()>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TypingKind {
    Insert,
    DeleteBackward,
    DeleteForward,
    /// A one-grapheme delete through `edit`, whose direction the next delete decides.
    DeleteAny,
}

/// One grapheme cluster, with no line break: what a single keystroke types.
pub(crate) fn is_one_grapheme(text: &str) -> bool {
    if text.is_empty() || text.len() > 64 || text.contains(['\r', '\n']) {
        return false;
    }
    let rope = Rope::from(text);
    let t = RopeTextRef::new(&rope);
    t.next_grapheme_offset(0, 1, text.len()) == text.len()
}

/// Undo grouping for typing. floem joins every consecutive `InsertChars` (or `Delete`) edit into
/// one undo step, without limit. Senko joins a keystroke to the step before it only when the
/// last edit was the same kind of typing, every selection is a caret exactly where that edit
/// left it, and (for inserts) it does not start a word after whitespace. Anything else (another
/// command, a Senko edit, undo/redo, a moved caret, a newline) starts a new step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Typing {
    pub kind: TypingKind,
    /// Caret byte offsets after the last typing edit, in order.
    pub carets: Vec<usize>,
    /// The last inserted character was whitespace.
    pub after_space: bool,
}

impl Typing {
    /// Whether a keystroke of `kind` with these carets (before it) continues this run.
    pub fn continues(&self, kind: TypingKind, carets: &[usize], starts_with_space: bool) -> bool {
        let same =
            self.kind == kind || (self.kind == TypingKind::DeleteAny && kind != TypingKind::Insert);
        same && self.carets == carets
            && !(kind == TypingKind::Insert && self.after_space && !starts_with_space)
    }
}

impl DocBuffer {
    /// Opens project file `rel` (at `path`, under the canonical `root`), read by folder handles
    /// (`load_at`): a folder swapped for a link since `path` was resolved loads nothing.
    pub fn open(root: &Path, path: PathBuf, rel: String) -> Result<Self, Error> {
        let (loaded, stamp) = load_at(root, &rel)?;
        sweep_save_temps(root, &rel);
        let lang = if loaded.kind == FileKind::Binary {
            Language::Plain
        } else {
            language_of(&rel, loaded.text.lines().next().unwrap_or(""))
        };
        Ok(Self {
            path,
            rel,
            kind: loaded.kind,
            enc: loaded.enc,
            inner: Buffer::new(loaded.text.as_str()),
            revision: 0,
            stamp,
            poisoned: false,
            lang,
            syntax: Mutex::new(SyntaxState::default()),
            typing: None,
            busy: Arc::new(()),
            saved_text: None,
            dirty_at: Cell::new(None),
            steps: Vec::new(),
            used: 0,
        })
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// After a rename: the language of the new name (and the first line), with the syntax
    /// state started over when it changed.
    pub(crate) fn relabel(&mut self) {
        if self.kind == FileKind::Binary {
            return;
        }
        let first = self.inner.line_content(0);
        let lang = language_of(&self.rel, strip_eol(&first));
        if lang != self.lang {
            self.lang = lang;
            *self.syntax_mut() = SyntaxState::default();
        }
    }

    pub fn dirty(&self) -> bool {
        let Some(saved) = &self.saved_text else {
            return !self.inner.is_pristine();
        };
        if let Some((rev, dirty)) = self.dirty_at.get()
            && rev == self.revision
        {
            return dirty;
        }
        let dirty = !same_text(saved, self.inner.text());
        self.dirty_at.set(Some((self.revision, dirty)));
        dirty
    }

    /// A save of this buffer is under way.
    pub(crate) fn saving(&self) -> bool {
        Arc::strong_count(&self.busy) > 1
    }

    /// The buffer's text, shared with it (a rope copy costs nothing).
    pub(crate) fn rope(&self) -> Rope {
        self.inner.text().clone()
    }

    pub fn line_count(&self) -> u32 {
        if self.kind == FileKind::Binary {
            0
        } else {
            self.inner.num_lines() as u32
        }
    }

    pub fn line_ending(&self) -> &'static str {
        match self.inner.line_ending() {
            LineEnding::CrLf => "\r\n",
            LineEnding::Lf => "\n",
        }
    }

    pub fn check_revision(&self, expected: u64) -> Result<(), Error> {
        if expected != self.revision {
            return Err(Error::Stale {
                expected,
                actual: self.revision,
            });
        }
        Ok(())
    }

    pub(crate) fn require_text(&self) -> Result<(), Error> {
        match &self.kind {
            FileKind::Text => Ok(()),
            FileKind::ReadOnly { reason } => Err(Error::refused(
                Code::ReadOnly,
                format!("buffer is read-only: {}", reason.text()),
            )),
            FileKind::Binary => Err(Error::refused(Code::Binary, "buffer is binary")),
        }
    }

    /// `count` lines from `first`, without line endings; clamped to the end.
    pub fn lines(&self, first: u32, count: u32) -> Result<Vec<String>, Error> {
        if self.kind == FileKind::Binary {
            return Err(Error::refused(Code::Binary, "buffer is binary"));
        }
        let n = self.inner.num_lines();
        let first = first as usize;
        if first > n {
            return Err(Error::refused(Code::OutOfRange, "line out of range"));
        }
        let end = first.saturating_add(count as usize).min(n);
        Ok((first..end)
            .map(|l| strip_eol(&self.inner.line_content(l)).to_string())
            .collect())
    }

    /// Byte offset of a `{line, col}` position; `col` counts UTF-16 units and must sit on a
    /// character boundary within the line (before its line ending).
    pub(crate) fn offset_of(&self, pos: Pos) -> Result<usize, Error> {
        let line = pos.line as usize;
        if line >= self.inner.num_lines() {
            return Err(Error::refused(
                Code::OutOfRange,
                format!("line {} out of range", pos.line),
            ));
        }
        let start = self.inner.offset_of_line(line);
        let content = self.inner.line_content(line);
        let body = strip_eol(&content);
        let mut units = 0u32;
        for (i, ch) in body.char_indices() {
            if units == pos.col {
                return Ok(start + i);
            }
            units += ch.len_utf16() as u32;
            if units > pos.col {
                return Err(Error::refused(
                    Code::OutOfRange,
                    format!("column {} splits a character", pos.col),
                ));
            }
        }
        if units == pos.col {
            Ok(start + body.len())
        } else {
            Err(Error::refused(
                Code::OutOfRange,
                format!("column {} out of range", pos.col),
            ))
        }
    }

    /// Apply a batch of edits (all in the coordinates of the current text) as one revision.
    /// Everything is validated first, so a failure changes nothing.
    pub fn edit(&mut self, edits: &[TextEdit], origin: Origin) -> Result<u64, Error> {
        Ok(self.edit_reporting(edits, origin)?.revision)
    }

    /// `edit`, with what it did: a caret after each edit's text and the lines it touched.
    pub(crate) fn edit_reporting(
        &mut self,
        edits: &[TextEdit],
        origin: Origin,
    ) -> Result<Applied, Error> {
        self.require_text()?;
        if edits.is_empty() {
            return Err(Error::refused(Code::BadEdit, "no edits"));
        }
        let total: usize = edits.iter().map(|e| e.text.len()).sum();
        if total > MAX_EDIT_BYTES {
            return Err(Error::Limit("edit batch too large".into()));
        }
        // `Buffer::edit` rewrites every line break in inserted text to the buffer's line ending
        // (a typed `\n` becomes `\r\n` in a CRLF file). Normalise the same way here, so the
        // syntax tree's edit ranges match the text the buffer actually ends up with.
        let line_ending = self.inner.line_ending();
        let texts: Vec<Cow<'_, str>> = edits
            .iter()
            .map(|e| normalize_line_endings(line_ending, &e.text))
            .collect();
        let mut ranges: Vec<(usize, usize, &str)> = Vec::with_capacity(edits.len());
        for (e, text) in edits.iter().zip(&texts) {
            let s = self.offset_of(e.start)?;
            let t = self.offset_of(e.end)?;
            if s > t {
                return Err(Error::refused(Code::BadEdit, "edit ends before it starts"));
            }
            ranges.push((s, t, text.as_ref()));
        }
        ranges.sort_by_key(|r| (r.0, r.1));
        if ranges.windows(2).any(|w| w[1].0 < w[0].1) {
            return Err(Error::refused(Code::BadEdit, "edits overlap"));
        }
        // Typing through `edit` follows the same rule as commands: a one-grapheme insert at the
        // caret, or a one-grapheme delete next to it, may join the run the last edit left; a
        // longer insert (paste, completion) or a ranged delete (cut) is a step of its own.
        let len = self.inner.len();
        let mut typing = None;
        let mut join = false;
        let edit_type = match origin {
            Origin::Senko => EditType::Other,
            Origin::User if ranges.iter().all(|r| r.2.is_empty()) => {
                if ranges
                    .iter()
                    .all(|r| r.0 < r.1 && self.inner.next_grapheme_offset(r.0, 1, len) == r.1)
                {
                    let ends: Vec<usize> = ranges.iter().map(|r| r.1).collect();
                    let starts: Vec<usize> = ranges.iter().map(|r| r.0).collect();
                    let run = self.typing.as_ref();
                    let back = run
                        .is_some_and(|run| run.continues(TypingKind::DeleteBackward, &ends, false));
                    let fwd = run.is_some_and(|run| {
                        run.continues(TypingKind::DeleteForward, &starts, false)
                    });
                    join = back || fwd;
                    let kind = if back {
                        TypingKind::DeleteBackward
                    } else if fwd {
                        TypingKind::DeleteForward
                    } else {
                        TypingKind::DeleteAny
                    };
                    typing = Some(kind);
                }
                EditType::Delete
            }
            Origin::User => {
                if ranges.iter().all(|r| r.0 == r.1 && is_one_grapheme(r.2)) {
                    let starts: Vec<usize> = ranges.iter().map(|r| r.0).collect();
                    let space = ranges[0].2.starts_with(char::is_whitespace);
                    join = self
                        .typing
                        .as_ref()
                        .is_some_and(|run| run.continues(TypingKind::Insert, &starts, space));
                    typing = Some(TypingKind::Insert);
                }
                EditType::InsertChars
            }
        };
        let mut shift = 0isize;
        let carets: Vec<usize> = ranges
            .iter()
            .map(|&(s, t, text)| {
                let at = (s as isize + shift) as usize;
                shift += text.len() as isize - (t - s) as isize;
                at + text.len()
            })
            .collect();
        let changed = line_change_of(self.inner.text(), &ranges);
        let after = typing.map(|kind| {
            let carets = carets.clone();
            let after_space = ranges
                .last()
                .and_then(|r| r.2.chars().next_back())
                .is_some_and(char::is_whitespace);
            Typing {
                kind,
                carets,
                after_space,
            }
        });
        let revision = self.apply(&ranges, edit_type, join)?;
        self.typing = after;
        Ok(Applied {
            revision,
            carets,
            changed,
        })
    }

    /// Applies already validated, sorted, non-overlapping byte ranges whose text is already in
    /// the buffer's line ending, as one revision. Both `edit` and editor commands come through
    /// here, so the syntax tree's edit ranges always match the text the buffer ends up with.
    /// `join` lets floem add this edit to the previous undo step (it does so only for the same
    /// `InsertChars`/`Delete` type); otherwise the edit starts a step of its own.
    /// An edit that would leave a line longer than `MAX_LINE_BYTES` is refused (`Limit`) and
    /// changes nothing.
    pub(crate) fn apply(
        &mut self,
        ranges: &[(usize, usize, &str)],
        edit_type: EditType,
        join: bool,
    ) -> Result<u64, Error> {
        self.check_line_lengths(ranges)?;
        if !join {
            self.inner.reset_edit_type();
        }
        self.typing = None;
        let sels: Vec<(Selection, &str)> = ranges
            .iter()
            .map(|&(s, t, text)| (Selection::region(s, t), text))
            .collect();
        // The syntax tree follows the edit; the edits are computed from the text before it changes.
        let syntax_edits = if self.syntax_mut().follows_edits() {
            Some(input_edits(self.inner.text(), ranges))
        } else {
            None
        };
        let step = Step::of(self.inner.text(), ranges);
        self.inner.edit(sels.iter(), edit_type);
        self.revision += 1;
        self.record(step);
        if let Some(e) = syntax_edits {
            self.syntax_mut().apply(&e);
        }
        Ok(self.revision)
    }

    /// The lengths of the lines `ranges` would leave, measured like `load` does (a `\r` before
    /// the `\n` counts). Only lines an edit touches can grow, so only those are measured: each
    /// piece's own line around it, and the text between pieces that share a line.
    fn check_line_lengths(&self, ranges: &[(usize, usize, &str)]) -> Result<(), Error> {
        let t = &self.inner;
        let rope = t.text();
        // The end of `line` before its `\n`.
        let line_end = |line: usize| {
            let next = t.offset_of_line(line + 1);
            if next > t.offset_of_line(line) && rope.byte_at(next - 1) == b'\n' {
                next - 1
            } else {
                next
            }
        };
        let refuse = || {
            Err(Error::Limit(format!(
                "the edit would make a line longer than {MAX_LINE_BYTES} bytes"
            )))
        };
        let mut cur = 0usize;
        let mut pos: Option<usize> = None;
        for &(s, e, text) in ranges {
            let line = t.line_of_offset(s);
            match pos {
                Some(p) if t.line_of_offset(p) == line => cur += s - p,
                _ => {
                    if let Some(p) = pos {
                        cur += line_end(t.line_of_offset(p)).saturating_sub(p);
                        if cur > MAX_LINE_BYTES {
                            return refuse();
                        }
                    }
                    cur = s - t.offset_of_line(line);
                }
            }
            for (i, seg) in text.split('\n').enumerate() {
                if i > 0 {
                    if cur > MAX_LINE_BYTES {
                        return refuse();
                    }
                    cur = 0;
                }
                cur += seg.len();
            }
            pos = Some(e);
        }
        if let Some(p) = pos {
            cur += line_end(t.line_of_offset(p)).saturating_sub(p);
            if cur > MAX_LINE_BYTES {
                return refuse();
            }
        }
        Ok(())
    }

    fn syntax_mut(&mut self) -> &mut SyntaxState {
        self.syntax
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub fn undo(&mut self) -> Result<u64, Error> {
        Ok(self.undo_reporting()?.revision)
    }

    pub fn redo(&mut self) -> Result<u64, Error> {
        Ok(self.redo_reporting()?.revision)
    }

    /// `undo`, with what it did (see `stepped`).
    pub(crate) fn undo_reporting(&mut self) -> Result<Applied, Error> {
        self.require_text()?;
        let (old, delta, _, _) = self
            .inner
            .do_undo()
            .ok_or_else(|| Error::refused(Code::NothingToUndo, "nothing to undo"))?;
        Ok(self.stepped(&old, &delta))
    }

    /// `redo`, with what it did (see `stepped`).
    pub(crate) fn redo_reporting(&mut self) -> Result<Applied, Error> {
        self.require_text()?;
        let (old, delta, _, _) = self
            .inner
            .do_redo()
            .ok_or_else(|| Error::refused(Code::NothingToRedo, "nothing to redo"))?;
        Ok(self.stepped(&old, &delta))
    }

    /// After an undo or redo took the text from `old` by `delta`: the new revision, one
    /// caret at the end of the span that changed, and the lines of that span. The span runs
    /// from the first changed byte to the last, so a step that changed two far-apart places
    /// reports the lines between them as well.
    fn stepped(&mut self, old: &Rope, delta: &RopeDelta) -> Applied {
        self.typing = None;
        self.follow_delta(old, delta);
        self.revision += 1;
        let (iv, new_len) = delta.summary();
        // One span from the first changed byte to the last, as the line change reports it.
        let step = if new_len > MAX_INCREMENTAL_BYTES {
            Step::Full
        } else {
            let end = (iv.start + new_len).min(self.inner.len());
            let text = self.inner.text().slice_to_cow(iv.start.min(end)..end);
            Step::of(old, &[(iv.start, iv.end.min(old.len()), &text)])
        };
        self.record(step);
        let line = |rope: &Rope, offset: usize| {
            RopeTextRef::new(rope).line_of_offset(offset.min(rope.len())) as u32
        };
        let end = (iv.start + new_len).min(self.inner.len());
        let first = line(old, iv.start);
        Applied {
            revision: self.revision,
            carets: vec![end],
            changed: Some(LineChange {
                first,
                removed: line(old, iv.end) - first + 1,
                inserted: line(self.inner.text(), end) - first + 1,
            }),
        }
    }

    /// Moves the syntax tree by an undo or redo: one edit over the span the delta changed
    /// (`old` is the text before it), so the next parse is incremental, not from scratch.
    fn follow_delta(&mut self, old: &Rope, delta: &RopeDelta) {
        if !self.syntax_mut().follows_edits() {
            return;
        }
        let (iv, new_len) = delta.summary();
        let start_position = point_at_offset(old, iv.start);
        let edit = tree_sitter::InputEdit {
            start_byte: iv.start,
            old_end_byte: iv.end,
            new_end_byte: iv.start + new_len,
            start_position,
            old_end_position: point_at_offset(old, iv.end),
            new_end_position: point_at_offset(self.inner.text(), iv.start + new_len),
        };
        self.syntax_mut().apply(&[edit]);
    }

    /// Records what a revision did; past `MAX_PENDING_STEPS` only "the whole text" is kept.
    fn record(&mut self, step: Step) {
        if self.steps.len() >= MAX_PENDING_STEPS {
            self.steps = vec![Step::Full];
        } else {
            self.steps.push(step);
        }
    }

    /// First step of a save: what to write, and the buffer marked as being saved.
    pub(crate) fn save_snapshot(&mut self) -> Result<SaveSnapshot, Error> {
        self.require_text()?;
        if self.saving() {
            return Err(Error::refused(
                Code::Busy,
                "the file is being saved; try again",
            ));
        }
        Ok(SaveSnapshot {
            revision: self.revision,
            text: self.rope(),
            enc: self.enc,
            path: self.path.clone(),
            rel: self.rel.clone(),
            stamp: self.stamp,
            busy: self.busy.clone(),
        })
    }

    /// Last step of a save: `text` (this buffer's at `revision`) is on disk as `stamp`. The
    /// buffer is marked saved only if it is still at that revision; a newer revision stays
    /// unsaved for as long as its text differs from what was written.
    pub(crate) fn saved(&mut self, revision: u64, text: Rope, stamp: Option<Stamp>) {
        self.stamp = stamp;
        self.dirty_at.set(None);
        if revision == self.revision {
            self.inner.set_pristine();
            self.saved_text = None;
        } else {
            self.saved_text = Some(text);
        }
    }
}

impl SaveSnapshot {
    /// Writes the file: the middle step, which needs nothing from the buffer. `DiskChanged`
    /// (and nothing written) when the file is not as the buffer last saw it, unless `force`.
    /// The file is reached from the project's canonical `root` by folder handles at this
    /// moment (`confined`): a folder on the way, or the file, swapped for a link since it was
    /// opened is `linkInPath`, a protected git name `badPath`, and nothing is written (the
    /// text stays in the buffer, unsaved).
    pub(crate) fn write(&self, root: &Path, force: bool) -> Result<Option<Stamp>, Error> {
        crate::hooks::at("save");
        let rel = crate::paths::rel_of(root, &self.path)
            .filter(|r| !r.is_empty())
            .ok_or_else(|| Error::refused(Code::PathChanged, "the file is not in the project"))?;
        let entry = match crate::confined::entry(root, &rel) {
            Ok(entry) => entry,
            // Its folder is gone: the file changed on disk (as before), unless forced.
            Err(_) if !force && self.stamp.is_some() && stamp_of(&self.path).is_none() => {
                return Err(Error::DiskChanged);
            }
            Err(e) => return Err(e),
        };
        if !force && entry.stamp()? != self.stamp {
            return Err(Error::DiskChanged);
        }
        let bytes = encode(&String::from(&self.text), self.enc)?;
        let stamp = entry.write_atomic(&bytes)?;
        crate::hooks::at("saved");
        Ok(stamp)
    }
}
