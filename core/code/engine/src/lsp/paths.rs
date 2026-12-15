//! The map between a project and the folder a language server sees it in: the project's folder
//! on the device (`local_root`) and its mirror on the build machine (`server_roots`, Phase 4's
//! mirror and its `pwd -P`; the first is the one the server is told).
//!
//! Every URI a server sends is untrusted. `from_server` reads it once, strictly, and lexically
//! (nothing on either disk is looked at, no link is followed or trusted):
//! - only `file:` with an empty or `localhost` host; no query, fragment, port or credentials;
//! - percent-escapes decoded exactly once, to UTF-8; an escape that hides a `/` or `\`, and any
//!   NUL or control character, raw or encoded, is refused;
//! - no empty, `.` or `..` segment anywhere (a server never needs one);
//! - bounded: `MAX_URI_BYTES` for the URI, `MAX_NAME_BYTES` per name.
//!
//! What is left is a clean absolute path on the machine. Inside a root (whole segments, the
//! longest root first) it is a `Project` path, relative and clean; outside every root it is
//! `External`: a path on the machine, never a device path, for read-only use on the machine
//! (Task 2b's peek), which every other consumer drops. Anything else is `Refused`, never a
//! panic.
//!
//! `to_server` names only paths under the first root: anything but a clean relative path is
//! refused. On the device a `Project` path becomes a file only through `local_path`, the
//! engine's confinement (links resolved, the result must stay in the project).

use crate::workspace::{Code, Error};
use lsp_types::Url;
use std::path::{Path, PathBuf};

/// Longest URI `from_server` reads.
pub const MAX_URI_BYTES: usize = 8 << 10;
/// Longest decoded path.
pub const MAX_PATH_BYTES: usize = 4 << 10;
/// Longest decoded name (one segment).
pub const MAX_NAME_BYTES: usize = 255;
/// Most roots a map has (the mirror, its resolved form, and a little room).
pub const MAX_ROOTS: usize = 4;

/// Where a server's URI points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mapped {
    /// A project path, relative with `/` separators, clean (no empty, `.` or `..` segment).
    Project(String),
    /// A clean absolute path on the server's machine outside the project. Read-only, read on
    /// that machine only; never a device path.
    External(String),
    /// Not a URI Senko follows: dropped (and counted by the caller).
    Refused,
}

/// A project's path map. Built only through `new`, so its roots are always clean.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathMap {
    local_root: PathBuf,
    /// Each root's segments, decoded.
    roots: Vec<Vec<String>>,
    /// The roots as given (deduplicated), `server_roots[0]` canonical.
    server_roots: Vec<String>,
    /// `server_roots[0]` as a `file://` URI, no trailing `/`.
    root_uri: Url,
}

fn bad_path(message: &str) -> Error {
    Error::refused(Code::BadPath, message)
}

/// A name that may be one segment of a path: not empty, `.` or `..`; no `/`, `\` or control
/// character; at most `MAX_NAME_BYTES`.
fn clean_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name.len() <= MAX_NAME_BYTES
        && !name
            .chars()
            .any(|c| c == '/' || c == '\\' || c.is_control())
}

/// The segments of a clean absolute path (`/a/b`, no trailing `/`), or `None`.
fn absolute_segments(path: &str) -> Option<Vec<String>> {
    let rest = path.strip_prefix('/')?;
    if path.len() > MAX_PATH_BYTES {
        return None;
    }
    let segments: Vec<String> = rest.split('/').map(String::from).collect();
    segments.iter().all(|s| clean_name(s)).then_some(segments)
}

/// Percent-encodes one name for a URI path: unreserved characters stay, every other byte is
/// escaped.
fn encode(name: &str, out: &mut String) {
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Decodes one raw segment's escapes, once. `None` for a malformed escape or bytes that are
/// not UTF-8.
fn decode(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = hex(*bytes.get(i + 1)?)?;
            let lo = hex(*bytes.get(i + 2)?)?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The decoded segments of a server's `file:` URI, or `None` for anything Senko does not follow.
fn uri_segments(uri: &str) -> Option<Vec<String>> {
    if uri.len() > MAX_URI_BYTES {
        return None;
    }
    let (scheme, rest) = uri.split_once(':')?;
    if !scheme.eq_ignore_ascii_case("file") {
        return None;
    }
    let rest = rest.strip_prefix("//")?;
    let slash = rest.find('/')?;
    let (host, path) = rest.split_at(slash);
    if !(host.is_empty() || host.eq_ignore_ascii_case("localhost")) {
        return None;
    }
    // Raw: no query or fragment, no backslash, no control character (a server may send other
    // characters unencoded).
    if path
        .chars()
        .any(|c| matches!(c, '?' | '#' | '\\') || c.is_control())
    {
        return None;
    }
    let mut segments = Vec::new();
    let mut length = 0;
    for raw in path[1..].split('/') {
        let name = decode(raw)?;
        if !clean_name(&name) {
            return None;
        }
        length += name.len() + 1;
        if length > MAX_PATH_BYTES {
            return None;
        }
        segments.push(name);
    }
    Some(segments)
}

impl PathMap {
    /// A map for the project at `local_root` (absolute, on the device) seen by the server at
    /// `server_roots` (clean absolute paths on its machine, at least one name deep; the first is
    /// the one the server is told; repeats are kept once; at most `MAX_ROOTS`). `badPath`
    /// otherwise.
    pub fn new(local_root: PathBuf, server_roots: Vec<String>) -> Result<PathMap, Error> {
        if !local_root.is_absolute() {
            return Err(bad_path("the project folder must be an absolute path"));
        }
        let mut kept: Vec<String> = Vec::new();
        for root in server_roots {
            if !kept.contains(&root) {
                kept.push(root);
            }
        }
        if kept.is_empty() || kept.len() > MAX_ROOTS {
            return Err(bad_path("a path map has 1 to 4 server roots"));
        }
        let mut roots = Vec::with_capacity(kept.len());
        for root in &kept {
            roots.push(
                absolute_segments(root)
                    .ok_or_else(|| bad_path("a server root must be a clean absolute path"))?,
            );
        }
        // A root inside another would give one file two project paths; a mirror and its
        // `pwd -P` never nest.
        for (i, a) in roots.iter().enumerate() {
            if roots
                .iter()
                .enumerate()
                .any(|(j, b)| i != j && a.starts_with(b))
            {
                return Err(bad_path("server roots may not lie inside one another"));
            }
        }
        let mut root_uri = String::from("file://");
        for segment in &roots[0] {
            root_uri.push('/');
            encode(segment, &mut root_uri);
        }
        let root_uri =
            Url::parse(&root_uri).map_err(|_| bad_path("the server root has no file URI"))?;
        Ok(PathMap {
            local_root,
            roots,
            server_roots: kept,
            root_uri,
        })
    }

    /// The project's folder on the device.
    pub fn local_root(&self) -> &Path {
        &self.local_root
    }

    /// The server's roots, the canonical one first.
    pub fn server_roots(&self) -> &[String] {
        &self.server_roots
    }

    /// The project root as the server sees it (`rootUri`, the workspace folder).
    pub fn root_uri(&self) -> Url {
        self.root_uri.clone()
    }

    /// The server's URI for project path `rel`, under the first root. `badPath` for anything
    /// but a clean relative path (empty, absolute, `.`, `..`, empty names, `\`, control
    /// characters), and for a path whose URI `from_server` would refuse as too long (so every
    /// file a server is told about maps back).
    pub fn to_server(&self, rel: &str) -> Result<Url, Error> {
        if rel.is_empty() || rel.len() > MAX_PATH_BYTES || !rel.split('/').all(clean_name) {
            return Err(bad_path("not a clean project path"));
        }
        let root_bytes: usize = self.roots[0].iter().map(|s| s.len() + 1).sum();
        if root_bytes + 1 + rel.len() > MAX_PATH_BYTES {
            return Err(bad_path("the path is too long for a language server"));
        }
        let mut uri = self.root_uri.as_str().to_string();
        for segment in rel.split('/') {
            uri.push('/');
            encode(segment, &mut uri);
        }
        if uri.len() > MAX_URI_BYTES {
            return Err(bad_path("the path is too long for a language server"));
        }
        Url::parse(&uri).map_err(|_| bad_path("not a clean project path"))
    }

    /// Where a server's URI points (see the module doc). Never panics.
    pub fn from_server(&self, uri: &str) -> Mapped {
        let Some(segments) = uri_segments(uri) else {
            return Mapped::Refused;
        };
        let root = self
            .roots
            .iter()
            .filter(|root| segments.len() > root.len() && segments.starts_with(root))
            .max_by_key(|root| root.len());
        match root {
            Some(root) => Mapped::Project(segments[root.len()..].join("/")),
            // The root itself names no file.
            None if self.roots.contains(&segments) => Mapped::Refused,
            None => Mapped::External(format!("/{}", segments.join("/"))),
        }
    }

    /// The device file for project path `rel`: confined to the project folder by the engine's
    /// resolver (links followed, the result must stay inside; `..` and absolute paths refused).
    pub fn local_path(&self, rel: &str) -> Result<PathBuf, Error> {
        if rel.is_empty() || !rel.split('/').all(clean_name) {
            return Err(bad_path("not a clean project path"));
        }
        let root = self
            .local_root
            .canonicalize()
            .map_err(|_| bad_path("the project folder cannot be resolved"))?;
        crate::paths::resolve(&root, rel)
    }
}
