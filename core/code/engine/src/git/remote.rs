//! Network git: fetch and push, and what the clone shares with them (URL rules, the GitHub
//! token, failure codes). Written for Senko.
//!
//! The URL always comes from the host (the remote Senko stores for the project), never from the
//! repository's configuration: the repository may have come with any `url.*.insteadOf`,
//! `remote.*.pushurl`, `http.proxy`, `http.followRedirects` or credential helper, so for a
//! network operation the repository is opened with an **empty** configuration and the remote
//! is an anonymous one for that URL. No redirect to another host and no proxy are ever used.
//! libgit2 runs no hooks.
//!
//! The GitHub token is offered only for `https://github.com` (port 443 or none), once per
//! operation, and only when the server asks; a second ask means it was refused (`auth`). It is
//! held in `Zeroizing` memory for the operation and never written to the repository, a reply,
//! progress or an error: failures carry a fixed message per code, never libgit2's text or
//! anything the server sent, and the server's progress text is not passed on.
//!
//! SSH remotes (`ssh://user@host[:port]/path`, `user@host:path`) go through the engine's own
//! SSH client (`remote::git_transport`): the host key is checked against the pins in the host's
//! state folder before anything else is sent, the device key is the only credential (asked of
//! the provider after the host key passed), and no `core.sshCommand`, ssh config, agent or
//! other key is ever used.
//!
//! A push is never forced. Local refs and remote-tracking refs change only after the server
//! accepted every update, so a failed or dropped push leaves both as they were.

use super::{Git, bad_request, check_ref};
use crate::clone::MAX_URL_BYTES;
use crate::progress::{CancelToken, Progress};
use crate::remote::{Link, SshTarget, ssh_remote};
use crate::workspace::{Code, Error, guard};
use git2::{
    AutotagOption, Cred, CredentialType, ErrorClass, ErrorCode, FetchOptions, FetchPrune,
    ProxyOptions, PushOptions, RemoteCallbacks, RemoteRedirect,
};
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

use super::credentials::{Credentials, Purpose};

/// A fetch stops as `tooLarge` once it has received this many bytes.
pub const MAX_FETCH_BYTES: u64 = crate::clone::MAX_CLONE_BYTES;
/// Longest remote name (`origin`).
pub const MAX_REMOTE_NAME_BYTES: usize = 64;
/// The one host a GitHub token is offered to.
pub const GITHUB_HOST: &str = "github.com";
/// The user name GitHub takes with a token over HTTPS.
const TOKEN_USER: &str = "x-access-token";
/// Progress is reported at most this often (and on every change of phase).
const PROGRESS_EVERY: Duration = Duration::from_millis(100);

/// `SE_GIT_FETCH`: fetches every branch of `url` into `refs/remotes/<remoteName>/*`.
/// `unshallow` fetches the whole history of a shallow repository.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct FetchRequest {
    pub url: String,
    pub remote_name: String,
    #[serde(default)]
    pub unshallow: bool,
}

/// `SE_GIT_PUSH`: pushes commit `expect` (hex, the branch's commit the host showed) as `branch`
/// at `url`, never forced: refused `stale`, with nothing sent, when local `branch` no longer
/// points at `expect`. `setUpstream` makes `<remoteName>/<branch>` the branch's upstream.
/// `outgoing`: what `SE_GIT_OUTGOING` answered and the person was shown; the push then sends
/// only if the list it works out again just before sending is exactly that one.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PushRequest {
    pub url: String,
    pub remote_name: String,
    pub branch: String,
    #[serde(default)]
    pub set_upstream: bool,
    pub expect: String,
    #[serde(default)]
    pub outgoing: Option<PushShown>,
}

/// `SE_GIT_PUSH`'s `"outgoing"`: `SE_GIT_OUTGOING`'s `remoteOid` (null: the remote had no such
/// branch), `count` and `digest`, as the check answered them. JSON
/// `{"remoteOid":hex|null,"count":n,"digest":hex}`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PushShown {
    pub remote_oid: Option<String>,
    pub count: u32,
    pub digest: String,
}

impl PushRequest {
    /// The fields that can be checked without the repository: `badRequest` for a malformed
    /// `expect` or `outgoing`.
    pub fn check(&self) -> Result<(), Error> {
        check_oid(&self.expect)?;
        if let Some(shown) = &self.outgoing {
            shown.parse()?;
        }
        Ok(())
    }
}

impl PushShown {
    fn parse(&self) -> Result<(Option<git2::Oid>, [u8; 32]), Error> {
        let remote = self.remote_oid.as_deref().map(check_oid).transpose()?;
        let digest = self.digest.as_bytes();
        if digest.len() != 64 || !digest.iter().all(u8::is_ascii_hexdigit) {
            return Err(bad_request("outgoing.digest must be 64 hex digits"));
        }
        let mut bytes = [0u8; 32];
        for (i, pair) in digest.chunks(2).enumerate() {
            let hex = std::str::from_utf8(pair).unwrap_or_default();
            bytes[i] = u8::from_str_radix(hex, 16)
                .map_err(|_| bad_request("outgoing.digest must be 64 hex digits"))?;
        }
        Ok((remote, bytes))
    }
}

/// `SE_GIT_OUTGOING`: what a push of commit `expect` (hex) as `branch` to `url` would send, from
/// the remote's own answer for its branch (never `refs/remotes`).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct OutgoingRequest {
    pub url: String,
    pub branch: String,
    pub expect: String,
}

/// How the local commit stands against the remote's branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum OutgoingState {
    /// The remote has no such branch: every commit reachable from `expect` goes.
    New,
    /// The remote's branch is an ancestor of `expect`: the commits between go.
    Ahead,
    /// The remote's branch is `expect`: nothing goes.
    UpToDate,
    /// The remote's branch has commits `expect` doesn't: a push would be refused; pull first.
    Diverged,
}

/// One commit a push would send.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutgoingCommit {
    pub oid: String,
    pub summary: String,
}

/// `remoteOid`: the remote's branch as the remote answered (`None`: no such branch);
/// `commits`: newest first, at most `MAX_OUTGOING_LISTED`; `count`: all of them, exact unless
/// past `MAX_OUTGOING_COUNTED` or cut by a real shallow boundary (`countExact` false: at least
/// that many). `digest`: names this answer (the state, the remote's commit, every commit
/// counted in order, and `.git/shallow` as it was), for `SE_GIT_PUSH`'s `outgoing`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutgoingResult {
    pub remote_oid: Option<String>,
    pub state: OutgoingState,
    pub commits: Vec<OutgoingCommit>,
    pub count: u32,
    pub count_exact: bool,
    pub digest: String,
}

/// Most commits `SE_GIT_OUTGOING` lists, and counts (each counted commit is read, to check
/// its parents are its own).
pub const MAX_OUTGOING_LISTED: usize = 50;
pub const MAX_OUTGOING_COUNTED: u32 = 10_000;

/// The commits a push of `local` would send over `remote` (the remote's branch, `None`: it has
/// none), worked out from the local object store alone.
struct Derived {
    state: OutgoingState,
    commits: Vec<OutgoingCommit>,
    count: u32,
    count_exact: bool,
    digest: [u8; 32],
}

fn history_cut() -> Error {
    Error::refused(
        Code::UnsafeRepo,
        "unsafe repository: the history is cut inside what would be sent: fetch the full history",
    )
}

/// The parents a commit's own bytes name. libgit2 replaces a commit's parents with
/// `.git/shallow`'s grafts when it parses it, so `parent_ids` alone can hide commits.
fn written_parents(commit: &git2::Commit<'_>) -> Vec<git2::Oid> {
    commit
        .raw_header_bytes()
        .split(|b| *b == b'\n')
        .filter_map(|line| line.strip_prefix(b"parent "))
        .filter_map(|hex| std::str::from_utf8(hex).ok())
        .filter_map(|hex| git2::Oid::from_str(hex.trim()).ok())
        .collect()
}

fn derive(r: &super::Repo, local: git2::Oid, remote: Option<git2::Oid>) -> Result<Derived, Error> {
    let state = match remote {
        None => OutgoingState::New,
        Some(remote) if remote == local => OutgoingState::UpToDate,
        Some(remote) => {
            let ancestor = r.repo.find_commit(remote).is_ok()
                && r.repo.graph_descendant_of(local, remote).unwrap_or(false);
            if ancestor {
                OutgoingState::Ahead
            } else {
                OutgoingState::Diverged
            }
        }
    };
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"senko-outgoing-1\0");
    hasher.update(serde_json::to_string(&state).unwrap_or_default().as_bytes());
    hasher.update(b"\0");
    hasher.update(remote.map(|o| o.to_string()).unwrap_or_default().as_bytes());
    hasher.update(b"\0");
    let mut commits = Vec::new();
    let mut count = 0u32;
    let mut count_exact = true;
    if matches!(state, OutgoingState::New | OutgoingState::Ahead) {
        let odb = r.repo.odb().map_err(|e| r.err(e))?;
        let mut walk = r.repo.revwalk().map_err(|e| r.err(e))?;
        walk.set_sorting(git2::Sort::TOPOLOGICAL | git2::Sort::TIME)
            .map_err(|e| r.err(e))?;
        walk.push(local).map_err(|e| r.err(e))?;
        if let (OutgoingState::Ahead, Some(remote)) = (state, remote) {
            walk.hide(remote).map_err(|e| r.err(e))?;
        }
        for oid in walk {
            let oid = oid.map_err(|e| r.err(e))?;
            if count == MAX_OUTGOING_COUNTED {
                count_exact = false;
                break;
            }
            count += 1;
            hasher.update(oid.as_bytes());
            let commit = r.repo.find_commit(oid).map_err(|e| r.err(e))?;
            let written = written_parents(&commit);
            if written != commit.parent_ids().collect::<Vec<_>>() {
                // A graft. One whose real parents are in the object store hides commits a
                // push would send; one at a real shallow boundary (parents absent) cannot.
                if written.iter().any(|p| odb.exists(*p)) {
                    return Err(history_cut());
                }
                count_exact = false;
            }
            if commits.len() < MAX_OUTGOING_LISTED {
                commits.push(OutgoingCommit {
                    oid: oid.to_string(),
                    summary: super::shown_bytes(commit.summary_bytes().unwrap_or_default()),
                });
            }
        }
    }
    hasher.update(format!("\0{count}\0{count_exact}\0shallow\0").as_bytes());
    match std::fs::File::open(r.repo.path().join("shallow")) {
        Ok(mut file) => {
            std::io::copy(&mut file, &mut hasher).map_err(|e| Error::Io(format!("git: {e}")))?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            hasher.update(b"absent");
        }
        Err(e) => return Err(Error::Io(format!("git: {e}"))),
    }
    Ok(Derived {
        state,
        commits,
        count,
        count_exact,
        digest: *hasher.finalize().as_bytes(),
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn push_stale() -> Error {
    Error::refused(
        Code::Stale,
        "what a push would send changed since it was shown: check it again",
    )
}

/// `updated`: remote-tracking refs created or moved; `shallow`: the repository after the fetch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FetchResult {
    pub updated: u32,
    pub shallow: bool,
}

/// What was pushed: the branch, its commit, the remote-tracking branch now at that commit
/// (`origin/feature`), and the branch's upstream after the push (`None` when it has none).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PushResult {
    pub branch: String,
    pub oid: String,
    pub tracking: String,
    pub upstream: Option<String>,
}

/// What a network operation is given: where credentials come from, the one folder `file://`
/// remotes may be in (`SE_CONFIGURE`'s `testRemoteRoot`; none: no `file://` remote), its stop
/// flag and where progress goes.
pub struct Transfer<'a> {
    pub credentials: &'a dyn Credentials,
    pub file_root: Option<&'a Path>,
    pub cancel: &'a CancelToken,
    pub progress: &'a dyn Fn(Progress),
}

/// A remote URL the engine accepted (`remote_url`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteUrl {
    /// What libgit2 is given: the URL as the host sent it, or for `file://` the folder's
    /// real path.
    url: String,
    /// The host a GitHub token may be offered to, when this URL is on GitHub.
    token_host: Option<String>,
    /// For an SSH remote: who to connect as, where, and the repository's path.
    ssh: Option<SshTarget>,
}

impl RemoteUrl {
    /// A URL checked elsewhere (the anonymous clone's own rules), offered no token.
    pub(crate) fn anonymous(url: &str) -> Self {
        Self {
            url: url.to_string(),
            token_host: None,
            ssh: None,
        }
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// `Some("github.com")` for an `https` URL on GitHub (`127.0.0.1` over `http` in tests).
    pub fn token_host(&self) -> Option<&str> {
        self.token_host.as_deref()
    }

    /// Whether this is an SSH remote.
    pub fn is_ssh(&self) -> bool {
        self.ssh.is_some()
    }

    pub(crate) fn ssh(&self) -> Option<&SshTarget> {
        self.ssh.as_ref()
    }
}

fn bad_remote(message: &str) -> Error {
    Error::refused(Code::BadRemote, message)
}

/// Checks a remote URL from the host. Accepted: `https://host[:port]/path` with no user name
/// or password; SSH as `ssh://user@host[:port]/path` or `user@host:path` (the user and host by
/// the build machines' rules, no password, the path without a quote, `!`, `%` or a leading
/// `-`); `file:///path` to an existing folder inside `file_root` (only when one is
/// given). Never a query, a fragment, a backslash, spaces or control characters; at most
/// `MAX_URL_BYTES`. With the `test-remote` feature also `http://127.0.0.1:port/path` (standing
/// for GitHub) and `http://localhost:port/path` (another host). `badRemote` otherwise; the
/// error text never repeats the URL.
pub fn remote_url(url: &str, file_root: Option<&Path>) -> Result<RemoteUrl, Error> {
    const REFUSED: &str =
        "only https:// remotes without a user name or password, or SSH remotes, are used";
    if url.len() > MAX_URL_BYTES {
        return Err(bad_remote("the remote URL is too long"));
    }
    if url
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '\\' | '?' | '#'))
    {
        return Err(bad_remote(REFUSED));
    }
    if let Some(path) = url.strip_prefix("file://") {
        return file_remote(path, file_root);
    }
    if let Some(ssh) = ssh_remote(url) {
        return Ok(RemoteUrl {
            url: url.to_string(),
            token_host: None,
            ssh: Some(ssh?),
        });
    }
    let (rest, plain) = if let Some(rest) = url.strip_prefix("https://") {
        (rest, false)
    } else if let Some(rest) = url.strip_prefix("http://") {
        (rest, true)
    } else {
        return Err(bad_remote(REFUSED));
    };
    let end = rest.find('/').unwrap_or(rest.len());
    let (authority, path) = rest.split_at(end);
    let (host, port) = split_authority(authority).ok_or_else(|| bad_remote(REFUSED))?;
    if !path.starts_with('/') || path.trim_matches('/').is_empty() {
        return Err(bad_remote(REFUSED));
    }
    let token_host = if plain {
        // Plain http only to the loopback test servers, and only in tests.
        if !cfg!(feature = "test-remote") || port.is_none() {
            return Err(bad_remote(REFUSED));
        }
        match host.as_str() {
            "127.0.0.1" => Some(host),
            "localhost" => None,
            _ => return Err(bad_remote(REFUSED)),
        }
    } else {
        (host == GITHUB_HOST && matches!(port, None | Some(443))).then_some(host)
    };
    Ok(RemoteUrl {
        url: url.to_string(),
        token_host,
        ssh: None,
    })
}

/// `host[:port]` → lowercase host and port; `None` for userinfo, an empty or odd host, or a
/// port that is not a number from 1 to 65535.
fn split_authority(authority: &str) -> Option<(String, Option<u16>)> {
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => {
            if port.is_empty() || !port.chars().all(|c| c.is_ascii_digit()) || port.len() > 5 {
                return None;
            }
            let port: u16 = port.parse().ok().filter(|&p| p > 0)?;
            (host, Some(port))
        }
        None => (authority, None),
    };
    let ok = !host.is_empty()
        && !host.starts_with(['.', '-'])
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
    ok.then(|| (host.to_ascii_lowercase(), port))
}

/// `file://` + an absolute path to an existing folder inside `root`, resolved (links and `..`
/// followed) before the check. No `%` (no escapes to decode differently).
fn file_remote(path: &str, root: Option<&Path>) -> Result<RemoteUrl, Error> {
    const REFUSED: &str = "file:// remotes are only for tests";
    let Some(root) = root else {
        return Err(bad_remote(REFUSED));
    };
    if !path.starts_with('/') || path.contains('%') {
        return Err(bad_remote(REFUSED));
    }
    let real = Path::new(path)
        .canonicalize()
        .map_err(|_| bad_remote(REFUSED))?;
    let root: PathBuf = root.canonicalize().map_err(|_| bad_remote(REFUSED))?;
    if !real.starts_with(&root) || !real.is_dir() {
        return Err(bad_remote(REFUSED));
    }
    let real = real
        .to_str()
        .ok_or_else(|| bad_remote(REFUSED))?
        .to_string();
    Ok(RemoteUrl {
        url: format!("file://{real}"),
        token_host: None,
        ssh: None,
    })
}

/// `https` or `http` (as written; any other scheme: `None`).
fn scheme_of(url: &str) -> Option<&'static str> {
    if url.starts_with("https://") {
        Some("https")
    } else if url.starts_with("http://") {
        Some("http")
    } else {
        None
    }
}

/// The host of a URL libgit2 is about to send credentials to, lowercase, without the port.
fn host_of(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = authority.split(':').next()?;
    Some(host.to_ascii_lowercase())
}

/// One network operation's view of the credentials and its failure flags. The token is
/// asked for at most once, when a server first wants credentials, and offered once per
/// connection; a second request on the same connection means it was refused.
pub(crate) struct Session<'a> {
    remote: &'a RemoteUrl,
    credentials: Option<&'a dyn Credentials>,
    purpose: Purpose,
    token: RefCell<Option<Zeroizing<String>>>,
    asked: Cell<bool>,
    auth_failed: Cell<bool>,
    pub(crate) too_large: Cell<bool>,
    /// The operation's stop flag, checked whenever the server asks for credentials (before the
    /// provider is asked), so a cancel ends a job that is still connecting.
    cancelled: Option<&'a dyn Fn() -> bool>,
}

impl<'a> Session<'a> {
    pub(crate) fn new(
        remote: &'a RemoteUrl,
        credentials: Option<&'a dyn Credentials>,
        purpose: Purpose,
    ) -> Self {
        Self {
            remote,
            credentials,
            purpose,
            token: RefCell::new(None),
            asked: Cell::new(false),
            auth_failed: Cell::new(false),
            too_large: Cell::new(false),
            cancelled: None,
        }
    }

    pub(crate) fn with_cancel(mut self, cancelled: &'a dyn Fn() -> bool) -> Self {
        self.cancelled = Some(cancelled);
        self
    }

    /// The credentials callback for one connection.
    pub(crate) fn credentials_callback(
        &self,
    ) -> impl FnMut(&str, Option<&str>, CredentialType) -> Result<Cred, git2::Error> + '_ {
        let mut attempts = 0u32;
        move |url, _, allowed| {
            attempts += 1;
            if self.cancelled.is_some_and(|cancelled| cancelled()) {
                return Err(git2::Error::new(
                    ErrorCode::User,
                    ErrorClass::Callback,
                    "cancelled",
                ));
            }
            let refused = || {
                self.auth_failed.set(true);
                Err(git2::Error::new(
                    ErrorCode::Auth,
                    ErrorClass::Http,
                    "authentication failed",
                ))
            };
            let (Some(credentials), Some(host)) = (self.credentials, self.remote.token_host())
            else {
                return refused();
            };
            // Asked again on this connection: the token was refused. Also never for another
            // host than the URL's (libgit2 follows no redirect elsewhere; this makes sure).
            if attempts > 1
                || !allowed.contains(CredentialType::USER_PASS_PLAINTEXT)
                || host_of(url).as_deref() != Some(host)
                || scheme_of(url) != scheme_of(self.remote.url())
            {
                return refused();
            }
            if !self.asked.replace(true) {
                *self.token.borrow_mut() =
                    credentials.github_token(self.remote.url(), host, self.purpose);
            }
            match self.token.borrow().as_ref() {
                Some(token) => Cred::userpass_plaintext(TOKEN_USER, token),
                None => refused(),
            }
        }
    }

    /// Whether credentials were refused or missing (for the clone's own failure names).
    pub(crate) fn auth_failed(&self) -> bool {
        self.auth_failed.get()
    }

    /// A libgit2 error as a failure with a fixed message: neither libgit2's text nor anything
    /// from the server (which may repeat the URL or the token) is passed on.
    pub(crate) fn failure(&self, e: &git2::Error, cancelled: bool) -> Error {
        let (code, message) = if cancelled {
            (Code::Cancelled, "cancelled")
        } else if self.too_large.get() {
            (Code::TooLarge, "the remote sent more than the engine takes")
        } else {
            classify(e, self.auth_failed.get())
        };
        match code {
            Code::Busy => Error::refused(code, "the repository is in use: try again"),
            Code::Io => Error::Io("git could not write the repository".into()),
            _ => Error::refused(code, message),
        }
    }
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        // Wiped now, not when the operation's other buffers go.
        self.token.borrow_mut().take();
    }
}

/// The code and fixed message for a libgit2 error of a network operation.
pub(crate) fn classify(e: &git2::Error, auth_failed: bool) -> (Code, &'static str) {
    let message = e.message();
    let status = |code: &str| message.contains(&format!("status code: {code}"));
    if auth_failed || e.code() == ErrorCode::Auth || status("401") || status("403") {
        return (
            Code::Auth,
            "the remote wants credentials, or refused the ones given",
        );
    }
    if e.code() == ErrorCode::NotFastForward {
        return (Code::Rejected, "the remote refused the update");
    }
    if status("404") || e.code() == ErrorCode::NotFound && e.class() == ErrorClass::Net {
        return (Code::NotFound, "no repository at that URL");
    }
    if e.code() == ErrorCode::Certificate || e.class() == ErrorClass::Ssl {
        return (Code::Tls, "the remote's certificate could not be verified");
    }
    if e.code() == ErrorCode::Locked {
        return (Code::Busy, "");
    }
    match e.class() {
        ErrorClass::Os | ErrorClass::Odb | ErrorClass::Reference | ErrorClass::Index
            if e.code() != ErrorCode::Eof =>
        {
            (Code::Io, "")
        }
        _ => (Code::Network, "the connection to the remote failed"),
    }
}

/// Progress reports, at most every `PROGRESS_EVERY` unless the phase changes.
struct Reporter<'a> {
    progress: &'a dyn Fn(Progress),
    last: Cell<Option<(Instant, &'static str)>>,
}

impl<'a> Reporter<'a> {
    fn new(progress: &'a dyn Fn(Progress)) -> Self {
        Self {
            progress,
            last: Cell::new(None),
        }
    }

    fn report(&self, phase: &'static str, done: u64, total: u64) {
        let now = Instant::now();
        let due = match self.last.get() {
            Some((at, last)) => last != phase || now.duration_since(at) >= PROGRESS_EVERY,
            None => true,
        };
        if due {
            self.last.set(Some((now, phase)));
            (self.progress)(Progress {
                phase: phase.to_string(),
                done,
                total,
            });
        }
    }
}

pub(crate) fn check_remote_name(name: &str) -> Result<(), Error> {
    if name.is_empty()
        || name.len() > MAX_REMOTE_NAME_BYTES
        || name.starts_with(['-', '.'])
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        || name.contains("..")
        || !git2::Remote::is_valid_name(name)
    {
        return Err(bad_request("invalid remote name"));
    }
    Ok(())
}

/// A full commit id in hex (40 or 64 digits).
fn check_oid(hex: &str) -> Result<git2::Oid, Error> {
    if !matches!(hex.len(), 40 | 64) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad_request("expect must be a full commit id in hex"));
    }
    git2::Oid::from_str(hex).map_err(|_| bad_request("expect must be a full commit id in hex"))
}

fn check_branch(name: &str) -> Result<String, Error> {
    check_ref(name)?;
    let full = format!("refs/heads/{name}");
    if name == "HEAD" || !git2::Reference::is_valid_name(&full) {
        return Err(bad_request("invalid branch name"));
    }
    Ok(full)
}

/// For an SSH remote, the connection the operation lends libgit2 (`remote::Link`), made now:
/// host key checked against the pins in `state`, then the device key. `None` for other remotes.
fn ssh_link(
    remote: &RemoteUrl,
    push: bool,
    t: &Transfer,
    state: Option<&Path>,
) -> Result<Option<Arc<Link>>, Error> {
    match remote.ssh() {
        None => Ok(None),
        Some(target) => {
            Link::open(remote.url(), target, push, t.credentials, state, t.cancel).map(Some)
        }
    }
}

/// Ends an operation's SSH connection and gives the failure seen inside it, which explains a
/// libgit2 error better than libgit2's text (a stall, a cancel, a missing repository).
fn finish_link(link: Option<Arc<Link>>) -> Option<Error> {
    let link = link?;
    let failure = link.failure();
    Link::close(link);
    failure
}

impl Git {
    /// Opens the repository as `open` does, with an empty configuration for the network
    /// operation (see the module notes).
    pub(crate) fn open_for_network(&self) -> Result<super::Repo, Error> {
        let r = self.open()?;
        let empty = git2::Config::new().map_err(|e| r.err(e))?;
        r.repo.set_config(&empty).map_err(|e| r.err(e))?;
        Ok(r)
    }

    /// Fetches every branch of `request.url` into `refs/remotes/<remoteName>/*` (forced, as
    /// git does for remote-tracking refs), no tags, no `FETCH_HEAD`, nothing pruned. Never
    /// touches the working folder, the index or local branches.
    pub fn fetch(&self, request: &FetchRequest, t: &Transfer) -> Result<FetchResult, Error> {
        guard(|| {
            let remote_url = remote_url(&request.url, t.file_root)?;
            check_remote_name(&request.remote_name)?;
            let r = self.open_for_network()?;
            let spec = format!("+refs/heads/*:refs/remotes/{}/*", request.remote_name);
            let mut remote = r
                .repo
                .remote_anonymous(remote_url.url())
                .map_err(|_| bad_remote("the remote URL is not one git can use"))?;
            let link = ssh_link(&remote_url, false, t, self.state.as_deref())?;
            let lent = link.as_ref().map(Link::lend);
            let stop = || t.cancel.is_cancelled();
            let session =
                Session::new(&remote_url, Some(t.credentials), Purpose::Fetch).with_cancel(&stop);
            let reporter = Reporter::new(t.progress);
            let updated = Cell::new(0u32);
            let outcome = {
                let mut callbacks = RemoteCallbacks::new();
                callbacks.credentials(session.credentials_callback());
                callbacks.transfer_progress(|p| {
                    if p.received_bytes() as u64 > MAX_FETCH_BYTES {
                        session.too_large.set(true);
                        return false;
                    }
                    if p.total_objects() > 0 && p.received_objects() == p.total_objects() {
                        reporter.report(
                            "resolving",
                            p.indexed_deltas() as u64,
                            p.total_deltas() as u64,
                        );
                    } else {
                        reporter.report(
                            "receiving",
                            p.received_objects() as u64,
                            p.total_objects() as u64,
                        );
                    }
                    !t.cancel.is_cancelled()
                });
                callbacks.sideband_progress(|_| !t.cancel.is_cancelled());
                callbacks.update_tips(|_, _, _| {
                    updated.set(updated.get().saturating_add(1));
                    true
                });
                let mut fetch = FetchOptions::new();
                fetch
                    .remote_callbacks(callbacks)
                    .proxy_options(ProxyOptions::new())
                    .follow_redirects(RemoteRedirect::None)
                    .download_tags(AutotagOption::None)
                    .update_fetchhead(false)
                    .prune(FetchPrune::Off);
                if request.unshallow {
                    // libgit2's GIT_FETCH_DEPTH_UNSHALLOW.
                    fetch.depth(i32::MAX);
                }
                remote.fetch(&[&spec], Some(&mut fetch), None)
            };
            drop(lent);
            drop(remote);
            let inside = finish_link(link);
            outcome.map_err(|e| {
                inside.unwrap_or_else(|| session.failure(&e, t.cancel.is_cancelled()))
            })?;
            Ok(FetchResult {
                updated: updated.get(),
                shallow: r.repo.is_shallow(),
            })
        })
    }

    /// What a push of `request.expect` as `request.branch` would send. The remote's branch comes
    /// from the remote itself: its commit is fetched under a temporary ref of this call's own and
    /// read from libgit2's update callback (in memory), then the temporary ref is deleted; no
    /// `refs/remotes` ref is read or moved. The commits are listed from the local object store
    /// (the fetch brought the remote's). Same URL, credential and redirect rules as `fetch`.
    pub fn outgoing(
        &self,
        request: &OutgoingRequest,
        t: &Transfer,
    ) -> Result<OutgoingResult, Error> {
        guard(|| {
            let remote_url = remote_url(&request.url, t.file_root)?;
            check_branch(&request.branch)?;
            let expect = check_oid(&request.expect)?;
            let r = self.open_for_network()?;
            let local = r
                .repo
                .find_commit(expect)
                .map_err(|_| bad_request("expect is not a commit"))?
                .id();
            static PROBE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let probe = format!(
                "refs/senko-probe/{}-{}",
                std::process::id(),
                PROBE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            );
            let spec = format!("+refs/heads/{}:{probe}", request.branch);
            if !git2::Reference::is_valid_name(&probe) {
                return Err(bad_request("invalid branch name"));
            }
            // A ref already at that name (made by anything else) would hide the update.
            if let Ok(mut stale) = r.repo.find_reference(&probe) {
                stale.delete().map_err(|e| r.err(e))?;
            }
            let mut remote = r
                .repo
                .remote_anonymous(remote_url.url())
                .map_err(|_| bad_remote("the remote URL is not one git can use"))?;
            let link = ssh_link(&remote_url, false, t, self.state.as_deref())?;
            let lent = link.as_ref().map(Link::lend);
            let stop = || t.cancel.is_cancelled();
            let session =
                Session::new(&remote_url, Some(t.credentials), Purpose::Fetch).with_cancel(&stop);
            let answered: Cell<Option<git2::Oid>> = Cell::new(None);
            let outcome = {
                let mut callbacks = RemoteCallbacks::new();
                callbacks.credentials(session.credentials_callback());
                callbacks.transfer_progress(|p| {
                    if p.received_bytes() as u64 > MAX_FETCH_BYTES {
                        session.too_large.set(true);
                        return false;
                    }
                    !t.cancel.is_cancelled()
                });
                callbacks.sideband_progress(|_| !t.cancel.is_cancelled());
                callbacks.update_tips(|name, _, new| {
                    if name == probe {
                        answered.set(Some(new));
                    }
                    true
                });
                let mut fetch = FetchOptions::new();
                fetch
                    .remote_callbacks(callbacks)
                    .proxy_options(ProxyOptions::new())
                    .follow_redirects(RemoteRedirect::None)
                    .download_tags(AutotagOption::None)
                    .update_fetchhead(false)
                    .prune(FetchPrune::Off);
                remote.fetch(&[&spec], Some(&mut fetch), None)
            };
            drop(lent);
            drop(remote);
            let inside = finish_link(link);
            // The temporary ref goes whatever happened.
            if let Ok(mut reference) = r.repo.find_reference(&probe) {
                let _ = reference.delete();
            }
            outcome.map_err(|e| {
                inside.unwrap_or_else(|| session.failure(&e, t.cancel.is_cancelled()))
            })?;
            let remote_oid = answered.get();
            let derived = derive(&r, local, remote_oid)?;
            Ok(OutgoingResult {
                remote_oid: remote_oid.map(|o| o.to_string()),
                state: derived.state,
                commits: derived.commits,
                count: derived.count,
                count_exact: derived.count_exact,
                digest: hex(&derived.digest),
            })
        })
    }

    /// Pushes commit `request.expect` to `refs/heads/<branch>` at `request.url`, never forced:
    /// the object itself, by id, so a branch moved by anyone after the check below changes
    /// nothing about what goes. `stale` (nothing sent) when the local branch does not point at
    /// `expect` when the push starts. Only once
    /// the server accepted it: `refs/remotes/<remoteName>/<branch>` moves to the pushed commit
    /// and, with `setUpstream`, the branch's upstream is set (and the remote's URL and fetch
    /// refspec recorded in the repository's config when it names no such remote yet). A
    /// refused push is `rejected`; any failure leaves every local ref as it was.
    pub fn push(&self, request: &PushRequest, t: &Transfer) -> Result<PushResult, Error> {
        guard(|| {
            let remote_url = remote_url(&request.url, t.file_root)?;
            check_remote_name(&request.remote_name)?;
            let local = check_branch(&request.branch)?;
            let expect = check_oid(&request.expect)?;
            let bound = request
                .outgoing
                .as_ref()
                .map(PushShown::parse)
                .transpose()?;
            let r = self.open_for_network()?;
            let head = r
                .repo
                .find_reference(&local)
                .ok()
                .and_then(|reference| reference.target())
                .ok_or_else(|| bad_request("no such local branch"))?;
            if head != expect {
                return Err(Error::refused(
                    Code::Stale,
                    "the branch moved since it was shown: show it again",
                ));
            }
            let oid = r
                .repo
                .find_commit(expect)
                .map_err(|_| bad_request("expect is not a commit"))?
                .id();
            // Bound to the shown list: what the local side alone can tell is checked before
            // connecting (the history, `.git/shallow`), the remote's branch on the push's own
            // connection, just before the pack is made.
            let bound_ok = |remote: Option<git2::Oid>| -> Result<(), Error> {
                let Some((shown_remote, shown_digest)) = bound else {
                    return Ok(());
                };
                let shown_count = request.outgoing.as_ref().map_or(0, |o| o.count);
                if remote != shown_remote {
                    return Err(push_stale());
                }
                let now = derive(&r, oid, remote)?;
                if now.count != shown_count || now.digest != shown_digest {
                    return Err(push_stale());
                }
                Ok(())
            };
            if let Some((shown_remote, _)) = bound {
                bound_ok(shown_remote)?;
            }
            let bound_failure: RefCell<Option<Error>> = RefCell::new(None);
            let tracking = format!("refs/remotes/{}/{}", request.remote_name, request.branch);
            if !git2::Reference::is_valid_name(&tracking) {
                return Err(bad_request("invalid branch name"));
            }
            let mut remote = r
                .repo
                .remote_anonymous(remote_url.url())
                .map_err(|_| bad_remote("the remote URL is not one git can use"))?;
            let link = ssh_link(&remote_url, true, t, self.state.as_deref())?;
            let lent = link.as_ref().map(Link::lend);
            let stop = || t.cancel.is_cancelled();
            let session =
                Session::new(&remote_url, Some(t.credentials), Purpose::Push).with_cancel(&stop);
            let reporter = Reporter::new(t.progress);
            let rejected = Cell::new(false);
            let accepted = Cell::new(false);
            let outcome = {
                let mut callbacks = RemoteCallbacks::new();
                callbacks.credentials(session.credentials_callback());
                callbacks.sideband_progress(|_| !t.cancel.is_cancelled());
                callbacks.pack_progress(|_, done, total| {
                    reporter.report("counting", done as u64, total as u64);
                });
                callbacks.push_transfer_progress(|done, total, _| {
                    reporter.report("sending", done as u64, total as u64);
                });
                callbacks.push_negotiation(|updates| {
                    if t.cancel.is_cancelled() {
                        return Err(git2::Error::from_str("cancelled"));
                    }
                    if bound.is_some() {
                        let remote = updates
                            .iter()
                            .find(|u| u.dst_refname_bytes() == local.as_bytes())
                            .map(|u| u.src())
                            .filter(|src| !src.is_zero());
                        if let Err(e) = bound_ok(remote) {
                            *bound_failure.borrow_mut() = Some(e);
                            return Err(git2::Error::from_str("stale"));
                        }
                    }
                    Ok(())
                });
                callbacks.push_update_reference(|name, status| {
                    if name != local || status.is_some() {
                        rejected.set(true);
                        return Err(git2::Error::from_str("rejected"));
                    }
                    accepted.set(true);
                    Ok(())
                });
                let mut push = PushOptions::new();
                push.remote_callbacks(callbacks)
                    .proxy_options(ProxyOptions::new())
                    .follow_redirects(RemoteRedirect::None);
                crate::hooks::at("push");
                remote.push(&[&format!("{oid}:{local}")], Some(&mut push))
            };
            drop(lent);
            drop(remote);
            let inside = finish_link(link);
            if let Some(e) = bound_failure.into_inner() {
                return Err(e);
            }
            if rejected.get() {
                return Err(Error::refused(
                    Code::Rejected,
                    "the remote refused the update",
                ));
            }
            outcome.map_err(|e| {
                inside.unwrap_or_else(|| session.failure(&e, t.cancel.is_cancelled()))
            })?;
            if !accepted.get() {
                return Err(Error::refused(
                    Code::Network,
                    "the remote did not confirm the update",
                ));
            }
            drop(session);
            // Accepted: the remote-tracking ref and, if asked, the upstream. The repository's
            // own configuration is written for that (and read again for the answer).
            r.repo
                .reference(&tracking, oid, true, "push")
                .map_err(|e| r.err(e))?;
            if request.set_upstream {
                set_upstream(self, &remote_url, request)?;
            }
            let r = self.open()?;
            let upstream = r
                .repo
                .find_branch(&request.branch, git2::BranchType::Local)
                .ok()
                .and_then(|b| b.upstream().ok())
                .and_then(|u| u.name().ok().flatten().map(str::to_string));
            Ok(PushResult {
                branch: request.branch.clone(),
                oid: oid.to_string(),
                tracking: format!("{}/{}", request.remote_name, request.branch),
                upstream,
            })
        })
    }
}

/// `branch.<b>.remote` and `.merge` in the repository's own config; and the remote's URL and
/// fetch refspec when the config has no such remote yet, so `<remote>/<b>` resolves.
fn set_upstream(git: &Git, remote_url: &RemoteUrl, request: &PushRequest) -> Result<(), Error> {
    let r = git.open()?;
    let mut config = git2::Config::open(&r.repo.path().join("config")).map_err(|e| r.err(e))?;
    let name = &request.remote_name;
    if config.get_string(&format!("remote.{name}.url")).is_err() {
        config
            .set_str(&format!("remote.{name}.url"), remote_url.url())
            .map_err(|e| r.err(e))?;
        config
            .set_str(
                &format!("remote.{name}.fetch"),
                &format!("+refs/heads/*:refs/remotes/{name}/*"),
            )
            .map_err(|e| r.err(e))?;
    }
    let branch = &request.branch;
    config
        .set_str(&format!("branch.{branch}.remote"), name)
        .map_err(|e| r.err(e))?;
    config
        .set_str(
            &format!("branch.{branch}.merge"),
            &format!("refs/heads/{branch}"),
        )
        .map_err(|e| r.err(e))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Asked(Mutex<u32>);

    impl Credentials for Asked {
        fn github_token(&self, _: &str, _: &str, _: Purpose) -> Option<Zeroizing<String>> {
            *self.0.lock().unwrap() += 1;
            Some(Zeroizing::new("token".into()))
        }

        fn ssh_seed(&self) -> Option<Zeroizing<[u8; 32]>> {
            None
        }
    }

    /// The token of an https remote is never offered to a plain http URL, even on the same
    /// host (an https to http redirect, which libgit2 also refuses), nor to another host.
    #[test]
    fn token_only_over_https_to_the_same_host() {
        let remote = remote_url("https://github.com/o/r.git", None).unwrap();
        let asked = Asked(Mutex::new(0));
        for url in [
            "http://github.com/o/r.git",
            "http://github.com:443/o/r.git",
            "https://evil.example/o/r.git",
            "ftp://github.com/o/r.git",
        ] {
            let session = Session::new(&remote, Some(&asked), Purpose::Clone);
            let mut callback = session.credentials_callback();
            assert!(
                callback(url, None, CredentialType::USER_PASS_PLAINTEXT).is_err(),
                "{url}"
            );
            assert!(session.auth_failed());
        }
        assert_eq!(*asked.0.lock().unwrap(), 0, "never asked");
        let session = Session::new(&remote, Some(&asked), Purpose::Clone);
        let mut callback = session.credentials_callback();
        assert!(
            callback(
                "https://github.com/o/r.git",
                None,
                CredentialType::USER_PASS_PLAINTEXT
            )
            .is_ok()
        );
        assert_eq!(*asked.0.lock().unwrap(), 1);
    }
}
