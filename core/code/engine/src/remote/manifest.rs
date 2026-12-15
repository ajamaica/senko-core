//! What one build machine's mirror of one project holds, as this device last confirmed it:
//! `<stateDir>/sync/<machine id>/<project id>.json`, `{"version":1,"files":{path: entry}}`.
//!
//! A file is recorded only once the machine confirmed it whole (renamed into place), and a
//! removal only once the machine confirmed it. Each is appended at once to a journal beside the
//! manifest (`<project id>.journal`, one JSON line per change), so a sync cut off at any point,
//! the app included, leaves a record of exactly what reached the machine; the journal is folded
//! into the manifest when a sync ends. A journal line cut short by a crash is the last line and
//! is dropped. Writing the whole manifest after each file would cost a project of many files
//! more than the sync itself.
//!
//! The state folder is the host's, not the agent's, but the paths in it decide what is removed
//! on the person's machine, so every path is checked when read: relative, no empty, `.` or `..`
//! part, no NUL or backslash. `load` calls anything else `invalid` ("damaged"); a sync uses
//! `load_or_lost`, which takes a damaged, cut-short or unreadable manifest as lost state (as a
//! missing state folder): nothing is removed on its word, everything is sent again, and the
//! sync's save replaces it whole, so a damaged manifest never stops later syncs.

use crate::workspace::Error;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Largest manifest or journal read.
pub const MAX_MANIFEST_BYTES: u64 = 64 << 20;
const VERSION: u32 = 1;
const MAX_PATH_BYTES: usize = 4096;

/// One file as the machine has it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Entry {
    pub size: u64,
    /// The device file's modification time when it was read, in nanoseconds since 1970; 0 when
    /// it changed while it was sent (so the next sync compares its bytes).
    pub mtime_ns: i64,
    /// The BLAKE3 hash of the bytes sent, in hex.
    pub blake3: String,
    /// Sent as `0755` (else `0644`).
    pub exec: bool,
    /// A link (its `blake3` is that of `link:<target, project-relative>`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub link: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    version: u32,
    files: BTreeMap<String, Entry>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Line {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    put: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    entry: Option<Entry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    remove: Option<String>,
}

/// The manifest of `project` on `machine` (ids checked by the caller: `[A-Za-z0-9-]`).
pub fn manifest_path(state_dir: &Path, machine_id: &str, project_id: &str) -> PathBuf {
    state_dir
        .join("sync")
        .join(machine_id)
        .join(format!("{project_id}.json"))
}

fn damaged() -> Error {
    Error::Invalid("the sync manifest is damaged".into())
}

fn io(_: std::io::Error) -> Error {
    Error::Io("the sync manifest cannot be written".into())
}

/// A path the manifest may hold: relative, at most 4096 bytes, parts neither empty nor `.` or
/// `..`, no NUL or backslash.
pub(crate) fn usable(rel: &str) -> bool {
    !rel.is_empty()
        && rel.len() <= MAX_PATH_BYTES
        && !rel.contains(['\0', '\\'])
        && rel
            .split('/')
            .all(|p| !p.is_empty() && p != "." && p != "..")
}

/// Reads at most `MAX_MANIFEST_BYTES` of `path`; `None` when it does not exist.
fn read_capped(path: &Path) -> Result<Option<Vec<u8>>, Error> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Error::Io("the sync manifest cannot be read".into())),
    };
    let mut bytes = Vec::new();
    file.take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Io("the sync manifest cannot be read".into()))?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(damaged());
    }
    Ok(Some(bytes))
}

fn hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[derive(Debug, Default)]
pub struct Manifest {
    files: BTreeMap<String, Entry>,
    path: PathBuf,
    journal: Option<File>,
    /// A journal from an earlier sync was replayed: it is folded in before anything is
    /// appended, so a line it lost at its end never sits before new ones.
    replayed: bool,
}

impl Manifest {
    /// The manifest at `path` with its journal replayed; empty when neither exists. `invalid`
    /// for a damaged one (bad JSON, unknown fields, a path that is not `usable`, a bad hash).
    /// `load`, or an empty manifest when it cannot be read or is damaged; `true` then (lost
    /// state). The damaged files are replaced whole at the next save.
    pub fn load_or_lost(path: &Path) -> (Manifest, bool) {
        match Manifest::load(path) {
            Ok(manifest) => (manifest, false),
            Err(_) => (
                Manifest {
                    files: BTreeMap::new(),
                    path: path.to_path_buf(),
                    journal: None,
                    replayed: true,
                },
                true,
            ),
        }
    }

    pub fn load(path: &Path) -> Result<Manifest, Error> {
        let mut files = BTreeMap::new();
        if let Some(bytes) = read_capped(path)? {
            let saved: Saved = serde_json::from_slice(&bytes).map_err(|_| damaged())?;
            if saved.version != VERSION {
                return Err(damaged());
            }
            files = saved.files;
        }
        let journal = read_capped(&path.with_extension("journal"))?;
        let replayed = journal.is_some();
        if let Some(bytes) = journal {
            let lines: Vec<&[u8]> = bytes.split(|b| *b == b'\n').collect();
            let last = lines.len() - 1;
            for (i, line) in lines.into_iter().enumerate() {
                if line.is_empty() {
                    continue;
                }
                match serde_json::from_slice::<Line>(line) {
                    Ok(Line {
                        put: Some(rel),
                        entry: Some(entry),
                        remove: None,
                    }) => {
                        files.insert(rel, entry);
                    }
                    Ok(Line {
                        put: None,
                        entry: None,
                        remove: Some(rel),
                    }) => {
                        files.remove(&rel);
                    }
                    // A line cut short by a crash can only be the last one.
                    Err(_) if i == last => {}
                    _ => return Err(damaged()),
                }
            }
        }
        if !files
            .iter()
            .all(|(rel, entry)| usable(rel) && hex(&entry.blake3))
        {
            return Err(damaged());
        }
        Ok(Manifest {
            files,
            path: path.to_path_buf(),
            journal: None,
            replayed,
        })
    }

    /// The recorded paths, sorted.
    pub fn paths(&self) -> Vec<String> {
        self.files.keys().cloned().collect()
    }

    pub fn get(&self, rel: &str) -> Option<&Entry> {
        self.files.get(rel)
    }

    fn append(&mut self, line: &Line) -> Result<(), Error> {
        if self.journal.is_none() {
            if let Some(dir) = self.path.parent() {
                fs::create_dir_all(dir).map_err(io)?;
            }
            if self.replayed {
                self.write_whole()?;
            }
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.path.with_extension("journal"))
                .map_err(io)?;
            self.journal = Some(file);
        }
        let mut bytes = serde_json::to_vec(line).map_err(|_| damaged())?;
        bytes.push(b'\n');
        self.journal
            .as_mut()
            .expect("opened above")
            .write_all(&bytes)
            .map_err(io)
    }

    /// Records `rel` as confirmed on the machine.
    pub(crate) fn put(&mut self, rel: &str, entry: Entry) -> Result<(), Error> {
        self.append(&Line {
            put: Some(rel.to_string()),
            entry: Some(entry.clone()),
            remove: None,
        })?;
        self.files.insert(rel.to_string(), entry);
        Ok(())
    }

    /// Records `rel` as gone from the machine (or no longer Senko's to manage).
    pub(crate) fn remove(&mut self, rel: &str) -> Result<(), Error> {
        if !self.files.contains_key(rel) {
            return Ok(());
        }
        self.append(&Line {
            put: None,
            entry: None,
            remove: Some(rel.to_string()),
        })?;
        self.files.remove(rel);
        Ok(())
    }

    /// Writes the manifest whole (a temporary file in the same folder, synced, renamed) and
    /// drops the journal. Nothing to do when nothing changed.
    pub(crate) fn save(&mut self) -> Result<(), Error> {
        match self.journal.take() {
            Some(journal) => drop(journal),
            None if !self.replayed => return Ok(()),
            None => {}
        }
        self.write_whole()
    }

    fn write_whole(&mut self) -> Result<(), Error> {
        let bytes = serde_json::to_vec(&Saved {
            version: VERSION,
            files: self.files.clone(),
        })
        .map_err(|_| damaged())?;
        // Its own name: no other writer of this manifest ever shares the temporary file.
        static TEMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let temp = self.path.with_extension(format!(
            "json.tmp-{}-{}",
            std::process::id(),
            TEMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let written = (|| {
            let mut file = File::create(&temp)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            fs::rename(&temp, &self.path)
        })();
        if let Err(e) = written {
            let _ = fs::remove_file(&temp);
            return Err(io(e));
        }
        self.replayed = false;
        match fs::remove_file(self.path.with_extension("journal")) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(io(e)),
        }
    }
}
