//! Which WordCraft commands may run through Senko.
//!
//! WordCraft's catalog at the pin (504 commands, pinned in `tests/command-ids.txt`) was audited
//! for what can't work, or mustn't run, on a phone: Read Aloud (`speech.rs` starts `say`,
//! `espeak` or PowerShell with `std::process::Command` on a thread of its own), host file paths
//! (WordCraft's `io::open_path`, `io::save_path` and `std::fs`), commands that replace the
//! session's document or open a window, and macros, which run nested commands past this check.
//! A new upstream command fails the pinned list's test until someone classifies it here.
//!
//! Besides the ids, any `path` key whose value is a string, at any depth, is refused: WordCraft
//! reads or writes the host's file system for those (`insert.picture`, `picture.change`,
//! `mailings.recipients`, `review.compare`…), and their byte forms (`data`, `text`) stay
//! available. Unlike in Sheets, a `path` holding an array is allowed: it is a block path inside a
//! document position (`{"story": "body", "path": [0], "off": 3}`), which most selection and
//! paragraph commands take.
use serde_json::Value;

use crate::{Error, ErrorCode, Result};

const SPEECH: &str = "Read Aloud starts a system program from WordCraft's speech module; Senko reads aloud with its own speech.";
const REPLACES: &str = "It replaces the document in the session; each Senko session holds one document.";
const PATHS: &str = "It reads or writes the device's files by path; Senko opens and saves through the bridge.";
const MACROS: &str = "Macros run nested commands past Senko's checks.";

/// Commands Senko blocks, with the reason shown to the caller.
pub const BLOCKED: &[(&str, &str)] = &[
    // speech.rs: the player starts `say` (macOS), PowerShell (Windows) or `espeak` on a worker
    // thread with std::process::Command. Every Read Aloud command reaches its player.
    ("review.readAloud", SPEECH),
    ("readAloud.playPause", SPEECH),
    ("readAloud.next", SPEECH),
    ("readAloud.previous", SPEECH),
    ("readAloud.stop", SPEECH),
    ("readAloud.speed", SPEECH),
    ("readAloud.skipCitations", SPEECH),
    ("readAloud.status", SPEECH),
    // cmd/speech.rs too: finds citations with speech::is_citation_code (no process), blocked
    // with its siblings so nothing in Senko reaches speech.rs.
    ("caret.pastCitation", "It belongs to WordCraft's Read Aloud module, which Senko doesn't use."),
    // Session::set_document: a new, opened or merged document replaces this one.
    ("file.new", REPLACES),
    ("file.open", REPLACES),
    ("file.newFromTemplate", REPLACES),
    ("mailings.finish", REPLACES),
    ("mailings.envelopes", REPLACES),
    ("mailings.labels", REPLACES),
    // Host paths only (io::save_path, io::open_path, std::fs).
    ("file.save", PATHS),
    ("file.saveAs", PATHS),
    ("file.exportPdf", PATHS),
    ("file.exportPng", PATHS),
    ("file.saveTemplate", PATHS),
    ("insert.textFromFile", PATHS),
    // Runs insert.textFromFile with its path.
    ("insert.object", PATHS),
    // Takes only a path (the revised document to combine).
    ("review.combine", PATHS),
    // Windows and the document's own lifetime are the host's.
    ("view.newWindow", "Each Senko session holds one document in one view."),
    ("file.close", "Senko closes documents through the bridge."),
    ("file.print", "Senko prints a PDF from the bridge with the system print sheet."),
    ("tools.recordMacro", MACROS),
    ("tools.macros", MACROS),
];

/// Deepest parameter nesting accepted.
pub const MAX_DEPTH: usize = 32;

pub fn blocked_reason(id: &str) -> Option<&'static str> {
    BLOCKED.iter().find(|(blocked, _)| *blocked == id).map(|(_, why)| *why)
}

/// Refuses, in this order: blocked ids; parameters nested more than [`MAX_DEPTH`] levels; and
/// any `path` key with a string value at any depth (a host file path).
pub fn authorize(id: &str, params: &Value) -> Result<()> {
    if let Some(why) = blocked_reason(id) {
        return Err(Error::new(ErrorCode::Blocked, format!("`{id}` can't run in Senko: {why}")));
    }
    if too_deep(params, 0) {
        return Err(Error::invalid(format!("The parameters of `{id}` are nested more than {MAX_DEPTH} levels deep.")));
    }
    if has_file_path(params) {
        return Err(Error::new(ErrorCode::Blocked, format!("`{id}` can't use a file path in Senko. Pass the data instead.")));
    }
    Ok(())
}

fn too_deep(value: &Value, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return true;
    }
    match value {
        Value::Object(map) => map.values().any(|v| too_deep(v, depth + 1)),
        Value::Array(items) => items.iter().any(|v| too_deep(v, depth + 1)),
        _ => false,
    }
}

/// Called after [`too_deep`], so the recursion is bounded. A `path` that isn't a string (null, or
/// a block path array) is no file path.
fn has_file_path(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.iter().any(|(k, v)| (k == "path" && v.is_string()) || has_file_path(v)),
        Value::Array(items) => items.iter().any(has_file_path),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn blocks_ids_and_file_paths_at_any_depth() {
        for id in ["review.readAloud", "readAloud.status", "file.open", "mailings.finish", "file.saveAs", "tools.macros", "view.newWindow"]
        {
            assert_eq!(authorize(id, &json!({})).unwrap_err().code, ErrorCode::Blocked, "{id}");
        }
        assert_eq!(authorize("insert.picture", &json!({"path": "/etc/hosts"})).unwrap_err().code, ErrorCode::Blocked);
        assert_eq!(authorize("review.compare", &json!({"x": [{"path": "/tmp/a.docx"}]})).unwrap_err().code, ErrorCode::Blocked);
        assert!(authorize("insert.picture", &json!({"data": "AA==", "path": null})).is_ok());
        // Block paths inside positions are not file paths.
        assert!(
            authorize("select.set", &json!({"anchor": {"story": "body", "path": [0], "off": 0}, "focus": {"path": [1], "off": 2}})).is_ok()
        );
        assert!(authorize("document.paragraph", &json!({"path": [3]})).is_ok());
        assert!(authorize("text.insert", &json!({"text": "path"})).is_ok());
    }

    #[test]
    fn deep_parameters_are_invalid() {
        let mut deep = json!("x");
        for _ in 0..=MAX_DEPTH {
            deep = json!([deep]);
        }
        assert_eq!(authorize("text.insert", &json!({"text": deep})).unwrap_err().code, ErrorCode::Invalid);
    }

    #[test]
    fn every_blocked_id_is_listed_once() {
        let mut ids: Vec<&str> = BLOCKED.iter().map(|(id, _)| *id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), BLOCKED.len());
    }
}
