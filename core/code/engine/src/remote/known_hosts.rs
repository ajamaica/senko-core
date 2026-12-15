//! Pinned host keys: `<stateDir>/known_hosts.json`, `{"host:port": "SHA256:…"}`, in the host's
//! app data (outside every Code shell's view). A key is pinned only by `trust`, which the host
//! calls on the person's tap after showing the fingerprint; connecting never pins anything. A
//! file that cannot be read as pins fails closed: nothing connects, nothing is trusted.

use super::{host_key, key::fingerprint};
use crate::workspace::{Code, Error};
use russh::keys::PublicKey;
use serde_json::json;
use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The file in the state folder.
pub const KNOWN_HOSTS_FILE: &str = "known_hosts.json";
/// Most hosts kept; trusting one more is `limit`.
pub const MAX_KNOWN_HOSTS: usize = 4096;
/// The file is read only up to this size (4096 pins fit in under 400 KiB).
const MAX_FILE_BYTES: u64 = 1 << 20;
const PREFIX: &str = "SHA256:";

#[derive(Debug, Clone, Default)]
pub struct KnownHosts {
    path: PathBuf,
    pins: BTreeMap<String, String>,
}

fn unreadable() -> Error {
    Error::Io("the known hosts file cannot be read".into())
}

/// `SHA256:` and 43 characters of standard base64 without padding (32 bytes).
fn check_fingerprint(fp: &str) -> Result<(), Error> {
    let ok = fp.strip_prefix(PREFIX).is_some_and(|b| {
        b.len() == 43
            && b
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'+' || c == b'/')
            // 43 characters carry 258 bits: the last one holds 4 of the hash's and 2 zero bits.
            && b"AEIMQUYcgkosw048".contains(&b.as_bytes()[42])
    });
    if ok {
        Ok(())
    } else {
        Err(Error::refused(
            Code::BadRequest,
            "a fingerprint is SHA256: and 43 characters of base64",
        ))
    }
}

impl KnownHosts {
    /// The pins in `state_dir` (none yet when the file does not exist).
    pub fn open(state_dir: &Path) -> Result<KnownHosts, Error> {
        let path = state_dir.join(KNOWN_HOSTS_FILE);
        let pins = match std::fs::File::open(&path) {
            Ok(file) => {
                use std::io::Read as _;
                let mut bytes = Vec::new();
                file.take(MAX_FILE_BYTES + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| unreadable())?;
                if bytes.len() as u64 > MAX_FILE_BYTES {
                    return Err(unreadable());
                }
                let pins: BTreeMap<String, String> =
                    serde_json::from_slice(&bytes).map_err(|_| unreadable())?;
                if pins.len() > MAX_KNOWN_HOSTS
                    || pins.values().any(|fp| check_fingerprint(fp).is_err())
                {
                    return Err(unreadable());
                }
                pins
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(_) => return Err(unreadable()),
        };
        Ok(KnownHosts { path, pins })
    }

    /// The pinned fingerprint of `host:port`, if any (`None` too for a host that is not valid).
    pub fn pinned(&self, host: &str, port: u16) -> Option<&str> {
        let key = host_key(host, port).ok()?;
        self.pins.get(&key).map(String::as_str)
    }

    /// `Ok` when `key` is the pinned key of `host:port`; else `hostKeyUnknown` (detail
    /// `{"host","port","fingerprint"}`) or `hostKeyChanged` (detail `{"host","port","expected",
    /// "actual"}`), with the host as it is pinned (lowercase, no brackets).
    pub fn check(&self, host: &str, port: u16, key: &PublicKey) -> Result<(), Error> {
        let name = super::host_name(host)?;
        let actual = fingerprint(key);
        match self.pinned(&name, port) {
            Some(expected) if expected == actual => Ok(()),
            Some(expected) => Err(Error::Detailed {
                code: Code::HostKeyChanged,
                message: "the build machine's host key is not the one trusted before".into(),
                detail: json!({"host": name, "port": port, "expected": expected, "actual": actual}),
            }),
            None => Err(Error::Detailed {
                code: Code::HostKeyUnknown,
                message: "the build machine's host key is not trusted yet".into(),
                detail: json!({"host": name, "port": port, "fingerprint": actual}),
            }),
        }
    }

    /// Pins `fingerprint` for `host:port` and saves the file. The same pin again is fine; a
    /// different pin already there is `hostKeyChanged` (forget it first), so a changed key is
    /// never trusted over the old one in one step. `badRequest` for a malformed host, port or
    /// fingerprint, `limit` past `MAX_KNOWN_HOSTS`, `io` when the file cannot be written.
    pub fn trust(&mut self, host: &str, port: u16, fingerprint: &str) -> Result<(), Error> {
        let key = host_key(host, port)?;
        check_fingerprint(fingerprint)?;
        match self.pins.get(&key) {
            Some(pinned) if pinned == fingerprint => return Ok(()),
            Some(pinned) => {
                return Err(Error::Detailed {
                    code: Code::HostKeyChanged,
                    message: "another host key is trusted for this build machine: forget it first"
                        .into(),
                    detail: json!({
                        "host": super::host_name(host)?, "port": port,
                        "expected": pinned, "actual": fingerprint,
                    }),
                });
            }
            None if self.pins.len() >= MAX_KNOWN_HOSTS => {
                return Err(Error::Limit("too many known hosts".into()));
            }
            None => {}
        }
        let mut pins = self.pins.clone();
        pins.insert(key, fingerprint.to_string());
        self.save(&pins)?;
        self.pins = pins;
        Ok(())
    }

    /// Removes the pin of `host:port` (fine when there is none) and saves the file.
    pub fn forget(&mut self, host: &str, port: u16) -> Result<(), Error> {
        let key = host_key(host, port)?;
        if !self.pins.contains_key(&key) {
            return Ok(());
        }
        let mut pins = self.pins.clone();
        pins.remove(&key);
        self.save(&pins)?;
        self.pins = pins;
        Ok(())
    }

    /// Writes a temporary file beside the real one, syncs it, and renames it over.
    fn save(&self, pins: &BTreeMap<String, String>) -> Result<(), Error> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let failed = || Error::Io("the known hosts file cannot be written".into());
        let dir = self.path.parent().ok_or_else(failed)?;
        let temp = dir.join(format!(
            ".{KNOWN_HOSTS_FILE}.{}.{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let bytes = serde_json::to_vec(pins).map_err(|_| failed())?;
        let written = (|| {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            std::fs::rename(&temp, &self.path)
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&temp);
            return Err(failed());
        }
        Ok(())
    }
}
