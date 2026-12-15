//! The one place a server's answer is made safe for the host (Task 3a). Every `Event::Result`
//! goes through `shape` before it is queued.
//!
//! **An allowlist per kind.** An answer is decoded into the fields its kind may carry and
//! re-encoded; every other key a server sends is dropped. No raw URI, machine path or opaque
//! server value reaches the host in any kind:
//! - a project file is named by its project path (`path`);
//! - a file outside the project only by an opaque token (`external`, for the person's peek,
//!   `remote::peek`) and its file name (`name`), and only in a definition or references answer
//!   (elsewhere such an entry is dropped and counted);
//! - a refused URI drops its entry;
//! - what a later request must send back to the server (a completion item, a code action with
//!   its `data`, `command` and `arguments`) stays here behind a per-client handle (`resolve`,
//!   `action`), which the host passes back (`LspKind::CompletionResolve { handle }`, ...).
//!
//! **Positions.** Every LSP position (`{"line","character"}`, however the object is shaped)
//! must hold two whole numbers that fit a `u32`, else the answer fails as malformed. One in the
//! request's own document is clamped into its text as the hub has it (past the end: the end of
//! the text; past its line: the line's end; inside a surrogate pair: the pair's start); every
//! range is ordered (`end` at least `start`).
//!
//! **Size.** Lists are cut at `MAX_RESULT_ITEMS` (a completion list is then `isIncomplete`),
//! symbol trees at `MAX_SYMBOL_DEPTH`; every string at `MAX_RESULT_TEXT_BYTES`; an answer still
//! over `MAX_RESULT_BYTES` as JSON fails (`Event::Failed`, "too large"). Tokens and handles are
//! kept only once the answer is accepted.
//!
//! **Adding a kind (Tasks 4a, 5a, 7a, 8a, 9a).** Every `LspKind` has its arm in `shape`'s
//! `match` on the method, calling one function that builds the answer from named fields only
//! (`location`, `completion_item`, `hover`, `code_action`, `workspace_edit`, `symbol`, ...).
//! To narrow or extend a kind, change that function: read a field with the helpers (`text`,
//! `range`, `number`, `flag`), write it under a fixed key, and add the field to the
//! `senko_code.h` Result table and to `only_allowlisted_fields_cross`. A new `LspKind` gets a
//! new arm; an arm left out fails its answers ("no shape"), so nothing unshaped ever passes.

use super::apply::{self, Baseline, HeldEdit, Plan, Unavailable};
use super::docs::Mirror;
use super::paths::{Mapped, PathMap};
use super::{ClientId, MAX_RESULT_ITEMS, docs};
use crate::remote::Machine;
use crate::workspace::Pos;
use lapce_xi_rope::Rope;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasher, RandomState};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// Largest answer handed to the host, as JSON; a larger one fails.
pub const MAX_RESULT_BYTES: usize = 2 << 20;
/// Longest string in an answer (a hover's text included); later tasks cut tighter per field.
pub const MAX_RESULT_TEXT_BYTES: usize = 64 << 10;
/// Most peek tokens a hub keeps (all clients); the least recently handed out go first.
pub const MAX_EXTERNAL_TOKENS: usize = 4_096;
/// Most handles to server values a hub keeps, and their bytes (as JSON); the oldest go first.
pub const MAX_HANDLES: usize = 4_096;
pub const MAX_HANDLE_BYTES: usize = 16 << 20;
/// A server value larger than this as JSON gets no handle (it can't be resolved or run).
pub const MAX_HANDLE_VALUE_BYTES: usize = 64 << 10;
/// Deepest symbol tree kept; deeper children are dropped.
pub const MAX_SYMBOL_DEPTH: usize = 16;
/// Longest display text of a completion item (label, detail, documentation, sort and filter
/// text), cut on a character boundary.
pub const MAX_COMPLETION_TEXT_BYTES: usize = 1 << 10;
/// Longest text a completion inserts (its own or an auto-import edit's); an item with a longer
/// one is dropped, never inserted cut.
pub const MAX_INSERT_BYTES: usize = 16 << 10;
/// Most hover parts, and their text in all.
pub const MAX_HOVER_PARTS: usize = 64;
pub const MAX_HOVER_BYTES: usize = 64 << 10;
/// Most signatures, parameters per signature, and the longest label or documentation.
pub const MAX_SIGNATURES: usize = 16;
pub const MAX_SIGNATURE_PARAMETERS: usize = 64;
pub const MAX_SIGNATURE_TEXT_BYTES: usize = 1 << 10;
/// Snippet parser steps one whole answer may spend (4a/5a review I1); items past it are
/// dropped and the list is `incomplete`.
pub const MAX_ANSWER_SNIPPET_STEPS: usize = 4_000_000;
/// Longest preview line of a definition or reference, in characters (Task 7a).
pub const MAX_PREVIEW_CHARS: usize = 200;
/// Most auto-import edits one completion item may carry; an item with more is dropped.
pub const MAX_ADDITIONAL_EDITS: usize = 32;

/// One file outside the project that a client's definition or references answer named.
#[derive(Debug, Clone)]
struct External {
    client: ClientId,
    /// The clean absolute path on the machine (`Mapped::External`).
    path: String,
    seq: u64,
}

/// A server value a later request sends back (a completion item, a code action).
#[derive(Debug, Clone)]
struct Held {
    client: ClientId,
    value: Value,
    bytes: usize,
}

/// What the hub keeps for answers it handed out: peek tokens and handles, each bound to the
/// client that answered, forgotten when it stops (and with the hub), bounded; and the machine
/// each running client is on, for its peeks.
#[derive(Debug, Default)]
pub(crate) struct Externals {
    by_token: HashMap<String, External>,
    by_path: HashMap<(ClientId, String), String>,
    token_order: BTreeMap<u64, String>,
    handles: HashMap<String, Held>,
    handle_order: BTreeMap<u64, String>,
    handle_bytes: usize,
    next: u64,
    machines: BTreeMap<ClientId, Machine>,
    /// Workspace edits behind handles (`edit`), and previews of them (`preview`), each used
    /// once (`apply.rs`); bounded together by `apply::MAX_HELD_EDIT_BYTES`.
    edits: HashMap<String, (u64, HeldEdit)>,
    previews: HashMap<String, (u64, Plan)>,
}

impl Externals {
    fn seq(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    /// The token for `path` of `client`, kept (or moved to the back) now.
    fn keep_token(&mut self, client: ClientId, path: &str, token: &str) {
        let seq = self.seq();
        if let Some(e) = self.by_token.get_mut(token) {
            self.token_order.remove(&e.seq);
            e.seq = seq;
        } else {
            self.by_token.insert(
                token.to_string(),
                External {
                    client,
                    path: path.to_string(),
                    seq,
                },
            );
            self.by_path
                .insert((client, path.to_string()), token.to_string());
        }
        self.token_order.insert(seq, token.to_string());
        while self.token_order.len() > MAX_EXTERNAL_TOKENS {
            if let Some((_, old)) = self.token_order.pop_first()
                && let Some(e) = self.by_token.remove(&old)
            {
                self.by_path.remove(&(e.client, e.path));
            }
        }
    }

    fn keep_handle(&mut self, client: ClientId, handle: String, value: Value, bytes: usize) {
        let seq = self.seq();
        self.handle_bytes += bytes;
        self.handle_order.insert(seq, handle.clone());
        self.handles.insert(
            handle,
            Held {
                client,
                value,
                bytes,
            },
        );
        while self.handle_order.len() > MAX_HANDLES || self.handle_bytes > MAX_HANDLE_BYTES {
            let Some((_, old)) = self.handle_order.pop_first() else {
                break;
            };
            if let Some(h) = self.handles.remove(&old) {
                self.handle_bytes -= h.bytes;
            }
        }
    }

    fn keep_edit(&mut self, handle: String, held: HeldEdit) {
        let seq = self.seq();
        self.edits.insert(handle, (seq, held));
        self.bound_edits();
    }

    pub(crate) fn take_edit(&mut self, handle: &str) -> Option<HeldEdit> {
        self.edits.remove(handle).map(|(_, h)| h)
    }

    pub(crate) fn keep_preview(&mut self, plan: Plan) -> String {
        let handle = new_id();
        let seq = self.seq();
        self.previews.insert(handle.clone(), (seq, plan));
        self.bound_edits();
        handle
    }

    pub(crate) fn take_preview(&mut self, handle: &str) -> Option<Plan> {
        self.previews.remove(handle).map(|(_, p)| p)
    }

    /// At most `MAX_HELD_EDITS` edits, `MAX_HELD_PREVIEWS` previews, and their bytes, the
    /// oldest dropped first.
    fn bound_edits(&mut self) {
        loop {
            let bytes = self
                .edits
                .values()
                .map(|(_, h)| h.edit.bytes())
                .sum::<usize>()
                + self
                    .previews
                    .values()
                    .map(|(_, p)| p.bytes())
                    .sum::<usize>();
            let over_edits = self.edits.len() > apply::MAX_HELD_EDITS;
            let over_previews = self.previews.len() > apply::MAX_HELD_PREVIEWS;
            if !over_edits && !over_previews && bytes <= apply::MAX_HELD_EDIT_BYTES {
                return;
            }
            let oldest_edit = self
                .edits
                .iter()
                .min_by_key(|(_, (s, _))| *s)
                .map(|(k, (s, _))| (*s, k.clone()));
            let oldest_preview = self
                .previews
                .iter()
                .min_by_key(|(_, (s, _))| *s)
                .map(|(k, (s, _))| (*s, k.clone()));
            match (oldest_edit, oldest_preview) {
                (Some((_, k)), _) if over_edits => drop(self.edits.remove(&k)),
                (_, Some((_, k))) if over_previews => drop(self.previews.remove(&k)),
                (Some((a, k)), Some((b, _))) if a < b => drop(self.edits.remove(&k)),
                (_, Some((_, k))) => drop(self.previews.remove(&k)),
                (Some((_, k)), None) => drop(self.edits.remove(&k)),
                (None, None) => return,
            }
        }
    }

    /// Forgets the handles `client`'s answers left (its process was relaunched: the new one
    /// never sent those values).
    pub(crate) fn forget_handles(&mut self, client: ClientId) {
        self.edits.retain(|_, (_, h)| h.client != client);
        self.previews.retain(|_, (_, p)| p.client != client);
        self.handles.retain(|_, h| h.client != client);
        let handles = &self.handles;
        self.handle_order.retain(|_, h| handles.contains_key(h));
        self.handle_bytes = self.handles.values().map(|h| h.bytes).sum();
    }

    pub(crate) fn set_machine(&mut self, client: ClientId, machine: Machine) {
        self.machines.insert(client, machine);
    }

    /// The machine and path a token stands for, if `client` minted it.
    pub(crate) fn lookup(&self, client: ClientId, token: &str) -> Option<(Machine, String)> {
        let e = self.by_token.get(token).filter(|e| e.client == client)?;
        Some((self.machines.get(&client)?.clone(), e.path.clone()))
    }

    /// The server value behind `handle`, if `client`'s answer gave it.
    pub(crate) fn held(&self, client: ClientId, handle: &str) -> Option<Value> {
        let h = self.handles.get(handle).filter(|h| h.client == client)?;
        Some(h.value.clone())
    }

    /// Forgets everything about the clients `keep` says no to.
    pub(crate) fn retain(&mut self, keep: impl Fn(ClientId) -> bool) {
        let (by_token, by_path) = (&mut self.by_token, &mut self.by_path);
        by_token.retain(|_, e| keep(e.client));
        by_path.retain(|(c, _), _| keep(*c));
        let by_token = &self.by_token;
        self.token_order.retain(|_, t| by_token.contains_key(t));
        self.handles.retain(|_, h| keep(h.client));
        let handles = &self.handles;
        self.handle_order.retain(|_, h| handles.contains_key(h));
        self.handle_bytes = self.handles.values().map(|h| h.bytes).sum();
        self.machines.retain(|c, _| keep(*c));
        self.edits.retain(|_, (_, h)| keep(h.client));
        self.previews.retain(|_, (_, p)| keep(p.client));
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.by_token.len()
    }
}

/// A fresh 128-bit id from SipHash under the process's random keys over a process-wide
/// counter: never repeated. Tokens and handles are capabilities scoped to one client of one
/// project; their safety rests on that scope and on only the person's tap reaching a peek,
/// not on the hash being unpredictable (std does not promise a cryptographic hash).
fn new_id() -> String {
    static KEYS: OnceLock<RandomState> = OnceLock::new();
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let keys = KEYS.get_or_init(RandomState::new);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    format!(
        "{:016x}{:016x}",
        keys.hash_one((n, 0u8)),
        keys.hash_one((n, 1u8))
    )
}

/// What `shape` needs about the request and its client.
pub(crate) struct Shaping<'a> {
    pub client: ClientId,
    /// The request's method (`textDocument/definition`).
    pub method: &'static str,
    /// Where the request was asked, in its own document.
    pub pos: Option<Pos>,
    pub paths: &'a PathMap,
    /// The request's document: its project path and its text as the hub has it now.
    pub doc: Option<(&'a str, &'a Rope)>,
    /// The code-action kinds asked for (empty: any).
    pub only: &'a [String],
    /// The server resolves code actions (`codeActionProvider.resolveProvider`).
    pub resolve_actions: bool,
    /// What the server knew when asked (edit-producing kinds only): a workspace edit in the
    /// answer is held with it.
    pub baseline: Option<&'a Baseline>,
    /// Every open buffer as the hub has it now: positions in an open file are clamped into
    /// its text, and a location in one gets its preview from it.
    pub mirror: Option<&'a Mirror>,
    pub externals: &'a mut Externals,
}

/// Where a position sits: in the request's own document, or in another file.
#[derive(Clone, Copy, PartialEq)]
enum Scope {
    Own,
    /// Another file open in a buffer (its id in the mirror).
    Open(u64),
    Other,
}

/// Where a URI leads, for the answer.
enum Place {
    Path(String),
    External { token: String, name: String },
}

struct Shaper<'a, 'b> {
    s: &'b Shaping<'a>,
    /// Tokens and handles of this answer, kept only if it is accepted.
    tokens: Vec<(String, String)>,
    handles: Vec<(String, Value, usize)>,
    edits: Vec<(String, HeldEdit)>,
    dropped: u64,
    /// Snippet steps left for this answer.
    snippet_left: usize,
    /// A snippet ran out of `snippet_left`.
    snippet_spent: bool,
}

type Shaped<T> = Result<T, String>;

fn malformed() -> String {
    "the language server's answer was malformed".into()
}

/// The answer as the host may have it, and how many parts were dropped; `Err` is the reason
/// for an `Event::Failed`.
pub(crate) fn shape(raw: Value, s: &mut Shaping) -> Result<(Value, u64), String> {
    let mut sh = Shaper {
        s: &*s,
        tokens: Vec::new(),
        handles: Vec::new(),
        edits: Vec::new(),
        dropped: 0,
        snippet_left: MAX_ANSWER_SNIPPET_STEPS,
        snippet_spent: false,
    };
    let shaped = sh.kind(raw)?;
    let size = serde_json::to_vec(&shaped)
        .map(|v| v.len())
        .unwrap_or(usize::MAX);
    if size > MAX_RESULT_BYTES {
        return Err("the language server's answer is too large".into());
    }
    let (tokens, handles, edits, dropped) = (sh.tokens, sh.handles, sh.edits, sh.dropped);
    let client = s.client;
    for (handle, held) in edits {
        s.externals.keep_edit(handle, held);
    }
    for (token, path) in tokens {
        s.externals.keep_token(client, &path, &token);
    }
    for (handle, value, bytes) in handles {
        s.externals.keep_handle(client, handle, value, bytes);
    }
    Ok((shaped, dropped))
}

fn cut(s: String) -> String {
    cut_to(s, MAX_RESULT_TEXT_BYTES)
}

/// `s` cut to at most `max` bytes, on a character boundary.
fn cut_to(mut s: String, max: usize) -> String {
    if s.len() > max {
        let mut end = max;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
    }
    s
}

/// A string field cut to `max` bytes; `None` when absent or not a string.
fn short(v: &Value, key: &str, max: usize) -> Option<Value> {
    v.get(key)
        .and_then(Value::as_str)
        .map(|s| Value::String(cut_to(s.to_string(), max)))
}

fn utf16_len(s: &str) -> u32 {
    s.encode_utf16().count().min(u32::MAX as usize) as u32
}

/// The byte offset of UTF-16 offset `units` in `s` (inside a surrogate pair: the pair's start;
/// past the end: the end).
fn byte_of_utf16(s: &str, units: u32) -> usize {
    let mut seen = 0u32;
    for (i, c) in s.char_indices() {
        let next = seen + c.len_utf16() as u32;
        if next > units {
            return i;
        }
        seen = next;
    }
    s.len()
}

/// A hover code part's language: a short id of `[A-Za-z0-9_+#.-]` (`rust`, `c++`,
/// `objective-c`), else none. A server's language never reaches a fence line of its own
/// choosing (3a re-review N-m2).
fn language_id(lang: &str) -> Option<String> {
    let ok = (1..=32).contains(&lang.len())
        && lang
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_+#.-".contains(&b));
    ok.then(|| lang.to_string())
}

/// Hover parts, bounded in number and text: `{"text"}` or `{"code","language"?}`.
struct Parts {
    parts: Vec<Value>,
    left: usize,
}

impl Parts {
    fn push(&mut self, kind: &str, text: &str, language: Option<String>) {
        if self.parts.len() == MAX_HOVER_PARTS || self.left == 0 || text.is_empty() {
            return;
        }
        let text = cut_to(text.to_string(), self.left);
        self.left -= text.len();
        let mut part = Map::new();
        part.insert(kind.into(), Value::String(text));
        if let Some(language) = language {
            part.insert("language".into(), Value::String(language));
        }
        self.parts.push(Value::Object(part));
    }

    /// Lines as written, blank lines at either end left out (indentation kept: 4a/5a m7).
    fn text(&mut self, lines: &[&str]) {
        let blank = |l: &&str| l.trim().is_empty();
        let first = lines.iter().position(|l| !blank(l));
        let last = lines.iter().rposition(|l| !blank(l));
        if let (Some(first), Some(last)) = (first, last) {
            self.push("text", &lines[first..=last].join("\n"), None);
        }
    }

    /// Markdown split at its fenced code blocks: the blocks are code parts (their info
    /// string's first word as the language, if it is one), the rest text parts as written.
    fn markdown(&mut self, value: &str) {
        let lines: Vec<&str> = value
            .split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l))
            .collect();
        let mut text: Vec<&str> = Vec::new();
        let mut i = 0;
        while i < lines.len() {
            let Some((fence, n, info)) = fence_open(lines[i]) else {
                text.push(lines[i]);
                i += 1;
                continue;
            };
            self.text(&text);
            text.clear();
            let language = info.split_whitespace().next().and_then(language_id);
            let mut code: Vec<&str> = Vec::new();
            i += 1;
            while i < lines.len() && !fence_close(lines[i], fence, n) {
                code.push(lines[i]);
                i += 1;
            }
            i += 1;
            self.push("code", &code.join("\n"), language);
        }
        self.text(&text);
    }
}

/// A fence opening line (up to 3 spaces, then 3 or more backticks or tildes): the fence
/// character, its count and the info string after it.
fn fence_open(line: &str) -> Option<(char, usize, &str)> {
    let rest = line.trim_start_matches(' ');
    if line.len() - rest.len() > 3 {
        return None;
    }
    let fence = rest.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let n = rest.chars().take_while(|c| *c == fence).count();
    let info = &rest[n..];
    // A backtick fence's info string has no backtick (else it is inline code).
    (n >= 3 && !(fence == '`' && info.contains('`'))).then_some((fence, n, info.trim()))
}

fn fence_close(line: &str, fence: char, n: usize) -> bool {
    let rest = line.trim_start_matches(' ');
    let run = rest.chars().take_while(|c| *c == fence).count();
    line.len() - rest.len() <= 3 && run >= n && rest[run * fence.len_utf8()..].trim().is_empty()
}

/// A string field, cut; `None` when absent or not a string.
fn text(v: &Value, key: &str) -> Option<Value> {
    v.get(key)
        .and_then(Value::as_str)
        .map(|s| Value::String(cut(s.to_string())))
}

/// A whole-number field that fits a `u32`.
fn number(v: &Value, key: &str) -> Option<Value> {
    v.get(key)
        .and_then(Value::as_u64)
        .filter(|n| *n <= u32::MAX as u64)
        .map(Value::from)
}

fn flag(v: &Value, key: &str) -> Option<Value> {
    v.get(key).and_then(Value::as_bool).map(Value::Bool)
}

/// The first `MAX_RESULT_ITEMS` of a list field (none if absent or not a list).
fn list<'v>(v: &'v Value, key: &str) -> &'v [Value] {
    let items = v.get(key).and_then(Value::as_array).map(Vec::as_slice);
    let items = items.unwrap_or(&[]);
    &items[..items.len().min(MAX_RESULT_ITEMS)]
}

/// A server's index into its list, as an index into the kept entries (`kept[i]`); `None` past
/// the list or for a dropped entry.
fn remap(index: Option<Value>, kept: &[Option<usize>]) -> Option<Value> {
    let i = index?.as_u64()? as usize;
    kept.get(i).copied().flatten().map(Value::from)
}

fn put(map: &mut Map<String, Value>, key: &str, value: Option<Value>) {
    if let Some(value) = value {
        map.insert(key.to_string(), value);
    }
}

/// `p` inside `text`: past the last line, the end of the text.
pub(crate) fn clamp_into(text: &Rope, p: Pos) -> Pos {
    docs::clamp_pos(text, p).unwrap_or_else(|| {
        let last = (docs::line_count(text) - 1) as u32;
        docs::clamp_pos(
            text,
            Pos {
                line: last,
                col: u32::MAX,
            },
        )
        .unwrap_or(Pos { line: 0, col: 0 })
    })
}

fn pos_json(p: Pos) -> Value {
    json!({"line": p.line, "character": p.col})
}

/// A location's preview: its line without leading blanks, at most `MAX_PREVIEW_CHARS`
/// characters.
pub(crate) fn preview_line(line: &str) -> String {
    line.trim_start().chars().take(MAX_PREVIEW_CHARS).collect()
}

/// Whether two ranges share text (an empty one: lies strictly inside the other).
pub(crate) fn overlaps(x: (Pos, Pos), y: (Pos, Pos)) -> bool {
    let lt = |p: Pos, q: Pos| (p.line, p.col) < (q.line, q.col);
    lt(x.0, y.1) && lt(y.0, x.1)
}

/// The two ends of a shaped range (`range`'s output).
fn ends(range: &Value) -> (Pos, Pos) {
    let p = |v: &Value| Pos {
        line: v["line"].as_u64().unwrap_or(0) as u32,
        col: v["character"].as_u64().unwrap_or(0) as u32,
    };
    (p(&range["start"]), p(&range["end"]))
}

/// The documentation text of a completion item or signature (`string | MarkupContent`).
fn doc_text(v: Option<&Value>) -> Option<Value> {
    match v? {
        Value::String(s) => Some(Value::String(cut(s.clone()))),
        Value::Object(o) => o
            .get("value")
            .and_then(Value::as_str)
            .map(|s| Value::String(cut(s.to_string()))),
        _ => None,
    }
}

impl Shaper<'_, '_> {
    fn kind(&mut self, raw: Value) -> Shaped<Value> {
        match self.s.method {
            "textDocument/definition" | "textDocument/references" => self.locations(&raw),
            "textDocument/hover" => self.hover(&raw),
            "textDocument/completion" => self.completion(&raw),
            "completionItem/resolve" => {
                let item = self.completion_item(&raw)?;
                item.ok_or_else(|| "the resolved completion item can't be used".to_string())
            }
            "textDocument/signatureHelp" => self.signature_help(&raw),
            "textDocument/prepareRename" => self.prepare_rename(&raw),
            "textDocument/rename" => self.workspace_edit(&raw),
            "textDocument/codeAction" => self.code_actions(&raw),
            "codeAction/resolve" => self.code_action(&raw),
            "textDocument/formatting" | "textDocument/rangeFormatting" => self.format(&raw),
            "textDocument/documentSymbol" => self.symbols(&raw),
            // A kind with no arm: nothing unshaped ever passes.
            _ => Err("no shape for this answer".into()),
        }
    }

    /// A position, checked (two `u32`s) and, in the request's own file, clamped.
    fn pos(&self, v: Option<&Value>, scope: Scope) -> Shaped<Pos> {
        let v = v.ok_or_else(malformed)?;
        let n = |key| {
            v.get(key)
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(malformed)
        };
        let p = Pos {
            line: n("line")?,
            col: n("character")?,
        };
        Ok(match (scope, self.s.doc) {
            (Scope::Own, Some((_, text))) => clamp_into(text, p),
            (Scope::Open(buffer), _) => match self.s.mirror.and_then(|m| m.docs.get(&buffer)) {
                Some(doc) => clamp_into(&doc.text, p),
                None => p,
            },
            _ => p,
        })
    }

    /// A range, its ends checked and clamped, ordered.
    fn range(&self, v: Option<&Value>, scope: Scope) -> Shaped<Value> {
        let v = v.ok_or_else(malformed)?;
        let start = self.pos(v.get("start"), scope)?;
        let end = self.pos(v.get("end"), scope)?;
        let end = if (end.line, end.col) < (start.line, start.col) {
            start
        } else {
            end
        };
        Ok(json!({"start": pos_json(start), "end": pos_json(end)}))
    }

    fn opt_range(&self, v: Option<&Value>, scope: Scope) -> Shaped<Option<Value>> {
        match v {
            None | Some(Value::Null) => Ok(None),
            some => self.range(some, scope).map(Some),
        }
    }

    /// Where `uri` leads: `None` (drop the entry) when refused, or outside the project where no
    /// token may be given (`tokens` false).
    fn place(&mut self, uri: Option<&Value>, tokens: bool) -> Option<(Place, Scope)> {
        match self.s.paths.from_server(uri?.as_str()?) {
            Mapped::Project(rel) => {
                let own = self.s.doc.is_some_and(|(doc, _)| doc == rel);
                let open = self.s.mirror.and_then(|m| m.by_path.get(&rel).copied());
                let scope = match (own, open) {
                    (true, _) => Scope::Own,
                    (false, Some(buffer)) => Scope::Open(buffer),
                    (false, None) => Scope::Other,
                };
                Some((Place::Path(rel), scope))
            }
            Mapped::External(path) if tokens => {
                let name = cut(path.rsplit('/').next().unwrap_or_default().to_string());
                let token = match self.tokens.iter().find(|(_, p)| *p == path) {
                    Some((t, _)) => t.clone(),
                    None => {
                        let known = self.s.externals.by_path.get(&(self.s.client, path.clone()));
                        // A token handed out again is kept (moved to the back) with this answer.
                        let t = known.cloned().unwrap_or_else(new_id);
                        self.tokens.push((t.clone(), path));
                        t
                    }
                };
                Some((Place::External { token, name }, Scope::Other))
            }
            Mapped::External(_) | Mapped::Refused => None,
        }
    }

    /// A handle for a server value the host will send back; `None` if it is too large.
    fn hold(&mut self, value: &Value) -> Option<Value> {
        let bytes = serde_json::to_vec(value).ok()?.len();
        if bytes > MAX_HANDLE_VALUE_BYTES {
            return None;
        }
        let handle = new_id();
        self.handles.push((handle.clone(), value.clone(), bytes));
        Some(Value::String(handle))
    }

    /// Each item of a list answer, `None` entries dropped and counted.
    fn each(
        &mut self,
        items: &[Value],
        mut f: impl FnMut(&mut Self, &Value) -> Shaped<Option<Value>>,
    ) -> Shaped<Value> {
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            match f(self, item)? {
                Some(v) => out.push(v),
                None => self.dropped += 1,
            }
        }
        Ok(Value::Array(out))
    }

    // ---- definition, references (Task 7a) ----

    /// `Location | Location[] | LocationLink[] | null` → `{"locations":[{"path","range",
    /// "preview"?} | {"external","name","range"}],"truncated":b,"dropped":n}`: at most
    /// `MAX_RESULT_ITEMS` (`truncated` when the server sent more); entries Senko does not
    /// follow (a refused URI, no range) dropped and counted (`dropped`); a link gives its
    /// target's selection range. A location in an open file is clamped into its text and
    /// previewed from it here; one in a closed project file is previewed by `wait`
    /// (`locations::fill_previews`), outside every lock.
    fn locations(&mut self, raw: &Value) -> Shaped<Value> {
        let (all, truncated): (Vec<Value>, bool) = match raw {
            Value::Null => (Vec::new(), false),
            Value::Array(items) => (
                items[..items.len().min(MAX_RESULT_ITEMS)].to_vec(),
                items.len() > MAX_RESULT_ITEMS,
            ),
            one => (vec![one.clone()], false),
        };
        let before = self.dropped;
        let locations = self.each(&all, |sh, l| sh.location(l))?;
        Ok(json!({
            "locations": locations,
            "truncated": truncated,
            "dropped": self.dropped - before,
        }))
    }

    fn location(&mut self, l: &Value) -> Shaped<Option<Value>> {
        let (uri, range) = match l.get("targetUri") {
            Some(uri) => (
                Some(uri),
                l.get("targetSelectionRange").or(l.get("targetRange")),
            ),
            None => (l.get("uri"), l.get("range")),
        };
        // An entry with no range is dropped (3a re-review N-m3); a range whose positions are not
        // positions still fails the answer.
        if range.is_none_or(Value::is_null) {
            return Ok(None);
        }
        let Some((place, scope)) = self.place(uri, true) else {
            return Ok(None);
        };
        let mut out = Map::new();
        match place {
            Place::Path(rel) => put(&mut out, "path", Some(Value::String(rel))),
            Place::External { token, name } => {
                put(&mut out, "external", Some(Value::String(token)));
                put(&mut out, "name", Some(Value::String(name)));
            }
        }
        let range = self.range(range, scope)?;
        let text = match scope {
            Scope::Own => self.s.doc.map(|(_, text)| text),
            Scope::Open(buffer) => self
                .s
                .mirror
                .and_then(|m| m.docs.get(&buffer))
                .map(|d| &d.text),
            Scope::Other => None,
        };
        if let Some(text) = text {
            let line = range["start"]["line"].as_u64().unwrap_or(0) as usize;
            let preview = docs::line_text(text, line).unwrap_or_default();
            out.insert("preview".into(), Value::String(preview_line(&preview)));
        }
        out.insert("range".into(), range);
        Ok(Some(Value::Object(out)))
    }

    // ---- hover (Task 5a) ----

    /// `{"parts":[{"text":s} | {"code":s,"language"?:id}],"range"?:R}`: never Markdown for
    /// the host to trust. A `MarkedString` with a language is a code part; Markdown is split
    /// at its fenced code blocks (code parts) and the rest kept as written (text parts, shown
    /// as plain text: no link, URI or HTML acts); plain text is one text part. A language
    /// that is not a short id is dropped. At most `MAX_HOVER_PARTS` parts and
    /// `MAX_HOVER_BYTES` of text in all.
    fn hover(&mut self, raw: &Value) -> Shaped<Value> {
        if raw.is_null() {
            return Ok(Value::Null);
        }
        let contents = raw.get("contents").ok_or_else(malformed)?;
        let mut parts = Parts {
            parts: Vec::new(),
            left: MAX_HOVER_BYTES,
        };
        let one = |v: &Value, parts: &mut Parts| match v {
            Value::String(s) => parts.markdown(s),
            Value::Object(o) => {
                let Some(value) = o.get("value").and_then(Value::as_str) else {
                    return;
                };
                match (o.get("kind").and_then(Value::as_str), o.get("language")) {
                    (Some("plaintext"), _) => parts.push("text", value, None),
                    (Some(_), _) => parts.markdown(value),
                    (None, Some(lang)) => {
                        let lang = lang.as_str().and_then(language_id);
                        parts.push("code", value, lang);
                    }
                    (None, None) => parts.markdown(value),
                }
            }
            _ => {}
        };
        match contents {
            Value::Array(all) => {
                for v in all.iter().take(MAX_RESULT_ITEMS) {
                    one(v, &mut parts);
                }
            }
            v => one(v, &mut parts),
        }
        let mut out = Map::new();
        out.insert("parts".into(), Value::Array(parts.parts));
        put(
            &mut out,
            "range",
            self.opt_range(raw.get("range"), Scope::Own)?,
        );
        Ok(Value::Object(out))
    }

    // ---- completion (Task 5a) ----

    /// `{"incomplete":b,"items":[Item]}` from a list or a bare array. An item that cannot be
    /// one is dropped and counted; items past `MAX_RESULT_ITEMS`, or past what fits the answer
    /// cap, are cut (`incomplete`).
    fn completion(&mut self, raw: &Value) -> Shaped<Value> {
        let (items, incomplete) = match raw {
            Value::Null => (&[][..], false),
            Value::Array(items) => (items.as_slice(), false),
            Value::Object(_) => (
                raw.get("items")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]),
                raw.get("isIncomplete") == Some(&Value::Bool(true)),
            ),
            _ => return Err(malformed()),
        };
        let mut cut_off = items.len() > MAX_RESULT_ITEMS;
        let mut out = Vec::new();
        // Room for the rest of the answer; an item that would pass it ends the list.
        let mut left = MAX_RESULT_BYTES - (64 << 10);
        for i in &items[..items.len().min(MAX_RESULT_ITEMS)] {
            let held = self.handles.len();
            let item = self.completion_item(i)?;
            if self.snippet_spent {
                // The answer's snippet budget is spent: this item and the rest are cut.
                self.handles.truncate(held);
                cut_off = true;
                break;
            }
            let Some(item) = item else {
                self.dropped += 1;
                continue;
            };
            let size = serde_json::to_vec(&item).map_or(usize::MAX, |v| v.len() + 1);
            if size > left {
                // Its handle goes too.
                self.handles.truncate(held);
                cut_off = true;
                break;
            }
            left -= size;
            out.push(item);
        }
        Ok(json!({"incomplete": incomplete || cut_off, "items": out}))
    }

    /// Item = `{"label","kind"?,"detail"?,"documentation"?,"sortText"?,"filterText"?,
    /// "insert","snippet","select"?,"range"?,"additional"?:[Edit],"resolve"?}`: display text
    /// cut at `MAX_COMPLETION_TEXT_BYTES`; `insert` is the text to insert (the edit's, else
    /// `insertText`, else the label), a snippet made plain (`snippet`, with `select` the UTF-16
    /// range in `insert` to select); `range` the edit's range in the request's own file,
    /// clamped; `additional` its auto-import edits in that file, clamped (an edit naming
    /// another file is dropped). `None` (dropped) with no label, no edit text, or a text to
    /// insert over `MAX_INSERT_BYTES`. The item itself (its `data`, `command`) stays behind
    /// `resolve`.
    fn completion_item(&mut self, i: &Value) -> Shaped<Option<Value>> {
        let Some(label) = i.get("label").and_then(Value::as_str) else {
            return Ok(None);
        };
        let mut out = Map::new();
        let display = |v: &Value, key: &str| short(v, key, MAX_COMPLETION_TEXT_BYTES);
        out.insert(
            "label".into(),
            Value::String(cut_to(label.to_string(), MAX_COMPLETION_TEXT_BYTES)),
        );
        put(
            &mut out,
            "kind",
            number(i, "kind").filter(|k| (1..=25).contains(&k.as_u64().unwrap_or(0))),
        );
        put(&mut out, "detail", display(i, "detail"));
        put(
            &mut out,
            "documentation",
            doc_text(i.get("documentation"))
                .and_then(|d| d.as_str().map(str::to_string))
                .map(|d| Value::String(cut_to(d, MAX_COMPLETION_TEXT_BYTES))),
        );
        put(&mut out, "sortText", display(i, "sortText"));
        put(&mut out, "filterText", display(i, "filterText"));
        let edit = i.get("textEdit").filter(|e| !e.is_null());
        let raw = match edit {
            Some(edit) => match edit.get("newText").and_then(Value::as_str) {
                Some(t) => t,
                None => return Ok(None),
            },
            None => i.get("insertText").and_then(Value::as_str).unwrap_or(label),
        };
        if raw.len() > MAX_INSERT_BYTES {
            return Ok(None);
        }
        let snippet = i.get("insertTextFormat").and_then(Value::as_u64) == Some(2);
        if snippet {
            let Some(plain) = super::snippet::plain_within(raw, &mut self.snippet_left) else {
                self.snippet_spent = true;
                return Ok(None);
            };
            out.insert("insert".into(), Value::String(plain.text));
            out.insert("snippet".into(), Value::Bool(true));
            out.insert("select".into(), json!([plain.select.0, plain.select.1]));
        } else {
            out.insert("insert".into(), Value::String(raw.to_string()));
            out.insert("snippet".into(), Value::Bool(false));
        }
        // What `insert` replaces: the edit's range only when it is on one line and holds the
        // request's position (4a/5a review m1), else the word at the caret.
        let mut main = self.s.pos.map(|p| (p, p));
        if let Some(edit) = edit {
            // TextEdit, or InsertReplaceEdit (its insert range).
            let range = edit.get("range").or(edit.get("insert"));
            if range.is_none_or(Value::is_null) {
                return Ok(None);
            }
            let range = self.range(range, Scope::Own)?;
            let (a, b) = ends(&range);
            let holds = self.s.pos.is_some_and(|p| {
                a.line == b.line && a.line == p.line && a.col <= p.col && p.col <= b.col
            });
            if holds {
                main = Some((a, b));
                out.insert("range".into(), range);
            }
        }
        let mut additional = Vec::new();
        let mut taken: Vec<(Pos, Pos)> = Vec::new();
        let mut bytes = 0usize;
        let edits = i
            .get("additionalTextEdits")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        if edits > MAX_ADDITIONAL_EDITS {
            return Ok(None);
        }
        for e in list(i, "additionalTextEdits") {
            let elsewhere = e
                .get("uri")
                .or_else(|| e.get("textDocument").and_then(|d| d.get("uri")));
            if let Some(uri) = elsewhere
                && !matches!(self.place(Some(uri), false), Some((_, Scope::Own)))
            {
                self.dropped += 1;
                continue;
            }
            let (Some(new_text), Some(range)) = (
                e.get("newText").and_then(Value::as_str),
                e.get("range").filter(|r| !r.is_null()),
            ) else {
                self.dropped += 1;
                continue;
            };
            bytes += new_text.len();
            if new_text.len() > MAX_INSERT_BYTES || bytes > MAX_INSERT_BYTES {
                return Ok(None);
            }
            let range = self.range(Some(range), Scope::Own)?;
            // Never over the text `insert` replaces (or the caret), nor over each other.
            let (a, b) = ends(&range);
            if main.is_some_and(|m| overlaps(m, (a, b)))
                || taken.iter().any(|&t| overlaps(t, (a, b)))
            {
                return Ok(None);
            }
            taken.push((a, b));
            additional.push(json!({"range": range, "newText": new_text}));
        }
        if !additional.is_empty() {
            out.insert("additional".into(), Value::Array(additional));
        }
        put(&mut out, "resolve", self.hold(i));
        Ok(Some(Value::Object(out)))
    }

    // ---- signature help (Task 5a) ----

    /// `null | {"signatures":[{"label","documentation"?,"parameters":[{"label","start"?,
    /// "end"?}],"activeParameter"?}],"activeSignature"?,"activeParameter"?}`: plain text cut
    /// at `MAX_SIGNATURE_TEXT_BYTES`; at most `MAX_SIGNATURES` and `MAX_SIGNATURE_PARAMETERS`
    /// each; a parameter is its text with its UTF-16 offsets in the (cut) label: a string
    /// label found in order after the one before (the first after the label's first `(`), an
    /// offset pair (the server's own, preferred) ordered and clamped into the
    /// label; anything else dropped. An active index outside its list is dropped.
    fn signature_help(&mut self, raw: &Value) -> Shaped<Value> {
        if raw.is_null() {
            return Ok(Value::Null);
        }
        let all = list(raw, "signatures");
        let mut signatures = Vec::new();
        // Each server index's kept index (4a/5a review m3): an active index is remapped, and
        // one that pointed at a dropped entry is left out (never another entry's).
        let mut kept_signatures: Vec<Option<usize>> = Vec::new();
        let mut kept_parameters: Vec<Vec<Option<usize>>> = Vec::new();
        for s in &all[..all.len().min(MAX_SIGNATURES)] {
            let Some(label) = s.get("label").and_then(Value::as_str) else {
                self.dropped += 1;
                kept_signatures.push(None);
                kept_parameters.push(Vec::new());
                continue;
            };
            kept_signatures.push(Some(signatures.len()));
            let mut kept: Vec<Option<usize>> = Vec::new();
            let label = cut_to(label.to_string(), MAX_SIGNATURE_TEXT_BYTES);
            let mut parameters = Vec::new();
            // Where the next string label is looked for (UTF-16): in the parameter list, after
            // the label's first `(` when it has one, never in the name before it (final review
            // M4: `value` in `print_value(value)`).
            let mut from = label.find('(').map_or(0, |i| utf16_len(&label[..=i]));
            for p in list(s, "parameters") {
                if parameters.len() == MAX_SIGNATURE_PARAMETERS {
                    break;
                }
                kept.push(None);
                let parameter = match p.get("label") {
                    Some(Value::String(l)) => {
                        let at = byte_of_utf16(&label, from);
                        match label[at..].find(l.as_str()).filter(|_| !l.is_empty()) {
                            Some(found) => {
                                let start = utf16_len(&label[..at + found]);
                                let end = start + utf16_len(l);
                                from = end;
                                json!({"label": l, "start": start, "end": end})
                            }
                            None => json!({
                                "label": cut_to(l.clone(), MAX_SIGNATURE_TEXT_BYTES)
                            }),
                        }
                    }
                    Some(Value::Array(pair)) if pair.len() == 2 => {
                        let n = |v: &Value| v.as_u64().filter(|n| *n <= u32::MAX as u64);
                        let (Some(a), Some(b)) = (n(&pair[0]), n(&pair[1])) else {
                            self.dropped += 1;
                            continue;
                        };
                        let (a, b) = (a.min(b) as u32, a.max(b) as u32);
                        // Clamped into the label (past its end: its end; inside a surrogate
                        // pair: the pair's start).
                        let (x, y) = (byte_of_utf16(&label, a), byte_of_utf16(&label, b));
                        let (a, b) = (utf16_len(&label[..x]), utf16_len(&label[..y]));
                        from = b;
                        json!({"label": &label[x..y], "start": a, "end": b})
                    }
                    _ => {
                        self.dropped += 1;
                        continue;
                    }
                };
                if let Some(slot) = kept.last_mut() {
                    *slot = Some(parameters.len());
                }
                parameters.push(parameter);
            }
            let mut out = Map::new();
            out.insert("label".into(), Value::String(label));
            put(
                &mut out,
                "documentation",
                doc_text(s.get("documentation"))
                    .and_then(|d| d.as_str().map(str::to_string))
                    .map(|d| Value::String(cut_to(d, MAX_SIGNATURE_TEXT_BYTES))),
            );
            out.insert("parameters".into(), Value::Array(parameters));
            put(
                &mut out,
                "activeParameter",
                remap(number(s, "activeParameter"), &kept),
            );
            signatures.push(Value::Object(out));
            kept_parameters.push(kept);
        }
        let mut out = Map::new();
        let server_active = number(raw, "activeSignature").and_then(|n| n.as_u64());
        let active = remap(number(raw, "activeSignature"), &kept_signatures);
        // The active signature's parameters, else the first signature's.
        let at = server_active.unwrap_or(0) as usize;
        let parameters_of = kept_parameters.get(at).cloned().unwrap_or_default();
        let active_parameter = if server_active.is_some() && active.is_none() {
            None
        } else {
            remap(number(raw, "activeParameter"), &parameters_of)
        };
        put(&mut out, "activeSignature", active);
        put(&mut out, "activeParameter", active_parameter);
        out.insert("signatures".into(), Value::Array(signatures));
        Ok(Value::Object(out))
    }

    // ---- rename (Task 8a narrows) ----

    /// `Range | {range, placeholder} | {defaultBehavior} | null`.
    fn prepare_rename(&mut self, raw: &Value) -> Shaped<Value> {
        if raw.is_null() {
            return Ok(Value::Null);
        }
        let mut out = Map::new();
        if raw.get("start").is_some() {
            out.insert("range".into(), self.range(Some(raw), Scope::Own)?);
        } else if raw.get("range").is_some() {
            out.insert("range".into(), self.range(raw.get("range"), Scope::Own)?);
            put(&mut out, "placeholder", text(raw, "placeholder"));
        } else {
            put(&mut out, "defaultBehavior", flag(raw, "defaultBehavior"));
        }
        Ok(Value::Object(out))
    }

    /// `WorkspaceEdit` → `{"edit":handle}` | `{"unavailable":code}` (Task 8a): the edit is
    /// decoded and checked (`apply::decode`) and stays in the engine with the request's
    /// baseline behind a handle for `SE_LSP_PREVIEW_EDIT`; nothing of it crosses.
    fn workspace_edit(&mut self, raw: &Value) -> Shaped<Value> {
        if raw.is_null() {
            return Ok(Value::Null);
        }
        let mut out = Map::new();
        self.held_edit(apply::decode(raw, self.s.paths), &mut out);
        Ok(Value::Object(out))
    }

    /// Holds a decoded edit (`"edit": handle`) or says why it can't be offered
    /// (`"unavailable": code`).
    fn held_edit(
        &mut self,
        decoded: Result<apply::WorkspaceEdit, Unavailable>,
        out: &mut Map<String, Value>,
    ) {
        match (decoded, self.s.baseline) {
            // More edits in one answer than the hub holds: later ones would push out earlier
            // ones of the same list (review m4).
            (Ok(_), Some(_)) if self.edits.len() >= apply::MAX_HELD_EDITS => {
                out.insert("unavailable".into(), json!(Unavailable::TooLarge.code()));
            }
            (Ok(edit), Some(baseline)) => {
                let handle = new_id();
                self.edits.push((
                    handle.clone(),
                    HeldEdit {
                        client: self.s.client,
                        edit,
                        baseline: baseline.clone(),
                    },
                ));
                out.insert("edit".into(), Value::String(handle));
            }
            (Ok(_), None) => {
                out.insert("unavailable".into(), json!(Unavailable::BadEdit.code()));
            }
            (Err(why), _) => {
                out.insert("unavailable".into(), json!(why.code()));
            }
        }
    }

    // ---- code actions (Task 9a) ----

    fn code_actions(&mut self, raw: &Value) -> Shaped<Value> {
        let all = match raw {
            Value::Null => &[][..],
            Value::Array(items) => &items[..items.len().min(MAX_RESULT_ITEMS)],
            _ => return Err(malformed()),
        };
        let only = self.s.only;
        self.each(all, |sh, a| {
            // An action with no title is dropped, not the list (3a re-review N-m3).
            if !a.get("title").is_some_and(Value::is_string) {
                return Ok(None);
            }
            // Only the kinds asked for (organize imports: `source.organizeImports`).
            let kind = a.get("kind").and_then(Value::as_str);
            if !only.is_empty()
                && !kind.is_some_and(|k| {
                    only.iter().any(|o| {
                        k == o
                            || k.strip_prefix(o.as_str())
                                .is_some_and(|r| r.starts_with('.'))
                    })
                })
            {
                return Ok(None);
            }
            sh.code_action(a).map(Some)
        })
    }

    /// `Command | CodeAction` → `{"title","kind"?,"isPreferred"?,"disabled"?:reason,
    /// "edit"?:handle,"action"?:handle,"unavailable"?:code,"commandSkipped"?:true}`.
    /// - An action with an edit: the edit held (`edit`, for `SE_LSP_PREVIEW_EDIT`), or why it
    ///   can't be (`unavailable`). A command it also carries is never run (`commandSkipped`).
    /// - An action with no edit: `action`, the handle to resolve it with
    ///   (`codeActionResolve`), when the server resolves actions; else, and in a resolve's
    ///   answer, `unavailable`: `runsCommand` (only a server command: Senko never runs one) or
    ///   `noEdit`.
    /// - A bare `Command`: `unavailable` `runsCommand`.
    /// - A disabled action: its reason only.
    ///
    /// The server's command, its arguments and `data` stay in the engine.
    fn code_action(&mut self, a: &Value) -> Shaped<Value> {
        let title = text(a, "title").ok_or_else(malformed)?;
        let mut out = Map::new();
        out.insert("title".into(), title);
        if a.get("command").is_some_and(Value::is_string) {
            out.insert("unavailable".into(), json!(Unavailable::RunsCommand.code()));
            return Ok(Value::Object(out));
        }
        put(&mut out, "kind", text(a, "kind"));
        put(&mut out, "isPreferred", flag(a, "isPreferred"));
        let disabled = a.get("disabled").and_then(|d| text(d, "reason"));
        if a.get("disabled").is_some_and(|d| !d.is_null()) {
            out.insert("disabled".into(), disabled.unwrap_or_else(|| json!("")));
            return Ok(Value::Object(out));
        }
        let command = a.get("command").is_some_and(|c| !c.is_null());
        match a.get("edit").filter(|e| !e.is_null()) {
            Some(edit) => {
                self.held_edit(apply::decode(edit, self.s.paths), &mut out);
                if command {
                    out.insert("commandSkipped".into(), Value::Bool(true));
                }
            }
            None if self.s.method == "textDocument/codeAction" && self.s.resolve_actions => {
                put(&mut out, "action", self.hold(a));
            }
            None => {
                let why = if command {
                    Unavailable::RunsCommand
                } else {
                    Unavailable::NoEdit
                };
                out.insert("unavailable".into(), json!(why.code()));
            }
        }
        Ok(Value::Object(out))
    }

    // ---- formatting (Task 9a) ----

    /// `[TextEdit]` for the request's own document → `null` (nothing to change) |
    /// `{"edit":handle}` | `{"unavailable":code}`: held as a workspace edit of that one file.
    fn format(&mut self, raw: &Value) -> Shaped<Value> {
        match raw {
            Value::Null => return Ok(Value::Null),
            Value::Array(items) if items.is_empty() => return Ok(Value::Null),
            Value::Array(_) => {}
            _ => return Err(malformed()),
        }
        let Some((rel, _)) = self.s.doc else {
            return Err(malformed());
        };
        let mut out = Map::new();
        self.held_edit(apply::decode_own(raw, rel), &mut out);
        Ok(Value::Object(out))
    }

    // ---- document symbols (Task 4a narrows) ----

    /// `DocumentSymbol[]` → `[{"name","detail"?,"kind","range","selectionRange","children"}]`;
    /// `SymbolInformation[]` → the same without children, its own file's only.
    fn symbols(&mut self, raw: &Value) -> Shaped<Value> {
        let all = match raw {
            Value::Null => &[][..],
            Value::Array(items) => &items[..items.len().min(MAX_RESULT_ITEMS)],
            _ => return Err(malformed()),
        };
        self.each(all, |sh, s| sh.symbol(s, 0))
    }

    fn symbol(&mut self, s: &Value, depth: usize) -> Shaped<Option<Value>> {
        // A symbol with no name is dropped, not the list (3a re-review N-m3).
        let Some(name) = text(s, "name") else {
            return Ok(None);
        };
        let mut out = Map::new();
        out.insert("name".into(), name);
        put(&mut out, "kind", number(s, "kind"));
        put(&mut out, "detail", text(s, "detail"));
        if let Some(location) = s.get("location") {
            match self.place(location.get("uri"), false) {
                Some((_, Scope::Own)) => {
                    let range = self.range(location.get("range"), Scope::Own)?;
                    out.insert("range".into(), range.clone());
                    out.insert("selectionRange".into(), range);
                    put(&mut out, "containerName", text(s, "containerName"));
                    out.insert("children".into(), json!([]));
                    return Ok(Some(Value::Object(out)));
                }
                _ => return Ok(None),
            }
        }
        out.insert("range".into(), self.range(s.get("range"), Scope::Own)?);
        out.insert(
            "selectionRange".into(),
            self.range(s.get("selectionRange"), Scope::Own)?,
        );
        let children = if depth + 1 < MAX_SYMBOL_DEPTH {
            self.each(list(s, "children"), |sh, c| sh.symbol(c, depth + 1))?
        } else {
            json!([])
        };
        out.insert("children".into(), children);
        Ok(Some(Value::Object(out)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    fn shaped(method: &'static str, raw: Value, ext: &mut Externals) -> Result<Value, String> {
        let paths = PathMap::new(PathBuf::from("/dev/p"), vec!["/m/p".into()]).unwrap();
        let text = Rope::from("ab\nc😀d\n");
        let baseline = Baseline {
            open: Default::default(),
            copied_at: std::time::SystemTime::now(),
        };
        let mut s = Shaping {
            client: 1,
            method,
            pos: None,
            paths: &paths,
            doc: Some(("a.py", &text)),
            mirror: None,
            only: &[],
            resolve_actions: true,
            baseline: Some(&baseline),
            externals: ext,
        };
        shape(raw, &mut s).map(|(v, _)| v)
    }

    #[test]
    fn answers_are_capped_clamped_and_never_carry_a_machine_path() {
        let mut ext = Externals::default();
        let at = |line: u64, col: u64| json!({"line": line, "character": col});
        let raw = json!([
            {"uri": "file:///m/p/a.py", "range": {"start": at(0, 99), "end": at(9, 0)}},
            {"uri": "file:///m/p/b.py", "range": {"start": at(50, 7), "end": at(50, 9)}},
            {"uri": "file:///Users/me/.cargo/x.rs", "range": {"start": at(1, 2), "end": at(1, 3)}},
            {"uri": "https://evil/x", "range": {"start": at(0, 0), "end": at(0, 0)}},
        ]);
        let v =
            shaped("textDocument/definition", raw.clone(), &mut ext).unwrap()["locations"].clone();
        assert_eq!(v.as_array().unwrap().len(), 3, "{v}");
        assert_eq!(v[0]["path"], "a.py");
        assert_eq!(v[0]["range"]["start"], at(0, 2));
        assert_eq!(v[0]["range"]["end"], at(2, 0));
        assert_eq!(v[1]["path"], "b.py");
        assert_eq!(v[1]["range"]["start"], at(50, 7));
        assert_eq!(v[2]["name"], "x.rs");
        let token = v[2]["external"].as_str().unwrap();
        assert_eq!(token.len(), 32);
        assert!(!v.to_string().contains("/Users/me") && !v.to_string().contains("file:"));
        assert_eq!(ext.lookup(1, token).map(|(_, p)| p), None, "no machine yet");
        ext.set_machine(
            1,
            serde_json::from_value(json!({"id": "m", "name": "n", "host": "h", "port": 22,
                "user": "u", "workFolder": "~/w"}))
            .unwrap(),
        );
        assert_eq!(ext.lookup(1, token).unwrap().1, "/Users/me/.cargo/x.rs");
        assert!(ext.lookup(2, token).is_none());
        // Not a location answer: an outside file is dropped, no token minted.
        let before = ext.len();
        let v = shaped(
            "textDocument/rename",
            json!({"changes": {"file:///Users/me/.cargo/x.rs": [], "file:///m/p/b.py": []}}),
            &mut ext,
        )
        .unwrap();
        // Task 8a: an edit naming an outside file is not offered at all, and holds nothing.
        assert_eq!(v, json!({"unavailable": "outsideProject"}));
        assert_eq!(ext.len(), before);
        assert!(ext.edits.is_empty());
        let v = shaped(
            "textDocument/rename",
            json!({"changes": {"file:///m/p/b.py": []}}),
            &mut ext,
        )
        .unwrap();
        let held = ext.take_edit(v["edit"].as_str().unwrap()).unwrap();
        assert_eq!(
            held.edit.files[0].file,
            apply::Origin::Existing("b.py".into())
        );
        assert!(
            ext.take_edit(v["edit"].as_str().unwrap()).is_none(),
            "used once"
        );
        // Text cut; a bad position fails; a huge answer fails.
        let v = shaped(
            "textDocument/hover",
            json!({"contents": "x".repeat(MAX_RESULT_TEXT_BYTES + 9)}),
            &mut ext,
        )
        .unwrap();
        assert_eq!(
            v["parts"][0]["text"].as_str().unwrap().len(),
            MAX_RESULT_TEXT_BYTES
        );
        assert!(
            shaped(
                "textDocument/hover",
                json!({"range": {"start": at(0, 0),
            "end": {"line": -1, "character": 0}}}),
                &mut ext
            )
            .is_err()
        );
        let many: Vec<Value> = (0..100)
            .map(|n| json!({"title": format!("{n}{}", "y".repeat(60 << 10))}))
            .collect();
        assert!(shaped("textDocument/codeAction", json!(many), &mut ext).is_err());
        // An action's edit naming an outside file is unavailable; an action with no edit is
        // resolved by a handle, its opaque data staying behind it.
        let v = shaped(
            "textDocument/codeAction",
            json!([{"title": "t", "edit": {"changes": {"file:///m/p/a.py": [], "file:///etc/x": []}}},
                {"title": "u", "data": {"uri": "file:///etc/x"}}]),
            &mut ext,
        )
        .unwrap();
        assert_eq!(v[0], json!({"title": "t", "unavailable": "outsideProject"}));
        let handle = v[1]["action"].as_str().unwrap();
        assert_eq!(ext.held(1, handle).unwrap()["data"]["uri"], "file:///etc/x");
        assert!(ext.held(2, handle).is_none());
    }

    #[test]
    fn tokens_are_bounded_scoped_and_forgotten() {
        let mut ext = Externals::default();
        ext.keep_token(1, "/x/0", "t0");
        ext.keep_token(2, "/x/0", "u0");
        for n in 1..MAX_EXTERNAL_TOKENS {
            ext.keep_token(1, &format!("/x/{n}"), &format!("t{n}"));
        }
        // Handed out again: moved to the back, so not the next one dropped.
        ext.keep_token(1, "/x/0", "t0");
        ext.keep_token(1, "/x/new", "tnew");
        assert_eq!(ext.len(), MAX_EXTERNAL_TOKENS);
        assert!(ext.by_token.contains_key("t0"));
        assert!(!ext.by_token.contains_key("u0"), "oldest dropped");
        ext.keep_handle(1, "h".into(), json!(1), 1);
        ext.retain(|c| c != 1);
        assert_eq!(ext.len(), 0);
        assert!(ext.held(1, "h").is_none());
    }

    /// Tokens and handles are kept only when the answer is: a too-large one keeps none.
    #[test]
    fn a_failed_answer_keeps_nothing() {
        let mut ext = Externals::default();
        let big: Vec<Value> = (0..2000)
            .map(|n| json!({"title": format!("{n}{}", "z".repeat(1200))}))
            .collect();
        assert!(shaped("textDocument/codeAction", json!(big), &mut ext).is_err());
        assert!(ext.handles.is_empty() && ext.handle_order.is_empty());
        let v = shaped("textDocument/completion", json!([{"label": "a"}]), &mut ext).unwrap();
        assert!(
            ext.held(1, v["items"][0]["resolve"].as_str().unwrap())
                .is_some()
        );
    }

    /// Review 3a Important 1: a position is a position however its object is shaped. An extra
    /// key, a negative, fractional, huge or missing number never slips past the check or the
    /// clamp.
    #[test]
    fn every_position_is_checked_and_clamped() {
        let mut ext = Externals::default();
        let hover = |start: Value| json!({"contents": "x", "range": {"start": start, "end": {"line": 0, "character": 1}}});
        // An extra key: still clamped into the text, and the extra key is gone.
        let v = shaped(
            "textDocument/hover",
            hover(json!({"line": 0, "character": 99, "x": 0})),
            &mut ext,
        )
        .unwrap();
        assert_eq!(
            v["range"]["start"],
            json!({"line": 0, "character": 2}),
            "{v}"
        );
        for bad in [
            json!({"line": 0, "character": -3, "x": 0}),
            json!({"line": 4294967296000u64, "character": 0, "x": 0}),
            json!({"line": 0.5, "character": 0}),
            json!({"line": 0.5, "character": 0, "x": 0}),
            json!({"line": 0, "x": 0}),
            json!({"character": 0, "x": 0}),
            json!({"line": "0", "character": 0}),
        ] {
            assert!(
                shaped("textDocument/hover", hover(bad.clone()), &mut ext).is_err(),
                "{bad}"
            );
        }
        // In a location too, and in a reversed range: ordered after the clamp.
        let v = shaped(
            "textDocument/definition",
            json!([{"uri": "file:///m/p/a.py", "range": {"start": {"line": 1, "character": 9, "y": 1},
                "end": {"line": 0, "character": 0}}}]),
            &mut ext,
        )
        .unwrap()["locations"]
            .clone();
        assert_eq!(
            v[0]["range"],
            json!({"start": {"line": 1, "character": 4}, "end": {"line": 1, "character": 4}}),
            "a reversed range collapses at its start: {v}"
        );
    }

    /// 3a re-review N-m3: one entry with no label, title, name or range is dropped and
    /// counted, not the whole list; a position that is not one still fails the answer.
    #[test]
    fn a_malformed_entry_drops_only_itself() {
        let mut ext = Externals::default();
        let paths = PathMap::new(PathBuf::from("/dev/p"), vec!["/m/p".into()]).unwrap();
        let text = Rope::from("ab\n");
        let r = json!({"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}});
        let mut run = |method: &'static str, raw: Value| {
            let mut s = Shaping {
                client: 1,
                method,
                pos: None,
                paths: &paths,
                doc: Some(("a.py", &text)),
                mirror: None,
                only: &[],
                resolve_actions: true,
                baseline: None,
                externals: &mut ext,
            };
            shape(raw, &mut s)
        };
        let (v, dropped) = run(
            "textDocument/definition",
            json!([{"uri": "file:///m/p/a.py"}, {"uri": "file:///m/p/a.py", "range": r}]),
        )
        .unwrap();
        assert_eq!(
            (v["locations"].as_array().unwrap().len(), dropped),
            (1, 1),
            "{v}"
        );
        let (v, dropped) = run(
            "textDocument/completion",
            json!([{"detail": "no label"}, {"label": 3}, {"label": "ok"}]),
        )
        .unwrap();
        assert_eq!((v["items"].as_array().unwrap().len(), dropped), (1, 2));
        let (v, dropped) = run(
            "textDocument/codeAction",
            json!([{"kind": "quickfix"}, {"title": "t"}]),
        )
        .unwrap();
        assert_eq!((v.as_array().unwrap().len(), dropped), (1, 1));
        let (v, dropped) = run(
            "textDocument/documentSymbol",
            json!([{"range": r, "selectionRange": r}, {"name": "n", "range": r, "selectionRange": r}]),
        )
        .unwrap();
        assert_eq!((v.as_array().unwrap().len(), dropped), (1, 1));
        let bad =
            json!({"start": {"line": -1, "character": 0}, "end": {"line": 0, "character": 0}});
        assert!(
            run(
                "textDocument/definition",
                json!([{"uri": "file:///m/p/a.py", "range": bad}])
            )
            .is_err()
        );
    }

    /// Fix round 1 (review m4): an answer with more edit-carrying actions than the hub holds
    /// marks the rest `tooLarge` instead of pushing out its own earlier edits.
    #[test]
    fn one_answer_never_evicts_its_own_edits() {
        let mut ext = Externals::default();
        let actions: Vec<Value> = (0..apply::MAX_HELD_EDITS + 6)
            .map(|n| json!({"title": format!("a{n}"), "edit": {"changes": {"file:///m/p/a.py": []}}}))
            .collect();
        let v = shaped("textDocument/codeAction", json!(actions), &mut ext).unwrap();
        let v = v.as_array().unwrap();
        for (n, a) in v.iter().enumerate() {
            if n < apply::MAX_HELD_EDITS {
                assert!(ext.take_edit(a["edit"].as_str().unwrap()).is_some(), "{n}");
            } else {
                assert_eq!(a["unavailable"], "tooLarge", "{n}");
            }
        }
    }

    /// 3a re-review N-m4: a relaunch forgets the handles the crashed process's answers left.
    #[test]
    fn forgotten_handles_are_gone() {
        let mut ext = Externals::default();
        ext.keep_handle(1, "h1".into(), json!(1), 1);
        ext.keep_handle(2, "h2".into(), json!(2), 1);
        ext.keep_token(1, "/x", "t");
        ext.forget_handles(1);
        assert!(ext.held(1, "h1").is_none());
        assert!(ext.held(2, "h2").is_some());
        assert_eq!(
            (ext.handle_order.len(), ext.handle_bytes, ext.len()),
            (1, 1, 1)
        );
    }

    /// Review 3a Important 2: only allowlisted fields cross, re-encoded; a server's extra keys,
    /// opaque `data`, commands and `codeDescription.href` never reach the host.
    #[test]
    fn only_allowlisted_fields_cross() {
        let mut ext = Externals::default();
        let r = json!({"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}});
        let v = shaped(
            "textDocument/definition",
            json!([
                {"uri": "file:///m/p/a.py", "range": r, "data": "file:///Users/me/.ssh/id",
                    "x": "/Users/me/secret"},
                {"uri": "file:///Users/me/lib.py", "range": r, "data": {"uri": "file:///Users/me/k"}},
            ]),
            &mut ext,
        )
        .unwrap()["locations"]
            .clone();
        let text = v.to_string();
        assert!(
            !text.contains("/Users/me") && !text.contains("file:"),
            "{text}"
        );
        let keys = |i: usize| {
            let mut k: Vec<String> = v[i].as_object().unwrap().keys().cloned().collect();
            k.sort();
            k
        };
        assert_eq!(keys(0), ["path", "preview", "range"]);
        assert_eq!(keys(1), ["external", "name", "range"]);
        for (method, raw) in [
            (
                "textDocument/completion",
                json!({"items": [{"label": "a", "data": {"uri": "file:///Users/me/k"},
                    "command": {"command": "x", "arguments": ["/Users/me/k"]}}]}),
            ),
            (
                "textDocument/codeAction",
                json!([{"title": "t", "data": "file:///Users/me/k",
                    "command": {"title": "c", "command": "x", "arguments": ["/Users/me/k"]},
                    "diagnostics": [{"codeDescription": {"href": "file:///Users/me/k"},
                        "message": "m", "range": r}]}]),
            ),
            (
                "textDocument/hover",
                json!({"contents": "h", "x": "/Users/me/k"}),
            ),
        ] {
            let v = shaped(method, raw, &mut ext).unwrap();
            assert!(!v.to_string().contains("/Users/me"), "{method}: {v}");
        }
    }
}
