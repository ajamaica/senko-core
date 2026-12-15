//! The diagnostics store: what each client last published for each path, bounded. A publish
//! replaces that client's list for the path. At most `MAX_DIAGNOSTICS_PER_FILE` are kept per
//! client and path (the rest are dropped and the path is marked truncated), messages are cut
//! at `MAX_DIAGNOSTIC_MESSAGE_BYTES`, and at most `MAX_DIAGNOSTIC_FILES` paths are kept.
//!
//! Positions: for a file open in the workspace they are clamped to its text when published and
//! moved with every edit (ranges below an edit shift by its line delta; ones on a line it
//! touches are `stale` until the next publish). For a file not open they are kept as sent: the
//! host clamps them when it shows them, and they are clamped here once the file opens.

use super::{
    ClientId, MAX_DIAGNOSTIC_FILES, MAX_DIAGNOSTIC_MESSAGE_BYTES, MAX_DIAGNOSTIC_STORE_BYTES,
    MAX_DIAGNOSTICS_PER_FILE, MAX_RESULT_ITEMS, Severity,
    paths::{Mapped, PathMap},
    rpc::cut,
};
use crate::workspace::Pos;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

/// Longest `source` or `code` kept.
pub const MAX_DIAGNOSTIC_LABEL_BYTES: usize = 256;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Diagnostic {
    /// Project-relative.
    pub path: String,
    pub start: Pos,
    pub end: Pos,
    pub severity: Severity,
    pub message: String,
    pub source: Option<String>,
    pub code: Option<String>,
    /// An edit touched its range since it was published (Task 1b).
    pub stale: bool,
}

#[derive(Debug, Default)]
struct Entry {
    diagnostics: Vec<Diagnostic>,
    truncated: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Store {
    by_path: BTreeMap<String, HashMap<ClientId, Entry>>,
    /// Publishes dropped because `MAX_DIAGNOSTIC_FILES` paths were held, or cut because the
    /// store reached `MAX_DIAGNOSTIC_STORE_BYTES`.
    pub(crate) dropped_paths: u64,
    bytes: usize,
    /// What the path keys cost (`key_cost` each), kept as paths come and go.
    key_bytes: usize,
}

/// What one path key costs in the store's count.
fn key_cost(path: &str) -> usize {
    path.len() + 64
}

fn size(d: &Diagnostic) -> usize {
    std::mem::size_of::<Diagnostic>()
        + d.path.len()
        + d.message.len()
        + d.source.as_ref().map_or(0, String::len)
        + d.code.as_ref().map_or(0, String::len)
}

impl Store {
    /// Whether any client's diagnostics for `path` are held.
    pub(crate) fn holds(&self, path: &str) -> bool {
        self.by_path.contains_key(path)
    }

    /// Replaces `client`'s diagnostics for `path`. Returns false when the path was not taken
    /// (too many paths). The store never holds more than `MAX_DIAGNOSTIC_STORE_BYTES`: the old
    /// list's room is freed first, then as many of the new ones are kept, in order, as fit; the
    /// rest are dropped and the path is marked truncated (so earlier publishes keep theirs).
    pub(crate) fn publish(
        &mut self,
        client: ClientId,
        path: &str,
        mut diagnostics: Vec<Diagnostic>,
        mut truncated: bool,
    ) -> bool {
        let old = self
            .by_path
            .get(path)
            .and_then(|c| c.get(&client))
            .map_or(0, |e| e.diagnostics.iter().map(size).sum::<usize>());
        let key = if self.by_path.contains_key(path) {
            0
        } else {
            key_cost(path)
        };
        let mut room = MAX_DIAGNOSTIC_STORE_BYTES.saturating_sub(self.bytes() - old + key);
        let fit = diagnostics
            .iter()
            .position(|d| {
                let n = size(d);
                if n > room {
                    return true;
                }
                room -= n;
                false
            })
            .unwrap_or(diagnostics.len());
        let cut = fit < diagnostics.len();
        if cut {
            diagnostics.truncate(fit);
            truncated = true;
            self.dropped_paths += 1;
        }
        if !self.by_path.contains_key(path) {
            if diagnostics.is_empty() && !cut {
                return true;
            }
            if self.by_path.len() >= MAX_DIAGNOSTIC_FILES {
                // Counted once, whether or not it was also cut above.
                if !cut {
                    self.dropped_paths += 1;
                }
                return false;
            }
            self.key_bytes += key_cost(path);
        }
        let clients = self.by_path.entry(path.to_string()).or_default();
        if let Some(old) = clients.remove(&client) {
            self.bytes -= old.diagnostics.iter().map(size).sum::<usize>();
        }
        // A list cut to nothing is kept (empty, truncated) so the path still says so.
        if !diagnostics.is_empty() || cut {
            self.bytes += diagnostics.iter().map(size).sum::<usize>();
            clients.insert(
                client,
                Entry {
                    diagnostics,
                    truncated,
                },
            );
        }
        if clients.is_empty() {
            self.by_path.remove(path);
            self.key_bytes -= key_cost(path);
        }
        true
    }

    /// Forgets everything `client` published; returns the paths that changed.
    pub(crate) fn clear_client(&mut self, client: ClientId) -> Vec<String> {
        let mut changed = Vec::new();
        self.by_path.retain(|path, clients| {
            if let Some(old) = clients.remove(&client) {
                self.bytes -= old.diagnostics.iter().map(size).sum::<usize>();
                changed.push(path.clone());
            }
            if clients.is_empty() {
                self.key_bytes -= key_cost(path);
            }
            !clients.is_empty()
        });
        changed
    }

    /// Runs `f` on every client's list for `path` (keeping the byte count right); returns
    /// whether there were any.
    pub(crate) fn edit(&mut self, path: &str, mut f: impl FnMut(&mut Vec<Diagnostic>)) -> bool {
        let Some(clients) = self.by_path.get_mut(path) else {
            return false;
        };
        for entry in clients.values_mut() {
            let before: usize = entry.diagnostics.iter().map(size).sum();
            f(&mut entry.diagnostics);
            let after: usize = entry.diagnostics.iter().map(size).sum();
            self.bytes = self.bytes - before + after;
        }
        true
    }

    /// Fresh diagnostics for `path` touching lines `first..=last`, at most `max`, in LSP's shape
    /// (a code action request's context).
    pub(crate) fn context(&self, path: &str, first: u32, last: u32, max: usize) -> Vec<Value> {
        let mut out = Vec::new();
        for entry in self.by_path.get(path).into_iter().flat_map(HashMap::values) {
            for d in entry
                .diagnostics
                .iter()
                .filter(|d| !d.stale && d.start.line <= last && d.end.line >= first)
            {
                if out.len() == max {
                    return out;
                }
                let at = |p: Pos| serde_json::json!({"line": p.line, "character": p.col});
                let mut v = serde_json::json!({"range": {"start": at(d.start), "end": at(d.end)}, "severity": d.severity as u8, "message": d.message});
                if let Some(s) = &d.source {
                    v["source"] = Value::String(s.clone());
                }
                if let Some(c) = &d.code {
                    v["code"] = Value::String(c.clone());
                }
                out.push(v);
            }
        }
        out
    }

    pub(crate) fn counts(&self, path: &str) -> (u32, u32) {
        let mut errors = 0u32;
        let mut warnings = 0u32;
        for entry in self.by_path.get(path).into_iter().flat_map(HashMap::values) {
            for d in &entry.diagnostics {
                match d.severity {
                    Severity::Error => errors += 1,
                    Severity::Warning => warnings += 1,
                    _ => {}
                }
            }
        }
        (errors, warnings)
    }

    /// Diagnostics at `min` severity or worse, for one path or all, sorted by path, then
    /// position; at most `MAX_RESULT_ITEMS`. The flag says some were left out (here or when
    /// published).
    pub(crate) fn list(&self, path: Option<&str>, min: Severity) -> (Vec<Diagnostic>, bool) {
        let mut out = Vec::new();
        let mut truncated = false;
        let paths: Box<dyn Iterator<Item = (&String, &HashMap<ClientId, Entry>)>> = match path {
            Some(p) => Box::new(self.by_path.get_key_value(p).into_iter()),
            None => Box::new(self.by_path.iter()),
        };
        for (_, clients) in paths {
            let mut here: Vec<&Diagnostic> = Vec::new();
            for entry in clients.values() {
                truncated |= entry.truncated;
                here.extend(entry.diagnostics.iter().filter(|d| d.severity <= min));
            }
            here.sort_by_key(|d| (d.start.line, d.start.col, d.severity));
            for d in here {
                if out.len() == MAX_RESULT_ITEMS {
                    return (out, true);
                }
                out.push(d.clone());
            }
        }
        (out, truncated || (path.is_none() && self.dropped_paths > 0))
    }

    pub(crate) fn bytes(&self) -> usize {
        self.bytes + self.key_bytes
    }
}

fn position(value: &Value) -> Option<Pos> {
    let line = u32::try_from(value.get("line")?.as_u64()?).ok()?;
    let col = u32::try_from(value.get("character")?.as_u64()?).ok()?;
    Some(Pos { line, col })
}

fn label(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(s) => Some(cut(s, MAX_DIAGNOSTIC_LABEL_BYTES)),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// A `textDocument/publishDiagnostics`'s params, read without trusting them: the path (see
/// `PathMap::from_server`: only a `Project` path is kept), at most `MAX_DIAGNOSTICS_PER_FILE` diagnostics with readable ranges
/// (others are skipped), and whether any were left out. `None` when the params or the URI
/// are unusable.
/// The last item is the document version the server published for, if it said.
pub(crate) fn read_publish(
    paths: &PathMap,
    params: &Value,
) -> Option<(String, Vec<Diagnostic>, bool, Option<u64>)> {
    let Mapped::Project(path) = paths.from_server(params.get("uri")?.as_str()?) else {
        return None;
    };
    let list = params.get("diagnostics")?.as_array()?;
    let mut out = Vec::new();
    let mut truncated = false;
    for item in list {
        if out.len() == MAX_DIAGNOSTICS_PER_FILE {
            truncated = true;
            break;
        }
        let range = item.get("range");
        let (Some(start), Some(end)) = (
            range.and_then(|r| r.get("start")).and_then(position),
            range.and_then(|r| r.get("end")).and_then(position),
        ) else {
            truncated = true;
            continue;
        };
        let (start, end) = if (end.line, end.col) < (start.line, start.col) {
            (start, start)
        } else {
            (start, end)
        };
        let severity = match item.get("severity").and_then(Value::as_u64) {
            None => Severity::Error,
            Some(n) => match Severity::from_lsp(n) {
                Some(s) => s,
                None => {
                    truncated = true;
                    continue;
                }
            },
        };
        let message = item.get("message").and_then(Value::as_str).unwrap_or("");
        out.push(Diagnostic {
            path: path.clone(),
            start,
            end,
            severity,
            message: cut(message, MAX_DIAGNOSTIC_MESSAGE_BYTES),
            source: label(item.get("source")),
            code: label(item.get("code")),
            stale: false,
        });
    }
    Some((
        path,
        out,
        truncated,
        params.get("version").and_then(Value::as_u64),
    ))
}
