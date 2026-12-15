//! A language server's workspace edit applied to the person's files (Task 8a), written for
//! Senko. The server is untrusted (it runs the project's own code on a build machine), so its
//! edit is applied only as edits through the engine, under these rules, all checked before
//! anything is written:
//!
//! 1. **Decoded once, kept in the engine** (`decode`, when the answer is shaped): every URI
//!    maps through the client's `PathMap` to a project path, or the whole edit is unavailable
//!    (`outsideProject`); no path in `.git` or with a protected git name (`protectedPath`); a
//!    delete is never applied on a server's word (`deletesFiles`); positions are two `u32`s
//!    and no range is reversed (`badEdit`); one list of edits per file; a path takes part in
//!    at most one create or rename; batch caps (`tooLarge`). The decoded edit stays in the hub
//!    behind a handle bound to the client (`results.rs`), with the request's `Baseline`; the
//!    host sees only the handle.
//! 2. **Preview first** (`preview`): the handle is used up; every target is resolved inside
//!    the project by its own name (a name reached through a link, or another spelling of it,
//!    is `linkInPath`), and must still be what the server saw: an open buffer at the revision
//!    its server had at request time (and the edit's own document version), a closed file not
//!    changed since the server's copy of the project was made (its modification time; the
//!    engine keeps no per-file hash of the sync) — else `stale`, nothing changes. Ranges are
//!    clamped into each file's text (LSP: past a line's end is its end) and must not overlap.
//!    The host gets the files, counts and every listed change whole (an edit with a change
//!    longer than a preview shows whole is `tooLarge`), and a preview handle.
//! 3. **Apply exactly what was previewed, or nothing** (`apply`, the preview handle only, used
//!    up): every check runs again (paths, open revisions, closed files' content hash and stamp,
//!    nothing opened or created meanwhile). Closed and created files are written atomically
//!    outside the workspace lock, by folder handles at that moment (`confined`: a folder
//!    swapped for a link is `linkInPath`, nothing written). Then, under the lock, everything
//!    that can be checked is checked before the first change (the open buffers, every rename's
//!    source a file not being saved, its target free), the renames run (`Workspace::rename`,
//!    by folder handles) and the open buffers are edited, one undo step each (`Origin::User`:
//!    SE_LSP_APPLY is the person's path only). Any failure after the first change backs out
//!    everything: each buffer's one step undone, each rename reversed, each written file put
//!    back (only if it still holds what was written; also when the apply is dropped by a panic
//!    or a poisoned lock). Should a backout step itself fail, the answer is `applyIncomplete`
//!    with every path left changed, never "applied" or "nothing changed".
//!
//! Locks: the workspace is taken only for in-memory work (looking buffers up, editing them,
//! bookkeeping) and for `rename`'s one syscall; reads, hashes and writes run without it. The
//! hub's lock is never held across any of it.

use super::paths::{Mapped, PathMap};
use super::results::overlaps;
use super::{ClientId, LspHub, docs};
use crate::buffer::{self, Enc, Stamp};
use crate::confined;
use crate::git::worktree::safe_path;
use crate::paths;
use crate::workspace::{Code, Error, FileKind, Pos, TextEdit, Workspace};
use lapce_xi_rope::Rope;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Most files one workspace edit may touch (edited, created or renamed).
pub const MAX_APPLY_FILES: usize = 500;
/// Most text edits in one workspace edit.
pub const MAX_APPLY_EDITS: usize = 50_000;
/// Most new text in one workspace edit, in all.
pub const MAX_APPLY_TEXT_BYTES: usize = 8 << 20;
/// Changes listed in a preview (the counts are always whole).
pub const MAX_PREVIEW_CHANGES: usize = 2_000;
/// Longest old or new text of one change: a preview shows every listed change whole, and an
/// edit with a longer one is not previewed (`tooLarge`, review I3).
pub const MAX_PREVIEW_CHANGE_BYTES: usize = 1 << 20;
/// Most old and new text one preview lists in all; later changes are not listed (`more`,
/// `truncated`), never cut.
pub const MAX_PREVIEW_TEXT_BYTES: usize = 4 << 20;
/// Most edits and previews a hub holds (the oldest go first), and their text in all.
pub const MAX_HELD_EDITS: usize = 64;
pub const MAX_HELD_PREVIEWS: usize = 16;
pub const MAX_HELD_EDIT_BYTES: usize = 32 << 20;

/// Why a server's edit is not offered (a stable code the hosts word: `"unavailable"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unavailable {
    /// A file outside the project, or a URI Senko does not follow.
    OutsideProject,
    /// A path in `.git`, or a protected git name.
    ProtectedPath,
    /// It deletes a file or folder: never on a server's word.
    DeletesFiles,
    /// Malformed: a reversed range, a position that is not one, two lists for one file, a
    /// path in two creates or renames, an edit to a file before it exists.
    BadEdit,
    /// Past `MAX_APPLY_FILES`, `MAX_APPLY_EDITS` or `MAX_APPLY_TEXT_BYTES`.
    TooLarge,
    /// A code action that only runs a server command (no edit, also after resolve): Senko
    /// never runs server commands.
    RunsCommand,
    /// A resolved code action with neither an edit nor a command.
    NoEdit,
}

impl Unavailable {
    pub fn code(self) -> &'static str {
        match self {
            Unavailable::OutsideProject => "outsideProject",
            Unavailable::ProtectedPath => "protectedPath",
            Unavailable::DeletesFiles => "deletesFiles",
            Unavailable::BadEdit => "badEdit",
            Unavailable::TooLarge => "tooLarge",
            Unavailable::RunsCommand => "runsCommand",
            Unavailable::NoEdit => "noEdit",
        }
    }
}

/// One text edit as the server sent it (UTF-16 positions, not yet clamped).
#[derive(Debug, Clone, PartialEq)]
pub struct RawEdit {
    pub start: Pos,
    pub end: Pos,
    pub text: String,
}

/// A file the edit changes, named as it is before the edit.
#[derive(Debug, Clone, PartialEq)]
pub enum Origin {
    Existing(String),
    Created(String),
}

/// One file's list of text edits.
#[derive(Debug, Clone, PartialEq)]
pub struct FileEdits {
    pub file: Origin,
    /// The document version the server named (`TextDocumentEdit.version`), if any.
    pub version: Option<u64>,
    pub edits: Vec<RawEdit>,
}

/// A create or rename, in the server's order.
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    Create(String),
    Rename { from: String, to: String },
}

/// A server's workspace edit, decoded and checked by `decode`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WorkspaceEdit {
    pub files: Vec<FileEdits>,
    pub ops: Vec<Op>,
}

impl WorkspaceEdit {
    /// Bytes it holds, about (for the hub's budget).
    pub(crate) fn bytes(&self) -> usize {
        self.files
            .iter()
            .flat_map(|f| &f.edits)
            .map(|e| e.text.len() + 32)
            .sum::<usize>()
            + self.ops.len() * 64
    }
}

/// What the server knew when it was asked: the version of each document it had open (by
/// project path: the engine's buffer id and its revision), and when its copy of the project's
/// other files was made (the sync before it started).
#[derive(Debug, Clone, PartialEq)]
pub struct Baseline {
    pub open: BTreeMap<String, (u64, u64)>,
    pub copied_at: SystemTime,
}

fn position(v: Option<&Value>) -> Result<Pos, Unavailable> {
    let v = v.ok_or(Unavailable::BadEdit)?;
    let n = |key| {
        v.get(key)
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or(Unavailable::BadEdit)
    };
    Ok(Pos {
        line: n("line")?,
        col: n("character")?,
    })
}

fn before(a: Pos, b: Pos) -> bool {
    (a.line, a.col) < (b.line, b.col)
}

/// `[TextEdit]` (or annotated ones) as raw edits; a snippet edit, a reversed range or a
/// position that is not one is `BadEdit`.
pub fn text_edits(list: &Value) -> Result<Vec<RawEdit>, Unavailable> {
    let items = match list {
        Value::Null => return Ok(Vec::new()),
        Value::Array(items) => items,
        _ => return Err(Unavailable::BadEdit),
    };
    if items.len() > MAX_APPLY_EDITS {
        return Err(Unavailable::TooLarge);
    }
    let mut out = Vec::with_capacity(items.len());
    for e in items {
        if e.get("snippet").is_some() {
            return Err(Unavailable::BadEdit);
        }
        let range = e.get("range").ok_or(Unavailable::BadEdit)?;
        let start = position(range.get("start"))?;
        let end = position(range.get("end"))?;
        if before(end, start) {
            return Err(Unavailable::BadEdit);
        }
        let text = e
            .get("newText")
            .and_then(Value::as_str)
            .ok_or(Unavailable::BadEdit)?;
        out.push(RawEdit {
            start,
            end,
            text: text.to_string(),
        });
    }
    Ok(out)
}

/// A server URI as a project path one may edit.
fn project_path(uri: Option<&Value>, paths: &PathMap) -> Result<String, Unavailable> {
    let uri = uri.and_then(Value::as_str).ok_or(Unavailable::BadEdit)?;
    match paths.from_server(uri) {
        Mapped::Project(rel) if safe_path(&rel) => Ok(rel),
        Mapped::Project(_) => Err(Unavailable::ProtectedPath),
        Mapped::External(_) | Mapped::Refused => Err(Unavailable::OutsideProject),
    }
}

/// Decodes a `WorkspaceEdit` (`documentChanges` when present, else `changes`) against the
/// client's path map: rule 1 of the module doc.
pub fn decode(raw: &Value, paths: &PathMap) -> Result<WorkspaceEdit, Unavailable> {
    // Each path's state as the changes run: what it is (its origin) while it exists.
    #[derive(Clone)]
    enum Name {
        Is(Origin),
        Gone,
    }
    let mut names: HashMap<String, Name> = HashMap::new();
    let mut in_op: BTreeSet<String> = BTreeSet::new();
    let mut out = WorkspaceEdit::default();
    let mut seen: BTreeSet<Origin> = BTreeSet::new();
    let mut count = 0usize;
    let mut bytes = 0usize;
    let mut add = |out: &mut WorkspaceEdit,
                   file: Origin,
                   version: Option<u64>,
                   edits: Vec<RawEdit>|
     -> Result<(), Unavailable> {
        if !seen.insert(file.clone()) {
            return Err(Unavailable::BadEdit);
        }
        count += edits.len();
        bytes += edits.iter().map(|e| e.text.len()).sum::<usize>();
        if count > MAX_APPLY_EDITS || bytes > MAX_APPLY_TEXT_BYTES {
            return Err(Unavailable::TooLarge);
        }
        out.files.push(FileEdits {
            file,
            version,
            edits,
        });
        Ok(())
    };
    let origin_of = |names: &HashMap<String, Name>, rel: &str| match names.get(rel) {
        None => Ok(Origin::Existing(rel.to_string())),
        Some(Name::Is(o)) => Ok(o.clone()),
        Some(Name::Gone) => Err(Unavailable::BadEdit),
    };
    match raw.get("documentChanges") {
        Some(Value::Array(changes)) => {
            if changes.len() > MAX_APPLY_EDITS {
                return Err(Unavailable::TooLarge);
            }
            for change in changes {
                match change.get("kind").and_then(Value::as_str) {
                    None => {
                        let doc = change.get("textDocument").ok_or(Unavailable::BadEdit)?;
                        let rel = project_path(doc.get("uri"), paths)?;
                        let version = match doc.get("version") {
                            None | Some(Value::Null) => None,
                            Some(v) => Some(v.as_u64().ok_or(Unavailable::BadEdit)?),
                        };
                        let file = origin_of(&names, &rel)?;
                        // A file a later op creates or renames to does not exist yet.
                        if in_op.contains(&rel) && !names.contains_key(&rel) {
                            return Err(Unavailable::BadEdit);
                        }
                        let edits = text_edits(change.get("edits").unwrap_or(&Value::Null))?;
                        add(&mut out, file, version, edits)?;
                    }
                    Some("create") => {
                        let rel = project_path(change.get("uri"), paths)?;
                        if !in_op.insert(rel.clone()) || names.contains_key(&rel) {
                            return Err(Unavailable::BadEdit);
                        }
                        names.insert(rel.clone(), Name::Is(Origin::Created(rel.clone())));
                        out.ops.push(Op::Create(rel));
                    }
                    Some("rename") => {
                        let from = project_path(change.get("oldUri"), paths)?;
                        let to = project_path(change.get("newUri"), paths)?;
                        if from == to
                            || names.contains_key(&to)
                            || !in_op.insert(from.clone())
                            || !in_op.insert(to.clone())
                        {
                            return Err(Unavailable::BadEdit);
                        }
                        let origin = origin_of(&names, &from)?;
                        names.insert(from.clone(), Name::Gone);
                        names.insert(to.clone(), Name::Is(origin));
                        out.ops.push(Op::Rename { from, to });
                    }
                    Some("delete") => return Err(Unavailable::DeletesFiles),
                    Some(_) => return Err(Unavailable::BadEdit),
                }
            }
            // An edit made before a create or rename of the same path named a file that does
            // not exist yet (it is checked against the final names above only for later ones).
            for f in &out.files {
                if let Origin::Existing(rel) = &f.file
                    && in_op.contains(rel)
                    && !matches!(names.get(rel), Some(Name::Gone))
                {
                    return Err(Unavailable::BadEdit);
                }
            }
        }
        Some(Value::Null) | None => match raw.get("changes") {
            Some(Value::Object(map)) => {
                for (uri, edits) in map {
                    let rel = project_path(Some(&Value::String(uri.clone())), paths)?;
                    add(&mut out, Origin::Existing(rel), None, text_edits(edits)?)?;
                }
            }
            Some(Value::Null) | None => {}
            Some(_) => return Err(Unavailable::BadEdit),
        },
        Some(_) => return Err(Unavailable::BadEdit),
    }
    let files: BTreeSet<&String> = out
        .files
        .iter()
        .map(|f| match &f.file {
            Origin::Existing(p) | Origin::Created(p) => p,
        })
        .chain(in_op.iter())
        .collect();
    if files.len() > MAX_APPLY_FILES {
        return Err(Unavailable::TooLarge);
    }
    Ok(out)
}

/// Formatting edits for the request's own document `rel`.
pub fn decode_own(raw: &Value, rel: &str) -> Result<WorkspaceEdit, Unavailable> {
    let edits = text_edits(raw)?;
    if edits.iter().map(|e| e.text.len()).sum::<usize>() > MAX_APPLY_TEXT_BYTES {
        return Err(Unavailable::TooLarge);
    }
    Ok(WorkspaceEdit {
        files: vec![FileEdits {
            file: Origin::Existing(rel.to_string()),
            version: None,
            edits,
        }],
        ops: Vec::new(),
    })
}

impl PartialOrd for Origin {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Origin {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        let key = |o: &Origin| match o {
            Origin::Existing(p) => (0, p.clone()),
            Origin::Created(p) => (1, p.clone()),
        };
        key(self).cmp(&key(other))
    }
}

impl Eq for Origin {}

// ---- preview ----

/// A held edit taken from the hub for its preview.
#[derive(Debug, Clone)]
pub struct HeldEdit {
    pub client: ClientId,
    pub edit: WorkspaceEdit,
    pub baseline: Baseline,
}

/// Where a file's edits land.
#[derive(Debug, Clone)]
enum Target {
    /// An open buffer at `revision`.
    Open { buffer: u64, revision: u64 },
    /// A file on disk, as read for the preview.
    Closed {
        stamp: Option<Stamp>,
        hash: [u8; 32],
    },
    /// A file the edit creates.
    Created,
}

#[derive(Debug, Clone)]
struct FilePlan {
    rel: String,
    abs: PathBuf,
    target: Target,
    /// Clamped, in order, not overlapping.
    edits: Vec<TextEdit>,
}

/// What a preview showed, to apply exactly (held behind the preview handle).
#[derive(Debug, Clone)]
pub struct Plan {
    pub(crate) client: ClientId,
    /// Changes the preview did not list: such a plan is never applied (fix round 2).
    unlisted: usize,
    files: Vec<FilePlan>,
    /// Renames: (from, to) resolved, in order.
    renames: Vec<(String, String, PathBuf, PathBuf)>,
}

impl Plan {
    pub(crate) fn bytes(&self) -> usize {
        self.files
            .iter()
            .flat_map(|f| &f.edits)
            .map(|e| e.text.len() + 32)
            .sum::<usize>()
            + self.files.len() * 64
    }
}

fn stale(paths: Vec<String>, why: &str) -> Error {
    Error::with_paths(Code::Stale, why.to_string(), paths)
}

/// `rel` resolved for an existing file: inside the project, and its own name — not reached
/// through a link or another spelling of the name (the preview shows exactly what is written,
/// review m6), and not in `.git`.
fn existing(root: &Path, rel: &str) -> Result<PathBuf, Error> {
    let abs = paths::resolve(root, rel)?;
    match paths::rel_of(root, &abs) {
        Some(real) if real == rel && safe_path(&real) => Ok(abs),
        Some(real) if !safe_path(&real) => Err(Error::with_paths(
            Code::BadPath,
            "the edit names a path inside .git",
            vec![rel.to_string()],
        )),
        _ => Err(Error::with_paths(
            Code::LinkInPath,
            "the edit names a file through a link or by another spelling of its name",
            vec![rel.to_string()],
        )),
    }
}

/// `rel` resolved for a file that must not exist yet (create, rename's target): its folder
/// exists, by its own name, outside `.git`.
fn absent(root: &Path, rel: &str) -> Result<PathBuf, Error> {
    let abs = paths::resolve_entry(root, rel)?;
    if paths::rel_of(root, &abs).as_deref() != Some(rel) {
        return Err(Error::with_paths(
            Code::LinkInPath,
            "the edit names a folder through a link",
            vec![rel.to_string()],
        ));
    }
    if !safe_path(rel) || !abs.parent().is_some_and(Path::is_dir) {
        return Err(Error::with_paths(
            Code::BadPath,
            "the edit names a path inside .git, or a folder that is not there",
            vec![rel.to_string()],
        ));
    }
    if abs.symlink_metadata().is_ok() {
        return Err(Error::with_paths(
            Code::Exists,
            "a file the edit creates or renames to is already there",
            vec![rel.to_string()],
        ));
    }
    Ok(abs)
}

/// Every path of `edit` resolved (no lock): the files edited, then the renames.
pub struct Resolved {
    files: Vec<(String, PathBuf, bool)>,
    renames: Vec<(String, String, PathBuf, PathBuf)>,
}

/// Step 1 of a preview (no lock): resolves every path of the edit inside `root`.
pub fn resolve(root: &Path, edit: &WorkspaceEdit) -> Result<Resolved, Error> {
    let mut files = Vec::new();
    for f in &edit.files {
        files.push(match &f.file {
            Origin::Existing(rel) => (rel.clone(), existing(root, rel)?, false),
            Origin::Created(rel) => (rel.clone(), absent(root, rel)?, true),
        });
    }
    let mut abs: BTreeSet<&PathBuf> = BTreeSet::new();
    if !files.iter().all(|(_, a, _)| abs.insert(a)) {
        return Err(Error::refused(
            Code::BadEdit,
            "the edit changes one file under two names",
        ));
    }
    let mut renames = Vec::new();
    for op in &edit.ops {
        match op {
            Op::Create(rel) => {
                if !files.iter().any(|(r, _, created)| *created && r == rel) {
                    files.push((rel.clone(), absent(root, rel)?, true));
                }
            }
            Op::Rename { from, to } => {
                let a = paths::resolve_entry(root, from)?;
                let meta = a.symlink_metadata().map_err(|_| {
                    Error::with_paths(Code::NotFile, "no such file to rename", vec![from.clone()])
                })?;
                if !meta.is_file()
                    || paths::rel_of(root, &a).as_deref() != Some(from.as_str())
                    || !safe_path(from)
                {
                    return Err(Error::with_paths(
                        Code::NotFile,
                        "only a file is renamed, by its own name",
                        vec![from.clone()],
                    ));
                }
                renames.push((from.clone(), to.clone(), a, absent(root, to)?));
            }
        }
    }
    Ok(Resolved { files, renames })
}

/// An open buffer's state, taken under the workspace lock.
#[derive(Clone)]
pub struct Opened {
    buffer: u64,
    revision: u64,
    text: Rope,
    writable: bool,
}

/// Step 2 (under the workspace lock, in memory only): which targets are open buffers.
pub fn look(ws: &Workspace, resolved: &Resolved) -> BTreeMap<PathBuf, Opened> {
    let mut out = BTreeMap::new();
    let all = resolved
        .files
        .iter()
        .map(|(_, a, _)| a)
        .chain(resolved.renames.iter().flat_map(|(.., a, b)| [a, b]));
    for abs in all {
        if let Some(&id) = ws.by_path.get(abs)
            && let Some(b) = ws.buffers.get(&id)
        {
            out.insert(
                abs.clone(),
                Opened {
                    buffer: id,
                    revision: b.revision(),
                    text: b.rope(),
                    writable: b.kind == FileKind::Text && !b.poisoned,
                },
            );
        }
    }
    out
}

/// A closed file as read now (by folder handles, `confined`).
struct Read {
    text: String,
    enc: Enc,
    stamp: Option<Stamp>,
    hash: [u8; 32],
    bytes: Vec<u8>,
}

fn read_closed(root: &Path, rel: &str) -> Result<Read, Error> {
    let entry = confined::entry(root, rel)?;
    let size = match entry.now()? {
        confined::Now::File(s) => s.st_size as u64,
        confined::Now::Link => return Err(confined::link_in_path(rel)),
        _ => {
            return Err(Error::with_paths(
                Code::NotFile,
                "not a regular file",
                vec![rel.to_string()],
            ));
        }
    };
    if size > crate::search::MAX_REWRITE_BYTES as u64 {
        return Err(Error::with_paths(
            Code::ReadOnly,
            "the edit changes a file too large to edit",
            vec![rel.to_string()],
        ));
    }
    let stamp = entry.stamp()?;
    let bytes = entry.read()?;
    let loaded = buffer::decode_bytes(bytes.clone());
    match loaded.kind {
        FileKind::Text => {}
        FileKind::Binary => {
            return Err(Error::with_paths(
                Code::Binary,
                "the edit changes a binary file",
                vec![rel.to_string()],
            ));
        }
        FileKind::ReadOnly { .. } => {
            return Err(Error::with_paths(
                Code::ReadOnly,
                "the edit changes a file too large to edit",
                vec![rel.to_string()],
            ));
        }
    }
    let hash = *blake3::hash(&bytes).as_bytes();
    Ok(Read {
        text: loaded.text,
        enc: loaded.enc,
        stamp,
        hash,
        bytes,
    })
}

/// One line's UTF-16 to byte index, built once per line touched (review m5).
struct Line {
    start: usize,
    /// (UTF-16 offset, byte offset in the line) at each character, and the end.
    marks: Vec<(u32, usize)>,
}

/// The lines of a text, indexed as edits need them.
struct Lines<'a> {
    text: &'a Rope,
    count: usize,
    lines: HashMap<usize, Line>,
}

impl<'a> Lines<'a> {
    fn new(text: &'a Rope) -> Self {
        Lines {
            text,
            count: docs::line_count(text),
            lines: HashMap::new(),
        }
    }

    fn line(&mut self, n: usize) -> &Line {
        let text = self.text;
        self.lines.entry(n).or_insert_with(|| {
            let body = docs::line_text(text, n).unwrap_or_default();
            let mut marks = Vec::with_capacity(body.len() + 1);
            let mut units = 0u32;
            for (i, c) in body.char_indices() {
                marks.push((units, i));
                units += c.len_utf16() as u32;
            }
            marks.push((units, body.len()));
            Line {
                start: text.offset_of_line(n),
                marks,
            }
        })
    }

    /// `p` inside the text (LSP: past a line its end; past the last line the end of the text;
    /// inside a surrogate pair its start).
    fn clamp(&mut self, p: Pos) -> Pos {
        let (line, col) = if (p.line as usize) < self.count {
            (p.line as usize, p.col)
        } else {
            (self.count - 1, u32::MAX)
        };
        let marks = &self.line(line).marks;
        let i = marks.partition_point(|m| m.0 <= col).saturating_sub(1);
        Pos {
            line: line as u32,
            col: marks[i].0,
        }
    }

    /// The byte offset of a clamped position.
    fn offset(&mut self, p: Pos) -> usize {
        let line = self.line(p.line as usize);
        let i = line.marks.partition_point(|m| m.0 < p.col);
        line.start + line.marks.get(i).map_or(0, |m| m.1)
    }
}

/// `edits` clamped into `text`, in order; overlapping ones are `badEdit`.
fn clamped(lines: &mut Lines, edits: &[RawEdit], rel: &str) -> Result<Vec<TextEdit>, Error> {
    let mut out: Vec<TextEdit> = edits
        .iter()
        .map(|e| TextEdit {
            start: lines.clamp(e.start),
            end: lines.clamp(e.end),
            text: e.text.clone(),
        })
        .collect();
    // Stable: inserts at one place keep the server's order.
    out.sort_by_key(|e| (e.start.line, e.start.col));
    let bad = out.windows(2).any(|w| {
        overlaps((w[0].start, w[0].end), (w[1].start, w[1].end)) || before(w[1].start, w[0].end)
    });
    if bad {
        return Err(Error::with_paths(
            Code::BadEdit,
            "the edit's changes to a file overlap",
            vec![rel.to_string()],
        ));
    }
    Ok(out)
}

/// `text` with `edits` (clamped, in order) applied; inserted line breaks follow the file's own
/// (`\r\n` when its first line break is one).
fn edited(text: &str, edits: &[TextEdit]) -> String {
    let crlf = text
        .find('\n')
        .is_some_and(|i| i > 0 && text.as_bytes()[i - 1] == b'\r');
    let rope = Rope::from(text);
    let mut lines = Lines::new(&rope);
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for e in edits {
        let (s, t) = (lines.offset(e.start), lines.offset(e.end));
        out.push_str(&text[at..s]);
        if crlf {
            out.push_str(&e.text.replace("\r\n", "\n").replace('\n', "\r\n"));
        } else {
            out.push_str(&e.text);
        }
        at = t;
    }
    out.push_str(&text[at..]);
    out
}

fn pos_json(p: Pos) -> Value {
    json!({"line": p.line, "col": p.col})
}

/// Step 3 of a preview (no lock): checks every target against the baseline, reads closed
/// files, clamps and checks the ranges, and builds the host's preview (without its handle) and
/// the plan to apply. Every listed change carries its whole old and new text; an edit with a
/// change longer than `MAX_PREVIEW_CHANGE_BYTES` (old or new) is `tooLarge` (review I3: nothing
/// is applied that the preview could not have shown). Changes past `MAX_PREVIEW_CHANGES` or
/// `MAX_PREVIEW_TEXT_BYTES` in all are not listed (`more`, `truncated`, counted in `unlisted`),
/// never cut — and a preview with any unlisted change is never applied (`previewTruncated`).
pub fn preview(
    held: &HeldEdit,
    resolved: Resolved,
    open: &BTreeMap<PathBuf, Opened>,
    root: &Path,
) -> Result<(Value, Plan), Error> {
    let mut files = Vec::new();
    let mut shown = Vec::new();
    let mut listed = 0usize;
    let mut listed_bytes = 0usize;
    let mut truncated = false;
    let mut unlisted = 0usize;
    let mut edit_count = 0usize;
    let mut stale_paths = Vec::new();
    let mut too_long = Vec::new();
    for ((rel, abs, created), f) in resolved.files.iter().zip(
        held.edit
            .files
            .iter()
            .map(Some)
            .chain(std::iter::repeat(None)),
    ) {
        let raw: &[RawEdit] = f.map_or(&[], |f| &f.edits);
        let version = f.and_then(|f| f.version);
        let (target, text) = if *created {
            (Target::Created, Rope::from(""))
        } else if let Some(o) = open.get(abs) {
            // Open: the server must have had this buffer at this revision.
            let known = held.baseline.open.get(rel);
            if known != Some(&(o.buffer, o.revision)) || version.is_some_and(|v| v != o.revision) {
                stale_paths.push(rel.clone());
                continue;
            }
            if !o.writable {
                return Err(Error::with_paths(
                    Code::ReadOnly,
                    "the edit changes a read-only or binary buffer",
                    vec![rel.clone()],
                ));
            }
            (
                Target::Open {
                    buffer: o.buffer,
                    revision: o.revision,
                },
                o.text.clone(),
            )
        } else {
            let r = read_closed(root, rel)?;
            // Closed: unchanged since the server's copy was made (by its modification time:
            // the engine keeps no per-file hash of the sync to compare with, review m7), and
            // not a document the server had open.
            let newer = r
                .stamp
                .and_then(|s| s.modified())
                .is_none_or(|m| m > held.baseline.copied_at);
            if newer || version.is_some() || held.baseline.open.contains_key(rel) {
                stale_paths.push(rel.clone());
                continue;
            }
            (
                Target::Closed {
                    stamp: r.stamp,
                    hash: r.hash,
                },
                Rope::from(r.text.as_str()),
            )
        };
        let mut lines = Lines::new(&text);
        let edits = clamped(&mut lines, raw, rel)?;
        if !matches!(target, Target::Open { .. })
            && text.len() + edits.iter().map(|e| e.text.len()).sum::<usize>()
                > crate::search::MAX_REWRITE_BYTES
        {
            return Err(Error::with_paths(
                Code::Limit,
                "the edit would make a file too large",
                vec![rel.clone()],
            ));
        }
        edit_count += edits.len();
        let mut changes = Vec::new();
        for e in &edits {
            let (s, t) = (lines.offset(e.start), lines.offset(e.end));
            if t - s > MAX_PREVIEW_CHANGE_BYTES || e.text.len() > MAX_PREVIEW_CHANGE_BYTES {
                too_long.push(rel.clone());
                break;
            }
            if listed == MAX_PREVIEW_CHANGES
                || listed_bytes + (t - s) + e.text.len() > MAX_PREVIEW_TEXT_BYTES
            {
                truncated = true;
                unlisted += 1;
                continue;
            }
            listed += 1;
            listed_bytes += (t - s) + e.text.len();
            let old = text.slice_to_cow(s..t);
            changes.push(json!({
                "start": pos_json(e.start), "end": pos_json(e.end),
                "old": old, "new": e.text,
            }));
        }
        let mut entry = Map::new();
        let renamed = resolved.renames.iter().find(|r| r.0 == *rel);
        let op = if *created {
            "create"
        } else if renamed.is_some() {
            "rename"
        } else {
            "edit"
        };
        entry.insert("path".into(), json!(rel));
        entry.insert("op".into(), json!(op));
        if let Some(r) = renamed {
            entry.insert("newPath".into(), json!(r.1));
        }
        entry.insert("open".into(), json!(matches!(target, Target::Open { .. })));
        entry.insert("edits".into(), json!(edits.len()));
        entry.insert("more".into(), json!(changes.len() < edits.len()));
        entry.insert("changes".into(), Value::Array(changes));
        shown.push(Value::Object(entry));
        files.push(FilePlan {
            rel: rel.clone(),
            abs: abs.clone(),
            target,
            edits,
        });
    }
    if !stale_paths.is_empty() {
        return Err(stale(
            stale_paths,
            "files changed since the language server answered: ask again",
        ));
    }
    if !too_long.is_empty() {
        return Err(Error::with_paths(
            Code::TooLarge,
            "a change is longer than a preview shows in full",
            too_long,
        ));
    }
    // Renamed files with no edits of their own.
    for (from, to, a, _) in &resolved.renames {
        if !files.iter().any(|f| f.rel == *from) {
            if let Some(o) = open.get(a) {
                let known = held.baseline.open.get(from);
                if known != Some(&(o.buffer, o.revision)) {
                    return Err(stale(vec![from.clone()], "the file changed: ask again"));
                }
            }
            shown.push(json!({"path": from, "op": "rename", "newPath": to,
                "open": open.contains_key(a), "edits": 0, "more": false, "changes": []}));
        }
    }
    let json = json!({
        "files": shown,
        "fileCount": shown.len(),
        "editCount": edit_count,
        "truncated": truncated,
        "unlisted": unlisted,
    });
    Ok((
        json,
        Plan {
            client: held.client,
            files,
            unlisted,
            renames: resolved.renames,
        },
    ))
}

// ---- apply ----

/// Step 1 of an apply (no lock): the preview listed every change (else `previewTruncated`
/// with `detail.unlisted`, nothing changes), and every path still resolves where the preview
/// found it.
pub fn recheck_paths(root: &Path, plan: &Plan) -> Result<(), Error> {
    if plan.unlisted > 0 {
        return Err(Error::Detailed {
            code: Code::PreviewTruncated,
            message: format!(
                "{} changes were not in the preview; nothing applied",
                plan.unlisted
            ),
            detail: json!({"unlisted": plan.unlisted}),
        });
    }
    for f in &plan.files {
        let now = match f.target {
            Target::Created => absent(root, &f.rel),
            _ => existing(root, &f.rel),
        };
        if now.ok().as_ref() != Some(&f.abs) {
            return Err(stale(vec![f.rel.clone()], "a file moved: ask again"));
        }
    }
    for (from, to, a, b) in &plan.renames {
        let a_now = paths::resolve_entry(root, from).ok();
        if a_now.as_ref() != Some(a) || a.symlink_metadata().is_err() {
            return Err(stale(vec![from.clone()], "a file moved: ask again"));
        }
        if absent(root, to).ok().as_ref() != Some(b) {
            return Err(stale(vec![to.clone()], "a file is in the way: ask again"));
        }
    }
    Ok(())
}

/// Steps 2 and 4 (under the workspace lock, in memory): the open buffers are still at the
/// previewed revisions, and no other target was opened meanwhile.
pub fn check_open(ws: &Workspace, plan: &Plan) -> Result<(), Error> {
    let mut changed = Vec::new();
    for f in &plan.files {
        let now = ws
            .by_path
            .get(&f.abs)
            .and_then(|id| ws.buffers.get(id).map(|b| (*id, b.revision())));
        let same = match f.target {
            Target::Open { buffer, revision } => now == Some((buffer, revision)),
            _ => now.is_none(),
        };
        if !same {
            changed.push(f.rel.clone());
        }
    }
    if changed.is_empty() {
        Ok(())
    } else {
        Err(stale(changed, "files changed since the preview: ask again"))
    }
}

/// What step 3 wrote, to put back if a later step fails. Dropped without `commit`, it puts
/// everything back (a panic, a poisoned lock: review m2).
pub struct Written {
    root: PathBuf,
    /// (project path, its bytes before (`None`: created), the hash of what was written).
    undo: Vec<(String, Option<Vec<u8>>, [u8; 32])>,
    rels: Vec<String>,
}

impl Written {
    fn new(root: &Path) -> Self {
        Written {
            root: root.to_path_buf(),
            undo: Vec::new(),
            rels: Vec::new(),
        }
    }

    /// Puts every written file back by folder handles, each only if it still holds what was
    /// written. The paths it could not put back.
    pub fn rollback(&mut self) -> Vec<String> {
        let mut left = Vec::new();
        for (rel, old, wrote) in std::mem::take(&mut self.undo).into_iter().rev() {
            let Ok(entry) = confined::entry(&self.root, &rel) else {
                left.push(rel);
                continue;
            };
            match entry.read() {
                Ok(now) if *blake3::hash(&now).as_bytes() == wrote => {}
                // Changed again by someone else: theirs now, not ours to touch.
                Ok(_) => continue,
                // Gone, a link now, unreadable: not known to be put back (review N1).
                Err(_) => {
                    left.push(rel);
                    continue;
                }
            }
            let back = match old {
                Some(bytes) => entry.write_atomic(&bytes).map(drop),
                None => entry.remove_file(),
            };
            if back.is_err() {
                left.push(rel);
            }
        }
        left
    }

    /// Keeps what was written.
    pub fn commit(mut self) {
        self.undo.clear();
    }
}

impl Drop for Written {
    fn drop(&mut self) {
        if !self.undo.is_empty() {
            let _ = self.rollback();
        }
    }
}

/// Step 3 (no lock): checks each closed file is still exactly what the preview read (by
/// folder handles: a link on the way is `linkInPath`), then writes the closed and created
/// files atomically by folder handles. On any failure what it wrote is put back.
pub fn write_closed(root: &Path, plan: &Plan) -> Result<Written, Error> {
    let mut written = Written::new(root);
    let mut ready = Vec::new();
    for f in &plan.files {
        match &f.target {
            Target::Closed { stamp, hash } => {
                let r = read_closed(root, &f.rel)?;
                if r.hash != *hash || r.stamp != *stamp {
                    return Err(stale(vec![f.rel.clone()], "a file changed: ask again"));
                }
                let bytes = buffer::encode(&edited(&r.text, &f.edits), r.enc)?;
                ready.push((f, Some(r.bytes), bytes));
            }
            Target::Created => {
                let bytes = edited("", &f.edits).into_bytes();
                ready.push((f, None, bytes));
            }
            Target::Open { .. } => {}
        }
    }
    crate::hooks::at("apply-write");
    for (f, old, bytes) in ready {
        let wrote = *blake3::hash(&bytes).as_bytes();
        let entry = confined::entry(root, &f.rel)?;
        match old {
            Some(old) => {
                entry.write_atomic(&bytes)?;
                written.undo.push((f.rel.clone(), Some(old), wrote));
            }
            None => {
                // Never over something that appeared meanwhile, never through a link.
                entry.create_file(&bytes)?;
                written.undo.push((f.rel.clone(), None, wrote));
            }
        }
        written.rels.push(f.rel.clone());
    }
    Ok(written)
}

/// One applied file: its project path (after a rename) and, for an open buffer, its new
/// revision (0 for a file on disk).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    pub path: String,
    pub revision: u64,
    /// The engine's buffer id, for an open buffer.
    pub buffer: Option<u64>,
}

/// Why `finish` failed, and what it could not put back in memory or by name.
pub struct Failed {
    pub error: Error,
    /// Project paths left changed (a rename or a buffer edit it could not undo).
    pub left: Vec<String>,
}

impl From<Error> for Failed {
    fn from(error: Error) -> Self {
        Failed {
            error,
            left: Vec::new(),
        }
    }
}

/// Step 4 (under the workspace lock). Everything that can be checked is checked before the
/// first change: the open buffers once more, every rename's source a file not being saved,
/// its target free. Then the renames run (`Workspace::rename`, by folder handles), then the
/// open buffers are edited (one undo step each, the person's). Any failure after the first
/// change backs out what this step did (each buffer's one step undone, each rename reversed);
/// what could not be backed out is in `Failed::left`. The caller then puts `written` back
/// (`Written::rollback`, outside the lock) and reports with `failed`.
pub fn finish(ws: &mut Workspace, plan: &Plan, written: &Written) -> Result<Vec<Applied>, Failed> {
    check_open(ws, plan)?;
    let root = ws.root.clone();
    for (from, to, a, _) in &plan.renames {
        ws.none_saving_under(a)?;
        let from_now = confined::entry(&root, from)?.now()?;
        if !matches!(from_now, confined::Now::File(_)) {
            return Err(stale(vec![from.clone()], "a file moved: ask again").into());
        }
        if !matches!(confined::entry(&root, to)?.now()?, confined::Now::Missing) {
            return Err(Error::with_paths(
                Code::Exists,
                "a file the edit renames to is already there",
                vec![to.clone()],
            )
            .into());
        }
    }
    // Changes from here on.
    let mut renamed: Vec<(&String, &String)> = Vec::new();
    let mut edited: Vec<(u64, u64, String)> = Vec::new();
    let back_out = |ws: &mut Workspace,
                    edited: &[(u64, u64, String)],
                    renamed: &[(&String, &String)]|
     -> Vec<String> {
        let mut left = Vec::new();
        for (b, r, rel) in edited.iter().rev() {
            if ws.undo(*b, *r).is_err() {
                left.push(rel.clone());
            }
        }
        for (from, to) in renamed.iter().rev() {
            if ws.rename(to, from).is_err() {
                left.push((*to).clone());
            }
        }
        left
    };
    // The changes, a panic included, back out the same way (fix round 2).
    let mut out = Vec::new();
    let changed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for (from, to, ..) in &plan.renames {
            crate::hooks::at("apply-rename");
            ws.rename(from, to)?;
            renamed.push((from, to));
        }
        for f in &plan.files {
            let now = renamed
                .iter()
                .find(|(from, _)| **from == f.rel)
                .map_or(f.rel.clone(), |(_, to)| (*to).clone());
            match f.target {
                Target::Open { buffer, revision } if !f.edits.is_empty() => {
                    crate::hooks::at("apply-edit");
                    let r = ws.edit_one_step(buffer, revision, f.edits.clone())?;
                    edited.push((buffer, r, now.clone()));
                    out.push(Applied {
                        path: now,
                        revision: r,
                        buffer: Some(buffer),
                    });
                }
                Target::Open { buffer, revision } => out.push(Applied {
                    path: now,
                    revision,
                    buffer: Some(buffer),
                }),
                _ => out.push(Applied {
                    path: now,
                    revision: 0,
                    buffer: None,
                }),
            }
        }
        Ok::<(), Error>(())
    }));
    let error = match changed {
        Ok(Ok(())) => None,
        Ok(Err(e)) => Some(e),
        Err(_) => Some(Error::Panic),
    };
    if let Some(error) = error {
        let left = back_out(ws, &edited, &renamed);
        return Err(Failed { error, left });
    }
    for rel in &written.rels {
        let path = root.join(rel);
        ws.snapshot.note(&root, &path);
    }
    for (_, to) in &renamed {
        if !out.iter().any(|a| a.path == **to) {
            out.push(Applied {
                path: (*to).clone(),
                revision: 0,
                buffer: None,
            });
        }
    }
    Ok(out)
}

/// The error an apply answers after `finish` failed: `written` put back first (outside the
/// workspace lock). When everything was put back, `finish`'s own error (nothing changed);
/// otherwise `applyIncomplete` with `detail.paths`, every project path left changed.
pub fn failed(failed: Failed, mut written: Written) -> Error {
    let mut left = failed.left;
    left.extend(written.rollback());
    if left.is_empty() {
        return failed.error;
    }
    left.sort();
    left.dedup();
    Error::with_paths(
        Code::ApplyIncomplete,
        format!(
            "the edit failed ({}) and could not be put back everywhere",
            failed.error
        ),
        left,
    )
}

// ---- the whole path, for callers that hold the workspace (tests, engine callers) ----

impl Workspace {
    /// Previews the held edit `handle` of this workspace's hub (`SE_LSP_PREVIEW_EDIT`): the
    /// host's preview with its `"preview"` handle. Tests and engine callers: the bridge runs
    /// the same steps with the workspace lock only around `look`.
    pub fn preview_lsp_edit(&mut self, handle: &str) -> Result<Value, Error> {
        let hub = self.hub.clone();
        let held = hub.take_edit(handle)?;
        let resolved = resolve(&self.root, &held.edit)?;
        let open = look(self, &resolved);
        let (json, plan) = preview(&held, resolved, &open, &self.root)?;
        hub.keep_preview(json, plan)
    }

    /// Applies the preview `handle` (`SE_LSP_APPLY`): exactly what it showed, every check run
    /// again, or nothing (else `applyIncomplete` naming what is left changed). Tests and engine
    /// callers (see `preview_lsp_edit`).
    pub fn apply_lsp_edit(&mut self, handle: &str) -> Result<Vec<Applied>, Error> {
        let hub = self.hub.clone();
        let plan = hub.take_preview(handle)?;
        recheck_paths(&self.root, &plan)?;
        check_open(self, &plan)?;
        let root = self.root.clone();
        let written = write_closed(&root, &plan)?;
        match finish(self, &plan, &written) {
            Ok(out) => {
                written.commit();
                Ok(out)
            }
            Err(f) => Err(failed(f, written)),
        }
    }
}

/// The hub side: held edits and previews (`results::Externals`).
impl LspHub {
    /// Takes the held edit `handle` (used up): `badRequest` for one never handed out, used
    /// already, or whose client stopped.
    pub fn take_edit(&self, handle: &str) -> Result<HeldEdit, Error> {
        self.with_externals(|ext, running| {
            let held = ext.take_edit(handle).ok_or_else(no_edit)?;
            if !running(held.client) {
                return Err(no_edit());
            }
            Ok(held)
        })
    }

    /// Keeps `plan` behind a new preview handle, added to `json` as `"preview"`; refused when
    /// its client stopped meanwhile.
    pub fn keep_preview(&self, mut json: Value, plan: Plan) -> Result<Value, Error> {
        self.with_externals(|ext, running| {
            if !running(plan.client) {
                return Err(no_edit());
            }
            let handle = ext.keep_preview(plan);
            json["preview"] = Value::String(handle);
            Ok(json)
        })
    }

    /// Takes the preview `handle` (used up): `badRequest` for one never handed out, used
    /// already, or whose client stopped.
    pub fn take_preview(&self, handle: &str) -> Result<Plan, Error> {
        self.with_externals(|ext, running| {
            let plan = ext.take_preview(handle).ok_or_else(no_edit)?;
            if !running(plan.client) {
                return Err(no_edit());
            }
            Ok(plan)
        })
    }
}

fn no_edit() -> Error {
    Error::refused(
        Code::BadRequest,
        "no such edit of a running language server (made up, used already, or its server stopped)",
    )
}
