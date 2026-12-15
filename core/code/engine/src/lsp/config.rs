//! The language-server catalogue: which server serves each language and the exact command that
//! starts it on a build machine. Compiled in from `servers/servers.json` (Senko's own data).
//!
//! Phase 5 runs language servers on the person's build machine only: no server runs on the
//! device, nothing is installed or downloaded to it, and every row's host is `Machine`. Rows
//! exist for the gate's languages (`docs/design/code/lsp-gate.md`) and the brief's own
//! build-machine servers (C, Go, Java, Objective-C); every other language (SQL, plain text,
//! JSON, CSS, HTML, YAML, shell, TOML, Markdown) gets the no-server fallback (Task 4a).
//!
//! The command line is fixed: each is an argv of plain words, shown on the start card exactly
//! as written, and never built from project files, server output or model output. What the
//! server then runs is NOT fixed: the project's own files (toolchain files, editor plugins,
//! compiler wrappers, build definitions, the interpreter or SDK the project names) decide which
//! programs and build code run on the machine. The start card must say so (see the 2a report's
//! "For the start card (2b)"); where a cheap server setting turns project code off, the row
//! sets it (rust-analyzer: build scripts, proc macros and check-on-save off).
//!
//! The parser is strict (unknown fields refused), so a device install recipe, download URL,
//! checksum or environment can't slip into a row.

use super::{ClientSpec, Host, Launch, MAX_SERVER_ID_BYTES, paths::PathMap};
use crate::languages::Language;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use std::sync::OnceLock;

/// The shipped catalogue's text.
pub const CATALOGUE: &str = include_str!("../../servers/servers.json");

/// Most commands one row offers (the first one the machine has is used).
pub const MAX_CANDIDATES: usize = 4;
/// Most words in one command.
pub const MAX_ARGV: usize = 8;
/// Longest word in a command, root marker or display name.
pub const MAX_WORD_BYTES: usize = 64;
/// Largest `settings` or `initOptions` value, as JSON.
pub const MAX_OPTIONS_BYTES: usize = 4 << 10;

/// Where a server runs. Build machine only in Phase 5 (the ruling); a device host would be a
/// new variant with its own review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HostKind {
    Machine,
}

/// How a server starts on a build machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RemoteConfig {
    /// Commands to try in order; the host uses the first whose program the machine has
    /// (`command -v`, Task 2b). Shown on the start card exactly.
    pub candidates: Vec<Vec<String>>,
}

/// One server row.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerConfig {
    /// Stable id (`pyright`, `sourcekit-lsp`): `ClientSpec.server`, the bridge's `server`.
    pub id: String,
    /// The server's own name, shown as it is (a product name, not translated).
    pub display_name: String,
    #[serde(serialize_with = "language_names")]
    pub languages: Vec<Language>,
    /// File names that mark a project this server understands (`Cargo.toml`).
    pub root_markers: Vec<String>,
    pub default_host: HostKind,
    pub remote: RemoteConfig,
    /// What `workspace/configuration` answers from, by section.
    pub settings: Option<Value>,
    /// `initialize`'s `initializationOptions`.
    pub init_options: Option<Value>,
}

/// The JSON form, before the languages are looked up.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Row {
    id: String,
    display_name: String,
    languages: Vec<String>,
    root_markers: Vec<String>,
    default_host: HostKind,
    remote: RemoteConfig,
    settings: Option<Value>,
    init_options: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalogue {
    #[serde(default)]
    #[allow(dead_code)]
    comment: Option<String>,
    servers: Vec<Row>,
}

fn language_names<S: Serializer>(languages: &[Language], s: S) -> Result<S::Ok, S::Error> {
    s.collect_seq(languages.iter().map(|l| l.name()))
}

fn language_named(name: &str) -> Option<Language> {
    Language::ALL.into_iter().find(|l| l.name() == name)
}

/// A command word: ASCII letters, digits, `-`, `_` and `.` only (no shell syntax, quoting,
/// spaces, paths or control characters).
fn plain_word(word: &str) -> bool {
    !word.is_empty()
        && word.len() <= MAX_WORD_BYTES
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn check_row(row: &Row) -> Result<(), String> {
    let id = &row.id;
    if id.is_empty()
        || id.len() > MAX_SERVER_ID_BYTES
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(format!("bad server id {id:?}"));
    }
    let name = &row.display_name;
    if name.is_empty() || name.len() > MAX_WORD_BYTES || name.chars().any(|c| c.is_control()) {
        return Err(format!("{id}: bad display name"));
    }
    if row.languages.is_empty() {
        return Err(format!("{id}: no languages"));
    }
    for marker in &row.root_markers {
        if !plain_word(marker) || marker == "." || marker == ".." {
            return Err(format!("{id}: bad root marker {marker:?}"));
        }
    }
    let candidates = &row.remote.candidates;
    if candidates.is_empty() || candidates.len() > MAX_CANDIDATES {
        return Err(format!("{id}: 1 to {MAX_CANDIDATES} commands"));
    }
    for argv in candidates {
        if argv.is_empty() || argv.len() > MAX_ARGV {
            return Err(format!("{id}: a command has 1 to {MAX_ARGV} words"));
        }
        if let Some(bad) = argv.iter().find(|w| !plain_word(w)) {
            return Err(format!("{id}: {bad:?} is not a plain word"));
        }
        if argv[0].starts_with(['-', '.']) {
            return Err(format!("{id}: bad program name {:?}", argv[0]));
        }
    }
    for value in [&row.settings, &row.init_options].into_iter().flatten() {
        if !value.is_object() || value.to_string().len() > MAX_OPTIONS_BYTES {
            return Err(format!("{id}: settings and initOptions are small objects"));
        }
    }
    Ok(())
}

/// Reads a catalogue, refusing anything outside the format: unknown fields, an unknown
/// language or host, a duplicate id, a language in two rows, a command that is not plain words.
pub fn parse_catalogue(text: &str) -> Result<Vec<ServerConfig>, String> {
    let catalogue: Catalogue = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let mut out: Vec<ServerConfig> = Vec::with_capacity(catalogue.servers.len());
    for row in catalogue.servers {
        check_row(&row)?;
        if out.iter().any(|c| c.id == row.id) {
            return Err(format!("duplicate server id {}", row.id));
        }
        let mut languages = Vec::with_capacity(row.languages.len());
        for name in &row.languages {
            let language = language_named(name)
                .ok_or_else(|| format!("{}: unknown language {name:?}", row.id))?;
            if languages.contains(&language) || out.iter().any(|c| c.languages.contains(&language))
            {
                return Err(format!("{}: {name} is served by another row", row.id));
            }
            languages.push(language);
        }
        out.push(ServerConfig {
            id: row.id,
            display_name: row.display_name,
            languages,
            root_markers: row.root_markers,
            default_host: row.default_host,
            remote: row.remote,
            settings: row.settings,
            init_options: row.init_options,
        });
    }
    Ok(out)
}

/// The shipped catalogue. Its tests make sure it parses; if it ever did not, there would be no
/// servers (every language on the fallback), never a panic.
pub fn configs() -> &'static [ServerConfig] {
    static CONFIGS: OnceLock<Vec<ServerConfig>> = OnceLock::new();
    CONFIGS.get_or_init(|| {
        let parsed = parse_catalogue(CATALOGUE);
        debug_assert!(parsed.is_ok(), "servers.json: {parsed:?}");
        parsed.unwrap_or_default()
    })
}

/// The row with this id.
pub fn config(id: &str) -> Option<&'static ServerConfig> {
    configs().iter().find(|c| c.id == id)
}

/// The row serving `language`, or `None` (SQL, plain text: the fallback).
pub fn config_for(language: Language) -> Option<&'static ServerConfig> {
    configs().iter().find(|c| c.languages.contains(&language))
}

impl ServerConfig {
    /// How to start command `candidate` (an index into `remote.candidates`, the one the
    /// machine has) in the project's mirror: the folder is always `paths`' canonical root
    /// (`server_roots()[0]`, clean and absolute by construction: no `..`, `.` or empty names),
    /// so the folder on the card, the `cd` and `rootUri` are one value. The command is the
    /// row's, unchanged; no environment is added. `None` for an index out of range.
    pub fn launch(&self, candidate: usize, paths: &PathMap) -> Option<Launch> {
        let argv = self.remote.candidates.get(candidate)?;
        Some(Launch {
            argv: argv.clone(),
            env: Vec::new(),
            cwd: paths.server_roots().first()?.clone(),
            memory_mib: None,
        })
    }

    /// The hub's spec for this server on build machine `machine` (every row is machine-only):
    /// its id, the LSP language ids it serves, its settings and initialization options, the
    /// project's path map and the launch.
    pub fn client_spec(&self, machine: &str, paths: PathMap, launch: Launch) -> ClientSpec {
        ClientSpec {
            server: self.id.clone(),
            host: Host::Machine {
                id: machine.to_string(),
            },
            languages: self
                .languages
                .iter()
                .map(|l| l.lsp_id().to_string())
                .collect(),
            paths,
            settings: self.settings.clone(),
            initialization_options: self.init_options.clone(),
            launch,
        }
    }
}
