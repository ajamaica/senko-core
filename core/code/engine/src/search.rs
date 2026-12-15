//! Project search and replace. Written for Senko on `grep-searcher`/`grep-regex` and the
//! project walker (same role as Lapce's global search; no Lapce code is copied).

use crate::{
    buffer,
    commands::LineChange,
    paths::rel_of,
    project::{same_entry, search_walker},
    workspace::{
        Code, Error, FileKind, MAX_EDIT_BYTES, MAX_LINE_BYTES, MAX_TEXT_BYTES, Origin, Pos,
        TextEdit, Workspace, guard,
    },
};
use floem_editor_core::buffer::rope_text::{RopeText, RopeTextRef};
use grep_matcher::{Captures, Matcher};
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkMatch};
use ignore::overrides::OverrideBuilder;
use lapce_xi_rope::Rope;
use std::{
    collections::{HashSet, VecDeque},
    fs::{self, File},
    io::{self, Read, Seek, Write},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

pub const MAX_SEARCH_MATCHES: usize = 10_000;
/// The longest replacement text, the same as a line (longer is `Limit`).
pub const MAX_REPLACEMENT_BYTES: usize = MAX_LINE_BYTES;
/// Replacement text one preview answer (`find_replacing`, a search's previews) carries in all;
/// matches past it come without one.
pub const MAX_PREVIEW_REPLACEMENT_BYTES: usize = MAX_EDIT_BYTES;
/// The largest file `replace_all` rewrites on disk (the editable size); larger is `Limit`.
pub const MAX_REWRITE_BYTES: usize = MAX_TEXT_BYTES as usize;
/// The edits `replace_all` makes in one open file, counting each one's text and its
/// bookkeeping (`EDIT_COST`); more is `Limit`.
pub const MAX_OPEN_REPLACE_BYTES: usize = MAX_EDIT_BYTES;
const EDIT_COST: usize = std::mem::size_of::<TextEdit>();
pub const MAX_SEARCH_FILE_BYTES: u64 = 4 << 20;
/// A match's `preview` holds at most this much of the start of its line.
const MAX_PREVIEW_BYTES: usize = 1024;
const SNIFF_BYTES: usize = 8192;

/// `include` and `exclude` are gitignore-style globs (`*.swift`, `build/`). With any `include`,
/// only files matching one are searched.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Query {
    pub pattern: String,
    pub regex: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
}

/// `line` counts from 0; `start` and `end` are UTF-16 columns in that line. `preview` is the
/// line without its ending, cut to its first 1 KiB.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    pub path: String,
    pub line: u32,
    pub start: u32,
    pub end: u32,
    pub preview: String,
}

pub(crate) fn matcher(q: &Query) -> Result<RegexMatcher, Error> {
    if q.pattern.is_empty() {
        return Err(Error::refused(Code::BadPattern, "empty search"));
    }
    RegexMatcherBuilder::new()
        .case_insensitive(!q.case_sensitive)
        .word(q.whole_word)
        .fixed_strings(!q.regex)
        .line_terminator(Some(b'\n'))
        .build(&q.pattern)
        .map_err(|e| Error::refused(Code::BadPattern, e.to_string()))
}

/// `replace_all` refuses a file that is not editable text, with the kind as its code.
fn not_text(kind: &FileKind, shown: &str) -> Error {
    let code = match kind {
        FileKind::Binary => Code::Binary,
        _ => Code::ReadOnly,
    };
    Error::refused(code, format!("{shown} is not editable text"))
}

fn io_error(e: io::Error) -> Error {
    Error::Io(e.to_string())
}

fn strip_eol(b: &[u8]) -> &[u8] {
    let b = b.strip_suffix(b"\n").unwrap_or(b);
    b.strip_suffix(b"\r").unwrap_or(b)
}

/// Non-empty matches in one line, as byte ranges on character boundaries.
fn find_in_line(m: &RegexMatcher, line: &str, mut f: impl FnMut(usize, usize) -> bool) {
    let _ = m.find_iter(line.as_bytes(), |hit| {
        if hit.is_empty()
            || !line.is_char_boundary(hit.start())
            || !line.is_char_boundary(hit.end())
        {
            return true;
        }
        f(hit.start(), hit.end())
    });
}

/// Calls `f(n, line)` for each line of `rope` (numbered from 0, as a buffer counts them,
/// without its ending) until it returns `false`.
fn each_line(rope: &Rope, mut f: impl FnMut(u32, &str) -> bool) {
    let text = RopeTextRef::new(rope);
    for n in 0..text.num_lines() {
        let content = text.line_content(n);
        if !f(n as u32, strip_line_ending(&content)) {
            return;
        }
    }
}

fn strip_line_ending(s: &str) -> &str {
    s.strip_suffix('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .unwrap_or(s)
}

/// One revision of a buffer's text, taken by `Workspace::snapshot`. Finding in it (and
/// writing a copy of it) needs nothing else from the workspace, so it can run while the
/// workspace takes edits; the answer is for `revision`.
#[derive(Debug, Clone)]
pub struct TextSnapshot {
    pub(crate) text: Rope,
    revision: u64,
}

impl TextSnapshot {
    pub(crate) fn new(text: Rope, revision: u64) -> Self {
        Self { text, revision }
    }

    /// The buffer revision this text is.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Writes this text to `dest`, a file directly in `folder`, the recovery folder the host
    /// named for the project (a copy of edits it cannot save yet): UTF-8 without a byte order
    /// mark, whatever the buffer's file is encoded as, with the buffer's line endings,
    /// written to a temporary file in that folder and renamed over `dest`. `dest` must be
    /// absolute and `folder` must exist. A destination whose folder is not `folder` is
    /// refused (`Escapes`), compared by resolved path and by folder identity, so links, `..`
    /// and letter case make no difference. `roots` are the canonical roots of the open
    /// projects: a recovery folder at or under one of them is refused too. The buffer is not
    /// touched: not its unsaved state, not its file.
    pub fn write_copy(&self, dest: &Path, folder: &Path, roots: &[PathBuf]) -> Result<(), Error> {
        guard(|| {
            let bad = |why: &str| Error::refused(Code::BadPath, why.to_string());
            if !dest.is_absolute() || !folder.is_absolute() {
                return Err(bad("the copy's path must be absolute"));
            }
            let (Some(parent), Some(std::path::Component::Normal(name))) =
                (dest.parent(), dest.components().next_back())
            else {
                return Err(bad("the copy's path must name a file"));
            };
            let parent = parent.canonicalize().map_err(io_error)?;
            let folder = folder.canonicalize().map_err(io_error)?;
            let same_folder = parent == folder
                || matches!(
                    (fs::metadata(&parent), fs::metadata(&folder)),
                    (Ok(a), Ok(b)) if same_entry(&a, &b)
                );
            if !same_folder {
                return Err(Error::refused(
                    Code::Escapes,
                    "the copy would be outside the recovery folder",
                ));
            }
            let target = folder.join(name);
            let inside = || Error::refused(Code::Escapes, "the copy would be inside a project");
            if roots.iter().any(|root| target.starts_with(root)) {
                return Err(inside());
            }
            let root_ids: Vec<fs::Metadata> =
                roots.iter().filter_map(|r| fs::metadata(r).ok()).collect();
            for ancestor in folder.ancestors() {
                let Ok(meta) = fs::metadata(ancestor) else {
                    continue;
                };
                if root_ids.iter().any(|root| same_entry(root, &meta)) {
                    return Err(inside());
                }
            }
            crate::hooks::at("copy");
            buffer::save_atomic_with(&target, |file| {
                for chunk in self.text.iter_chunks(..) {
                    file.write_all(chunk.as_bytes())?;
                }
                Ok(())
            })
        })
    }

    /// See `Workspace::find`.
    pub fn find(&self, query: &Query) -> Result<(Vec<(Pos, Pos)>, bool), Error> {
        guard(|| find_in_text(&self.text, query))
    }

    /// See `Workspace::find_replacing`.
    pub fn find_replacing(
        &self,
        query: &Query,
        replacement: &str,
    ) -> Result<PreviewMatches, Error> {
        guard(|| find_replacing_in_text(&self.text, query, replacement))
    }
}

/// `Workspace::find`: the text line by line, with the same matcher as `search`.
fn find_in_text(text: &Rope, query: &Query) -> Result<(Vec<(Pos, Pos)>, bool), Error> {
    let matcher = matcher(query)?;
    crate::hooks::at("find");
    let mut out = Vec::new();
    let mut full = false;
    each_line(text, |n, line| {
        let mut cols = Utf16Cols {
            line,
            byte: 0,
            units: 0,
        };
        find_in_line(&matcher, line, |s, e| {
            if out.len() >= MAX_SEARCH_MATCHES {
                full = true;
                return false;
            }
            let (start, end) = (cols.at(s), cols.at(e));
            out.push((
                Pos {
                    line: n,
                    col: start,
                },
                Pos { line: n, col: end },
            ));
            true
        });
        !full
    });
    Ok((out, full))
}

/// `Workspace::find_replacing`: `find_in_text` with each match's replacement text, `None`
/// past `MAX_PREVIEW_REPLACEMENT_BYTES` in all.
fn find_replacing_in_text(
    text: &Rope,
    query: &Query,
    replacement: &str,
) -> Result<PreviewMatches, Error> {
    let replacer = Replacer::new(query, replacement)?;
    crate::hooks::at("find");
    let mut budget = MAX_PREVIEW_REPLACEMENT_BYTES;
    let mut out = Vec::new();
    let mut full = false;
    each_line(text, |n, line| {
        let room = MAX_SEARCH_MATCHES - out.len();
        let (hits, more) = replacer.hits(line, room, &mut budget);
        for (start, end, text) in hits {
            out.push((
                Pos {
                    line: n,
                    col: start,
                },
                Pos { line: n, col: end },
                text,
            ));
        }
        full = more;
        !more
    });
    Ok((out, full))
}

/// In-file matches with their replacement text (`None`: past the preview budget), and whether
/// more were left out.
pub type PreviewMatches = (Vec<(Pos, Pos, Option<String>)>, bool);

/// One line's matches as UTF-16 columns with their replacement text (`None`: past the budget).
pub type LineHits = Vec<(u32, u32, Option<String>)>;

/// A query with its replacement, applied to one line at a time: what a replace would put in place
/// of each match, so a preview can show it before anything changes. Literal unless the query is a
/// regex, where `$1` and `${name}` expand from that match's captures (as `replace_all` does).
pub struct Replacer {
    matcher: RegexMatcher,
    query: Query,
    replacement: String,
}

impl Replacer {
    /// `Invalid` for an empty pattern or a bad regex; `Limit` for a replacement over
    /// `MAX_REPLACEMENT_BYTES`.
    pub fn new(query: &Query, replacement: &str) -> Result<Self, Error> {
        check_replacement(replacement)?;
        Ok(Self {
            matcher: matcher(query)?,
            query: query.clone(),
            replacement: replacement.to_string(),
        })
    }

    /// Each non-empty match in `line` (no line ending) as UTF-16 columns with its replacement,
    /// at most `MAX_SEARCH_MATCHES` of them and `MAX_PREVIEW_REPLACEMENT_BYTES` of replacement
    /// text; matches past that are left out.
    pub fn line(&self, line: &str) -> Vec<(u32, u32, String)> {
        let mut budget = MAX_PREVIEW_REPLACEMENT_BYTES;
        self.hits(line, MAX_SEARCH_MATCHES, &mut budget)
            .0
            .into_iter()
            .map_while(|(s, e, text)| Some((s, e, text?)))
            .collect()
    }

    /// `line`, with the replacement text taken from `budget`: once a match's replacement does
    /// not fit, it and every match after it on the line have `None`. At most
    /// `MAX_SEARCH_MATCHES` matches.
    pub fn line_within(&self, line: &str, budget: &mut usize) -> LineHits {
        self.hits(line, MAX_SEARCH_MATCHES, budget).0
    }

    /// At most `max` matches of `line`, and whether more were left out.
    fn hits(&self, line: &str, max: usize, budget: &mut usize) -> (LineHits, bool) {
        let mut cols = Utf16Cols {
            line,
            byte: 0,
            units: 0,
        };
        let mut out = Vec::new();
        let mut more = false;
        let mut spent = false;
        let _ = replace_in_line(
            &self.matcher,
            &self.query,
            line,
            &self.replacement,
            budget,
            |s, e, text| {
                if out.len() >= max {
                    more = true;
                    return false;
                }
                // Once one does not fit, the rest of the line has no preview either.
                spent |= text.is_none();
                let text = if spent {
                    None
                } else {
                    text.map(str::to_string)
                };
                out.push((cols.at(s), cols.at(e), text));
                true
            },
        );
        (out, more)
    }
}

/// `Limit` for a replacement over `MAX_REPLACEMENT_BYTES`.
fn check_replacement(replacement: &str) -> Result<(), Error> {
    if replacement.len() > MAX_REPLACEMENT_BYTES {
        return Err(Error::Limit(format!(
            "the replacement is longer than {MAX_REPLACEMENT_BYTES} bytes"
        )));
    }
    Ok(())
}

/// Calls `f(start, end, replacement)` for each non-empty match in `line` (byte offsets) until
/// it returns `false`; `$1`/`${name}` expand in regex mode. Each replacement is taken from
/// `budget`. One that may not fit is `None` and nothing is expanded for it: an expansion is
/// measured first by its upper bound (every `$` taken as a reference to the whole match), so
/// a hostile `$0$0$0…` never allocates past the budget.
fn replace_in_line(
    m: &RegexMatcher,
    q: &Query,
    line: &str,
    replacement: &str,
    budget: &mut usize,
    mut f: impl FnMut(usize, usize, Option<&str>) -> bool,
) -> Result<(), Error> {
    if !q.regex {
        find_in_line(m, line, |s, e| {
            if replacement.len() > *budget {
                return f(s, e, None);
            }
            *budget -= replacement.len();
            f(s, e, Some(replacement))
        });
        return Ok(());
    }
    let refs = replacement.bytes().filter(|&b| b == b'$').count();
    let mut caps = m
        .new_captures()
        .map_err(|e| Error::refused(Code::BadPattern, e.to_string()))?;
    let hay = line.as_bytes();
    let mut dst = Vec::new();
    let _ = m.captures_iter(hay, &mut caps, |caps| {
        let Some(hit) = caps.get(0) else { return true };
        if hit.is_empty()
            || !line.is_char_boundary(hit.start())
            || !line.is_char_boundary(hit.end())
        {
            return true;
        }
        let most = refs
            .saturating_mul(hit.len())
            .saturating_add(replacement.len());
        if most > *budget {
            return f(hit.start(), hit.end(), None);
        }
        dst.clear();
        caps.interpolate(
            |name| m.capture_index(name),
            hay,
            replacement.as_bytes(),
            &mut dst,
        );
        let text = String::from_utf8_lossy(&dst);
        *budget -= text.len().min(*budget);
        f(hit.start(), hit.end(), Some(&text))
    });
    Ok(())
}

/// Converts ascending byte offsets in one line to UTF-16 columns.
struct Utf16Cols<'a> {
    line: &'a str,
    byte: usize,
    units: u32,
}

impl Utf16Cols<'_> {
    fn at(&mut self, byte: usize) -> u32 {
        if byte < self.byte {
            self.byte = 0;
            self.units = 0;
        }
        self.units += self.line[self.byte..byte].encode_utf16().count() as u32;
        self.byte = byte;
        self.units
    }
}

fn preview(line: &str) -> String {
    let mut end = line.len().min(MAX_PREVIEW_BYTES);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    line[..end].to_string()
}

struct Collect<'a> {
    matcher: &'a RegexMatcher,
    path: &'a str,
    out: &'a mut Vec<Match>,
    max: usize,
    cancel: &'a AtomicBool,
    /// Stopped early: the cap was reached or the search was cancelled.
    stopped: bool,
}

impl Sink for Collect<'_> {
    type Error = io::Error;

    fn matched(&mut self, _: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, io::Error> {
        if self.cancel.load(Ordering::Relaxed) {
            self.stopped = true;
            return Ok(false);
        }
        let first = mat.line_number().unwrap_or(1).saturating_sub(1);
        for (k, bytes) in mat.lines().enumerate() {
            let text = String::from_utf8_lossy(strip_eol(bytes));
            let mut cols = Utf16Cols {
                line: &text,
                byte: 0,
                units: 0,
            };
            let mut full = false;
            find_in_line(self.matcher, &text, |s, e| {
                if self.out.len() >= self.max {
                    full = true;
                    return false;
                }
                let (start, end) = (cols.at(s), cols.at(e));
                self.out.push(Match {
                    path: self.path.to_string(),
                    line: (first + k as u64) as u32,
                    start,
                    end,
                    preview: preview(&text),
                });
                true
            });
            if full {
                self.stopped = true;
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// True when the file starts with a NUL byte in its first 8 KiB (and no UTF-16 byte order
/// mark), the same test as opening a file. Leaves the file at its start.
fn looks_binary(f: &mut File) -> io::Result<bool> {
    let mut head = Vec::with_capacity(SNIFF_BYTES);
    Read::by_ref(f)
        .take(SNIFF_BYTES as u64)
        .read_to_end(&mut head)?;
    f.rewind()?;
    let utf16 = head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF]);
    Ok(!utf16 && head.contains(&0))
}

enum Plan {
    Open {
        id: u64,
        revision: u64,
        edits: Vec<TextEdit>,
    },
    Closed {
        path: std::path::PathBuf,
        bytes: Vec<u8>,
    },
}

/// A file `replace_all` changed: an open one has its buffer's new revision and the lines
/// that changed; a closed one, rewritten on disk, has revision 0 and no lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replaced {
    pub path: String,
    pub revision: u64,
    pub changed: Option<LineChange>,
}

/// A project search that owns what it needs (the canonical root), so it can run without the
/// workspace: it reads files on disk, never open buffers.
#[derive(Debug, Clone)]
pub struct ProjectSearch {
    pub(crate) root: PathBuf,
}

impl ProjectSearch {
    /// The project's canonical root folder.
    pub fn root(&self) -> &Path {
        &self.root
    }
}

impl Workspace {
    /// Searches the project's files on disk; see `ProjectSearch::search`.
    pub fn search(&self, query: &Query, cancel: &AtomicBool) -> Result<(Vec<Match>, bool), Error> {
        self.project_search().search(query, cancel)
    }

    /// An owned searcher for this project, to search without holding the workspace.
    pub fn project_search(&self) -> ProjectSearch {
        ProjectSearch {
            root: self.root.clone(),
        }
    }
}

/// A search that passed its checks: the compiled pattern and globs, ready to walk.
struct Prepared {
    root: PathBuf,
    matcher: RegexMatcher,
    globs: ignore::overrides::Override,
    max: usize,
}

impl ProjectSearch {
    /// Searches the project's files on disk, honoring ignore rules and the query's globs, skipping
    /// links, binary files and files over `MAX_SEARCH_FILE_BYTES`. The flag is `true` when the
    /// results are incomplete: more than `MAX_SEARCH_MATCHES` matched, or `cancel` was set.
    pub fn search(&self, query: &Query, cancel: &AtomicBool) -> Result<(Vec<Match>, bool), Error> {
        self.search_capped(query, cancel, MAX_SEARCH_MATCHES)
    }

    /// `search` that stops after `max` matches (1 to `MAX_SEARCH_MATCHES`; outside that is
    /// `Invalid`), with the flag set: a host can ask for a first batch and show it at once.
    pub fn search_capped(
        &self,
        query: &Query,
        cancel: &AtomicBool,
        max: usize,
    ) -> Result<(Vec<Match>, bool), Error> {
        self.search_counted(query, cancel, max)
            .map(|(found, truncated, _)| (found, truncated))
    }

    /// `search_capped`, with how many files were skipped because a folder on the way to them
    /// (or the file itself) was a link when it was read (`confined`): never read, never an
    /// error for the whole search.
    pub fn search_counted(
        &self,
        query: &Query,
        cancel: &AtomicBool,
        max: usize,
    ) -> Result<(Vec<Match>, bool, usize), Error> {
        guard(|| {
            let prepared = self.prepare(query, max)?;
            let mut out = Vec::new();
            let (truncated, skipped) = prepared.run(cancel, |found| out.append(found));
            Ok((out, truncated, skipped))
        })
    }

    /// The checks of a search, before any file is read: the cap, the pattern and the globs.
    fn prepare(&self, query: &Query, max: usize) -> Result<Prepared, Error> {
        if !(1..=MAX_SEARCH_MATCHES).contains(&max) {
            return Err(Error::refused(
                Code::BadRequest,
                format!("maxMatches must be 1 to {MAX_SEARCH_MATCHES}"),
            ));
        }
        let matcher = matcher(query)?;
        let mut globs = OverrideBuilder::new(&self.root);
        let negated = query.exclude.iter().map(|g| format!("!{g}"));
        for g in query.include.iter().cloned().chain(negated) {
            if g.is_empty() || g == "!" {
                continue;
            }
            globs
                .add(&g)
                .map_err(|e| Error::refused(Code::BadGlob, format!("pattern {g}: {e}")))?;
        }
        let globs = globs
            .build()
            .map_err(|e| Error::refused(Code::BadGlob, e.to_string()))?;
        Ok(Prepared {
            root: self.root.clone(),
            matcher,
            globs,
            max,
        })
    }
}

impl Prepared {
    /// Walks the project in file-name order and hands each file's matches to `found` as soon
    /// as that file is done (it takes them out of the vector). Returns whether the search
    /// stopped early (at the cap, or because `cancel` was set), and how many files it skipped
    /// because they were reached through a link (or lay in `.git`) when read. Each file is
    /// opened by folder handles from the root (`confined`), never by the walker's path: a
    /// folder swapped for a link after the walker listed it is never read through.
    fn run(self, cancel: &AtomicBool, mut found: impl FnMut(&mut Vec<Match>)) -> (bool, usize) {
        let mut walk = search_walker(&self.root);
        walk.overrides(self.globs)
            .sort_by_file_name(|a, b| a.cmp(b));
        let mut searcher = SearcherBuilder::new()
            .line_number(true)
            .binary_detection(BinaryDetection::quit(0))
            .build();
        let mut left = self.max;
        let mut out = Vec::new();
        let mut skipped = 0usize;
        // The last file's folder handle, used again for the files beside it.
        let mut folder = None;
        for entry in walk.build() {
            if cancel.load(Ordering::Relaxed) {
                return (true, skipped);
            }
            let Ok(entry) = entry else { continue };
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            if entry
                .metadata()
                .map_or(true, |m| m.len() > MAX_SEARCH_FILE_BYTES)
            {
                continue;
            }
            let Some(rel) = rel_of(&self.root, entry.path()) else {
                continue;
            };
            crate::hooks::at("search");
            let opened = crate::confined::entry_reusing(&self.root, &rel, &mut folder)
                .and_then(|e| e.open());
            let mut file = match opened {
                Ok(file) => file,
                Err(e) if matches!(e.code(), Code::LinkInPath | Code::BadPath) => {
                    skipped += 1;
                    continue;
                }
                // Gone meanwhile, or unreadable: skipped like before.
                Err(_) => continue,
            };
            if looks_binary(&mut file).unwrap_or(true) {
                continue;
            }
            let mut sink = Collect {
                matcher: &self.matcher,
                path: &rel,
                out: &mut out,
                max: left,
                cancel,
                stopped: false,
            };
            // A file that cannot be read is skipped, like one that vanished.
            let _ = searcher.search_file(&self.matcher, &file, &mut sink);
            let stopped = sink.stopped;
            left -= out.len().min(left);
            if !out.is_empty() {
                found(&mut out);
                out.clear();
            }
            if stopped {
                return (true, skipped);
            }
        }
        (false, skipped)
    }
}

/// Search jobs running at once in the process.
pub const MAX_RUNNING_SEARCH_JOBS: usize = 16;
static RUNNING_JOBS: AtomicUsize = AtomicUsize::new(0);

/// One running job's place among `MAX_RUNNING_SEARCH_JOBS`, given back when its thread ends.
struct JobSlot;

impl JobSlot {
    fn take() -> Option<Self> {
        RUNNING_JOBS
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < MAX_RUNNING_SEARCH_JOBS).then_some(n + 1)
            })
            .ok()
            .map(|_| JobSlot)
    }
}

impl Drop for JobSlot {
    fn drop(&mut self) {
        RUNNING_JOBS.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct JobState {
    /// Found and not polled yet, in order.
    queue: VecDeque<Match>,
    /// The worker has ended.
    finished: bool,
    truncated: bool,
    skipped: usize,
    /// The worker panicked.
    failed: bool,
}

struct JobShared {
    cancel: AtomicBool,
    state: Mutex<JobState>,
}

impl JobShared {
    fn state(&self) -> MutexGuard<'_, JobState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What one `SearchJob::poll` hands over. `done` is `true` once the search has ended and
/// every match has been handed over; `truncated` is final then (the cap was reached, or the
/// job was cancelled) and `false` before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchBatch {
    pub matches: Vec<Match>,
    pub done: bool,
    pub truncated: bool,
    /// Files skipped because they were reached through a link when read (final once `done`).
    pub skipped: usize,
}

type JobHook = Box<dyn FnMut(&'static str) + Send>;

/// A project search running on the engine's own thread, polled for its matches while it
/// runs: the same walk, order, cap and checks as `ProjectSearch::search_capped`. The matches
/// not polled yet are kept in memory, at most the cap in all. Dropping the job cancels it;
/// the thread ends at the next file (it checks between files and between matching lines).
pub struct SearchJob {
    shared: Arc<JobShared>,
}

impl SearchJob {
    /// Checks the query (as `search_capped` does) and starts the search. `Limit` when
    /// `MAX_RUNNING_SEARCH_JOBS` are running.
    pub fn start(search: ProjectSearch, query: &Query, max: usize) -> Result<Self, Error> {
        Self::spawn(search, query, max, None)
    }

    /// Test hook: `start` with `hook` installed on the worker thread (see `hooks`).
    #[doc(hidden)]
    pub fn __start_hooked(
        search: ProjectSearch,
        query: &Query,
        max: usize,
        hook: JobHook,
    ) -> Result<Self, Error> {
        Self::spawn(search, query, max, Some(hook))
    }

    fn spawn(
        search: ProjectSearch,
        query: &Query,
        max: usize,
        hook: Option<JobHook>,
    ) -> Result<Self, Error> {
        let prepared = guard(|| search.prepare(query, max))?;
        let slot =
            JobSlot::take().ok_or_else(|| Error::Limit("too many searches are running".into()))?;
        let shared = Arc::new(JobShared {
            cancel: AtomicBool::new(false),
            state: Mutex::new(JobState::default()),
        });
        let worker = shared.clone();
        let spawned = std::thread::Builder::new()
            .name("senko-code-search".into())
            .spawn(move || {
                if let Some(hook) = hook {
                    crate::hooks::__set_hook(Some(hook));
                }
                let ran = catch_unwind(AssertUnwindSafe(|| {
                    prepared.run(&worker.cancel, |found| {
                        worker.state().queue.extend(found.drain(..));
                    })
                }));
                // The slot is free before the job reads as finished.
                drop(slot);
                let mut state = worker.state();
                state.finished = true;
                match ran {
                    Ok((truncated, skipped)) => {
                        state.truncated = truncated;
                        state.skipped = skipped;
                    }
                    Err(_) => state.failed = true,
                }
            });
        match spawned {
            Ok(_) => Ok(SearchJob { shared }),
            // The closure, and the slot in it, was dropped with the error.
            Err(e) => Err(Error::Io(e.kind().to_string())),
        }
    }

    /// Takes up to `max` (at least 1) of the matches found since the last poll. Never waits.
    /// `Panic` if the search itself failed.
    pub fn poll(&self, max: usize) -> Result<SearchBatch, Error> {
        if max == 0 {
            return Err(Error::refused(Code::BadRequest, "max must be at least 1"));
        }
        let mut state = self.shared.state();
        if state.failed {
            return Err(Error::Panic);
        }
        let n = max.min(state.queue.len());
        let matches: Vec<Match> = state.queue.drain(..n).collect();
        let done = state.finished && state.queue.is_empty();
        Ok(SearchBatch {
            matches,
            done,
            truncated: done && state.truncated,
            skipped: if done { state.skipped } else { 0 },
        })
    }

    /// Asks the search to stop. What it found stays to be polled, and ends `truncated`.
    pub fn cancel(&self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
    }

    /// The worker has ended (there may still be matches to poll).
    pub fn finished(&self) -> bool {
        self.shared.state().finished
    }
}

impl Drop for SearchJob {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl Workspace {
    /// Replaces every match in `files`. An open file changes through `edit` as one undo step
    /// (and stays unsaved); a closed file is rewritten atomically in its own encoding. Returns
    /// the files that changed with their new revision (0 for closed files). Every file is
    /// checked before any changes, so a bad path or non-text file changes nothing.
    pub fn replace_all(
        &mut self,
        query: &Query,
        replacement: &str,
        files: &[String],
    ) -> Result<Vec<(String, u64)>, Error> {
        let replaced = self.replace_all_reporting(query, replacement, files)?;
        Ok(replaced.into_iter().map(|r| (r.path, r.revision)).collect())
    }

    /// `replace_all`, with the lines that changed in each open file.
    pub fn replace_all_reporting(
        &mut self,
        query: &Query,
        replacement: &str,
        files: &[String],
    ) -> Result<Vec<Replaced>, Error> {
        guard(|| {
            check_replacement(replacement)?;
            let matcher = matcher(query)?;
            let too_much = || Error::Limit("the replace would change too much text".into());
            let mut seen = HashSet::new();
            let mut plans = Vec::new();
            for rel in files {
                let path = self.resolve(rel)?;
                if !seen.insert(path.clone()) {
                    continue;
                }
                let shown = rel_of(&self.root, &path).unwrap_or_default();
                if let Some(&id) = self.by_path.get(&path) {
                    let b = &self.buffers[&id];
                    if b.kind != FileKind::Text {
                        return Err(not_text(&b.kind, &shown));
                    }
                    let mut edits = Vec::new();
                    let mut budget = MAX_OPEN_REPLACE_BYTES;
                    let mut overhead = 0usize;
                    let mut over = false;
                    for n in 0..b.line_count() {
                        let content = b.inner.line_content(n as usize);
                        let line = content
                            .strip_suffix('\n')
                            .map(|l| l.strip_suffix('\r').unwrap_or(l))
                            .unwrap_or(&content);
                        let mut cols = Utf16Cols {
                            line,
                            byte: 0,
                            units: 0,
                        };
                        let ln = n;
                        replace_in_line(
                            &matcher,
                            query,
                            line,
                            replacement,
                            &mut budget,
                            |s, e, text| {
                                overhead += EDIT_COST;
                                let Some(text) =
                                    text.filter(|_| overhead <= MAX_OPEN_REPLACE_BYTES)
                                else {
                                    over = true;
                                    return false;
                                };
                                edits.push(TextEdit {
                                    start: Pos {
                                        line: ln,
                                        col: cols.at(s),
                                    },
                                    end: Pos {
                                        line: ln,
                                        col: cols.at(e),
                                    },
                                    text: text.to_string(),
                                });
                                true
                            },
                        )?;
                        // Text and bookkeeping together stay within the bound.
                        if over
                            || overhead + (MAX_OPEN_REPLACE_BYTES - budget) > MAX_OPEN_REPLACE_BYTES
                        {
                            return Err(too_much());
                        }
                    }
                    if !edits.is_empty() {
                        plans.push((
                            shown,
                            Plan::Open {
                                id,
                                revision: b.revision(),
                                edits,
                            },
                        ));
                    }
                } else {
                    // By folder handles (`confined`): never through a link on the way.
                    let (loaded, _) = buffer::load_at(&self.root, &shown)?;
                    if loaded.kind != FileKind::Text {
                        return Err(not_text(&loaded.kind, &shown));
                    }
                    // The new text is built in one string that never passes the bound: each
                    // piece is measured before it is added, and each replacement is expanded
                    // only into the room that is left.
                    let mut changed = false;
                    let mut out = String::new();
                    let mut over = false;
                    for (i, piece) in loaded.text.split('\n').enumerate() {
                        if i > 0 {
                            out.push('\n');
                        }
                        let (body, cr) = match piece.strip_suffix('\r') {
                            Some(b) => (b, "\r"),
                            None => (piece, ""),
                        };
                        let mut at = 0;
                        let mut room = MAX_REWRITE_BYTES.saturating_sub(out.len());
                        replace_in_line(
                            &matcher,
                            query,
                            body,
                            replacement,
                            &mut room,
                            |s, e, text| {
                                let Some(text) = text else {
                                    over = true;
                                    return false;
                                };
                                if out.len() + (s - at) + text.len() > MAX_REWRITE_BYTES {
                                    over = true;
                                    return false;
                                }
                                changed = true;
                                out.push_str(&body[at..s]);
                                out.push_str(text);
                                at = e;
                                true
                            },
                        )?;
                        if over || out.len() + (piece.len() - at) > MAX_REWRITE_BYTES {
                            return Err(too_much());
                        }
                        out.push_str(&body[at..]);
                        out.push_str(cr);
                    }
                    if changed {
                        let bytes = buffer::encode(&out, loaded.enc)?;
                        plans.push((shown, Plan::Closed { path, bytes }));
                    }
                }
            }
            let mut out = Vec::with_capacity(plans.len());
            for (shown, plan) in plans {
                match plan {
                    Plan::Open {
                        id,
                        revision,
                        edits,
                    } => {
                        let done = self.edit_reporting(id, revision, edits, Origin::Senko)?;
                        out.push(Replaced {
                            path: shown,
                            revision: done.revision,
                            changed: done.changed,
                        });
                    }
                    Plan::Closed { path, bytes } => {
                        // By folder handles at this moment (`confined`): never through a
                        // link that appeared on the way, never into `.git`.
                        let rel = rel_of(&self.root, &path).unwrap_or_default();
                        crate::confined::entry(&self.root, &rel)?.write_atomic(&bytes)?;
                        self.snapshot.note(&self.root, &path);
                        out.push(Replaced {
                            path: shown,
                            revision: 0,
                            changed: None,
                        });
                    }
                }
            }
            Ok(out)
        })
    }
}
