//! The person's build machines, over SSH (`russh`, client only): the device's Ed25519 key
//! (`key`), host keys pinned in the host's state folder (`known_hosts`), and the connection
//! itself (`client`): host key checked before anything else is sent, public-key authentication
//! with the device key only (never a password), bounded reads, timeouts and the job's stop flag.
//!
//! The device key's seed is the host's (Keychain, Android Keystore). It is asked of the
//! credential provider at the moment of use, after the host key has passed, held in `Zeroizing`
//! memory while the key signs, and never goes into a result, an error, job output or a log.
//!
//! Git remotes over SSH (`git_transport`) use the same connection: the host key pinned the same
//! way, the device key the only credential, the repository path quoted on the command line.
//!
//! Mirror sync (`sync`, `manifest`) sends the project to a build machine over SFTP on the same
//! connection: only what changed since the last confirmed sync, each file written under a
//! temporary name and renamed, nothing written or removed outside the mirror folder, no link,
//! no `.git/hooks`, and a `.git/config` of the engine's own instead of the device's.
//!
//! A run (`run`) syncs first on the same connection, then runs the person's command in the
//! mirror on a terminal: the engine adds only the `cd` into the quoted mirror, forwards no
//! environment, agent or port, and passes what the machine prints through unchanged.
//!
//! A build machine is untrusted: its banner, key exchange and command output are capped, a
//! silent or stalled machine times out, and nothing it sends reaches an error message.

mod client;
mod git_transport;
mod key;
mod known_hosts;
mod manifest;
mod run;
mod sync;

pub(crate) use client::MAX_COMMAND_BYTES;
pub use client::{
    CONNECT_TIMEOUT_MS, Exec, KEEPALIVE_SECS, MAX_HANDSHAKE_BYTES, MAX_TEST_OUTPUT_BYTES,
    STALL_TIMEOUT_MS, Session, TestResult, Timeouts, connect, connect_with, runtime, test_machine,
};
pub(crate) use git_transport::{Link, SshTarget, ssh_remote};
pub use git_transport::{MAX_SSH_PATH_BYTES, SSH_SCHEME, ssh_transport};
pub use key::{MAX_COMMENT_BYTES, fingerprint, public_key};
pub use known_hosts::{KNOWN_HOSTS_FILE, KnownHosts, MAX_KNOWN_HOSTS};
pub use manifest::{Entry, MAX_MANIFEST_BYTES, Manifest, manifest_path};
pub use run::{
    FolderRunRequest, MAX_RUN_COLS, MAX_RUN_COMMAND_BYTES, MAX_RUN_INPUT_BYTES, MAX_RUN_ROWS,
    RUN_TERM, RunControls, RunInput, RunRequest, RunResult, STOP_GRACE_MS, remote_command,
    run_controls, run_in_work_folder, run_machine, work_folder_command,
};
pub(crate) use run::{login_line, quoted};
pub use sync::{
    MAX_MIRROR_NAME_BYTES, MAX_SYNC_FILE_BYTES, MAX_SYNC_FILES, MAX_WRITES_IN_FLIGHT,
    MIRROR_MARKER, Mirror, MirrorRemote, SyncReport, TEMP_SUFFIX, mirror_path, sync, sync_machine,
};
pub(crate) use sync::{Prepared, prepare as prepare_sync, real_paths, send as send_sync};

use crate::workspace::{Code, Error};
use serde::Deserialize;
use std::net::IpAddr;

/// Longest machine id (a UUID is 36), name, user and work folder.
pub const MAX_MACHINE_ID_BYTES: usize = 64;
pub const MAX_MACHINE_NAME_BYTES: usize = 128;
pub const MAX_USER_BYTES: usize = 64;
pub const MAX_WORK_FOLDER_BYTES: usize = 1024;
/// Longest host name (DNS's limit).
pub const MAX_HOST_BYTES: usize = 253;

/// A build machine as the host stores it. No secret: the device key is the only credential.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Machine {
    /// The host's id for it (a UUID): `[A-Za-z0-9-]`, at most 64 bytes.
    pub id: String,
    /// The person's name for it (shown only).
    pub name: String,
    /// A DNS name or an IP address (IPv6 with or without brackets).
    pub host: String,
    pub port: u16,
    /// `[A-Za-z0-9._-]`, not starting with `-`.
    pub user: String,
    /// Absolute (`/…`) or in the home folder (`~/…`); never `/`, `~`, `~/` or `$HOME` themselves,
    /// never with a `..` part.
    pub work_folder: String,
}

fn bad(message: &str) -> Error {
    Error::refused(Code::BadRequest, message)
}

impl Machine {
    /// `badRequest` for a field that breaks the rules above (the message names the field only).
    pub fn check(&self) -> Result<(), Error> {
        let id_ok = !self.id.is_empty()
            && self.id.len() <= MAX_MACHINE_ID_BYTES
            && self
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-');
        if !id_ok {
            return Err(bad("the machine's id is not usable"));
        }
        if self.name.trim().is_empty()
            || self.name.len() > MAX_MACHINE_NAME_BYTES
            || self.name.chars().any(char::is_control)
        {
            return Err(bad("the machine's name is not usable"));
        }
        host_name(&self.host)?;
        port(self.port)?;
        check_user(&self.user)?;
        check_work_folder(&self.work_folder)
    }

    /// The host as pinned and connected to: lowercase, without a final dot or brackets.
    pub fn host_name(&self) -> Result<String, Error> {
        host_name(&self.host)
    }
}

fn port(port: u16) -> Result<u16, Error> {
    if port == 0 {
        return Err(bad("the port must be 1 to 65535"));
    }
    Ok(port)
}

pub(crate) fn check_user(user: &str) -> Result<(), Error> {
    let ok = !user.is_empty()
        && user.len() <= MAX_USER_BYTES
        && !user.starts_with('-')
        && user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(bad("the user name is not usable"))
    }
}

pub(crate) fn check_work_folder(folder: &str) -> Result<(), Error> {
    let refused =
        || bad("the work folder must be an absolute folder or one in ~/, not / or ~ itself");
    if folder.is_empty()
        || folder.len() > MAX_WORK_FOLDER_BYTES
        || folder.chars().any(char::is_control)
    {
        return Err(refused());
    }
    let rest = if let Some(rest) = folder.strip_prefix("~/") {
        rest
    } else if let Some(rest) = folder.strip_prefix('/') {
        rest
    } else {
        return Err(refused());
    };
    let parts: Vec<&str> = rest
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    if parts.is_empty() || parts.contains(&"..") {
        return Err(refused());
    }
    Ok(())
}

/// A host checked and normalized: an IP address (IPv6 without brackets), or a DNS name in
/// lowercase without a final dot whose labels are 1 to 63 of `[A-Za-z0-9-]`, not starting or
/// ending with `-`. Anything else (`user@host`, `host:port`, spaces, options) is `badRequest`.
pub(crate) fn host_name(host: &str) -> Result<String, Error> {
    let refused = || bad("the host is not a host name or an IP address");
    let bare = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return Ok(ip.to_string());
    }
    if bare.len() != host.len() {
        return Err(refused());
    }
    let name = host.strip_suffix('.').unwrap_or(host);
    let label_ok = |l: &str| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    if name.is_empty() || name.len() > MAX_HOST_BYTES || !name.split('.').all(label_ok) {
        return Err(refused());
    }
    Ok(name.to_ascii_lowercase())
}

/// The known-hosts key of a host and port: `host:port`, with an IPv6 address in brackets.
pub(crate) fn host_key(host: &str, port_number: u16) -> Result<String, Error> {
    let host = host_name(host)?;
    port(port_number)?;
    Ok(if host.contains(':') {
        format!("[{host}]:{port_number}")
    } else {
        format!("{host}:{port_number}")
    })
}
