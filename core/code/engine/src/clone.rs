//! Shallow clone over HTTPS through libgit2, anonymous unless the host asks for the GitHub
//! token (`start_with_github`), or over SSH with the device key (`start_with_ssh`: the engine's
//! own SSH client, the host key checked against the pins first, as fetch and push do). Written
//! for Senko; no Lapce code.
//!
//! A clone runs on its own thread in `<parent>/.senko-clone-<id>/` and is renamed to
//! `<parent>/<name>` only after checkout, so the parent never holds anything but finished
//! projects: a failure, a cancel or an oversized pack removes the temporary folder before the
//! state turns `Failed`. The remote repository is untrusted. An anonymous clone offers no
//! credentials; one started with `start_with_github` offers the GitHub token as fetch and push
//! do (`git::remote`: only to `https://github.com`, asked once, when the server wants it, no
//! redirect to another host, no proxy). Nothing from the URL is logged or echoed in an error, only the default branch is
//! fetched (no tags, no submodules), libgit2 runs no hooks, and the checkout writes symlinks as
//! plain files (`core.symlinks = false`) and refuses `.git` look-alikes (`core.protectHFS`,
//! `core.protectNTFS`). Git never transfers repository configuration, and the new repository's
//! own config is written here before anything is fetched.

use crate::git::{Credentials, Purpose, RemoteUrl, Session, remote_url};
use crate::progress::CancelToken;
use crate::remote::Link;
use crate::workspace::{Code, Error};
use git2::{
    AutotagOption, Direction, FetchOptions, ProxyOptions, RemoteCallbacks, RemoteRedirect,
    Repository, RepositoryInitOptions, build::CheckoutBuilder,
};
use serde::Serialize;
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// A clone stops as `TooLarge` once the pack it receives, or (checked before the checkout
/// starts) the files the checkout would write, pass this many bytes.
pub const MAX_CLONE_BYTES: u64 = 2 << 30;
/// A clone stops as `TooLarge` when the tree it would check out has more entries than this
/// (files, links and folders, counted as the checkout visits them). Trees that share subtrees
/// can expand exponentially while holding almost no bytes, so the byte limit alone cannot
/// bound the checkout.
pub const MAX_CLONE_ENTRIES: usize = 500_000;
/// A clone stops as `TooLarge` when one file it would check out is larger than this: libgit2
/// reads each file whole into memory to write it. The editor opens nothing past 64 MiB anyway.
pub const MAX_CLONE_BLOB_BYTES: u64 = 100 << 20;
/// Clones running at once in the process.
pub const MAX_CLONES: usize = 2;
pub const MAX_URL_BYTES: usize = 2048;
pub const MAX_NAME_BYTES: usize = 128;
/// The deepest history a clone may ask for; the app asks for 50.
pub const MAX_CLONE_DEPTH: u32 = 1_000;
/// The token clone's probe asks for this refspec only: a ref no server has (`refs/senko-probe`
/// is no namespace git uses), so the probe wants nothing and downloads no pack.
const PROBE_REFSPEC: &str = "refs/senko-probe/none:refs/senko-probe/none";
/// The prefix of a clone's temporary folder in the parent.
pub const TEMP_PREFIX: &str = ".senko-clone-";
/// Temporary folders older than this, left by a process that died, are removed.
const STALE_AFTER: Duration = Duration::from_secs(3600);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CloneFailure {
    /// SSH: the machine's host key is not pinned yet (`detail`: `{"host","port","fingerprint"}`).
    HostKeyUnknown,
    /// SSH: the machine's host key differs from the pin (`detail`: `{"host","port","expected",
    /// "actual"}`).
    HostKeyChanged,
    Network,
    AuthRequired,
    NotFound,
    Tls,
    UnsupportedUrl,
    TooLarge,
    NameTaken,
    Cancelled,
    Io,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ClonePhase {
    Connecting,
    Receiving,
    Resolving,
    CheckingOut,
    Done,
    Failed,
}

/// `objects` counts received objects. `path` is set once `Done`; `failure` once `Failed`, with
/// `detail` for the SSH host-key failures (left out of the JSON otherwise).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloneState {
    pub phase: ClonePhase,
    pub received_bytes: u64,
    pub objects: u32,
    pub total_objects: u32,
    pub failure: Option<CloneFailure>,
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<serde_json::Value>,
}

impl CloneState {
    fn new() -> Self {
        Self {
            phase: ClonePhase::Connecting,
            received_bytes: 0,
            objects: 0,
            total_objects: 0,
            failure: None,
            path: None,
            detail: None,
        }
    }

    pub fn finished(&self) -> bool {
        matches!(self.phase, ClonePhase::Done | ClonePhase::Failed)
    }
}

/// Tests only: called on the clone's thread after each progress update.
#[cfg(feature = "test-clone")]
pub type TestHook = Box<dyn FnMut(&CloneState) + Send>;
#[cfg(not(feature = "test-clone"))]
type TestHook = Box<dyn FnMut(&CloneState) + Send>;

struct Shared {
    state: Mutex<CloneState>,
    cancel: CancelToken,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, CloneState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// One clone. Dropping it cancels the clone; the thread still cleans up after itself.
pub struct CloneJob {
    shared: Arc<Shared>,
}

static RUNNING: AtomicUsize = AtomicUsize::new(0);
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
/// Temporary folders of clones running in this process; the sweep leaves them alone.
static LIVE: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
/// Parents already swept by this process.
static SWEPT: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

/// Clones running now in this process.
pub fn running() -> usize {
    RUNNING.load(Ordering::SeqCst)
}

fn invalid(code: Code, msg: &str) -> Error {
    Error::refused(code, msg)
}

/// Accepts `https://host[:port]/path` with no user name or password (with the `test-remote`
/// feature also the loopback `http://` test servers `git::remote_url` takes). The error text
/// never repeats the URL.
fn check_https(url: &str) -> Result<(), Error> {
    const REFUSED: &str = "only https:// URLs without a user name or password can be cloned";
    #[cfg(feature = "test-remote")]
    if url.starts_with("http://") {
        return remote_url(url, None)
            .map(|_| ())
            .map_err(|_| invalid(Code::BadUrl, REFUSED));
    }
    if url.len() > MAX_URL_BYTES {
        return Err(invalid(Code::BadUrl, "the URL is too long"));
    }
    if url
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
    {
        return Err(invalid(Code::BadUrl, REFUSED));
    }
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| invalid(Code::BadUrl, REFUSED))?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(end);
    if authority.is_empty() || authority.contains('@') || authority.starts_with(':') {
        return Err(invalid(Code::BadUrl, REFUSED));
    }
    if !path.starts_with('/') || path.trim_matches('/').is_empty() {
        return Err(invalid(Code::BadUrl, REFUSED));
    }
    Ok(())
}

/// Tests only: `file:///absolute/path`.
#[cfg(feature = "test-clone")]
fn check_file(url: &str) -> Result<(), Error> {
    let path = url
        .strip_prefix("file://")
        .ok_or_else(|| invalid(Code::BadUrl, "only file:// sources in tests"))?;
    if !path.starts_with('/') || url.chars().any(|c| c.is_control()) {
        return Err(invalid(Code::BadUrl, "only file:// sources in tests"));
    }
    Ok(())
}

/// The rules of `Workspace::create` for a top-level name: no separators, not hidden (so not
/// `.`, `..` or `.git`), at most `MAX_NAME_BYTES`.
fn check_name(name: &str) -> Result<(), Error> {
    if name.is_empty()
        || name.len() > MAX_NAME_BYTES
        || name.starts_with('.')
        || name
            .chars()
            .any(|c| c == '/' || c == '\\' || c.is_control())
    {
        return Err(invalid(
            Code::BadName,
            "the project name must be 1 to 128 bytes, not hidden, with no slashes",
        ));
    }
    Ok(())
}

fn check_parent(parent: &Path) -> Result<PathBuf, Error> {
    if !parent.is_absolute() {
        return Err(invalid(Code::BadPath, "the parent folder must be absolute"));
    }
    let parent = parent
        .canonicalize()
        .map_err(|_| invalid(Code::BadPath, "the parent folder does not exist"))?;
    if !parent.is_dir() {
        return Err(invalid(Code::BadPath, "the parent is not a folder"));
    }
    Ok(parent)
}

/// A clone slot, given back on drop.
struct Slot;

impl Slot {
    fn take() -> Result<Self, Error> {
        RUNNING
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < MAX_CLONES).then_some(n + 1)
            })
            .map(|_| Slot)
            .map_err(|_| Error::Limit(format!("at most {MAX_CLONES} clones can run at once")))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        RUNNING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Removes `.senko-clone-*` folders older than an hour in `parent`, once per parent per
/// process, except those of clones running now. Errors are ignored: it is housekeeping.
fn sweep(parent: &Path) {
    {
        let mut swept = SWEPT.lock().unwrap_or_else(|e| e.into_inner());
        if !swept
            .get_or_insert_with(HashSet::new)
            .insert(parent.to_path_buf())
        {
            return;
        }
    }
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    let live = LIVE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().starts_with(TEMP_PREFIX) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        let old = meta
            .modified()
            .ok()
            .and_then(|m| m.elapsed().ok())
            .is_some_and(|age| age > STALE_AFTER);
        if meta.is_dir() && old && !live.contains(&path) {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

fn temp_name() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let n = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    format!("{TEMP_PREFIX}{:x}-{nanos:x}-{n}", std::process::id())
}

struct Plan {
    url: String,
    /// The URL as the token rules see it (`token_host` only with credentials), and as SSH
    /// sees it (`start_with_ssh`).
    remote: RemoteUrl,
    /// SSH only: the host's state folder, where host keys are pinned.
    ssh_state: Option<PathBuf>,
    credentials: Option<Arc<dyn Credentials>>,
    temp: PathBuf,
    target: PathBuf,
    depth: u32,
    max_bytes: u64,
    max_entries: usize,
    max_blob: u64,
    hook: Option<TestHook>,
}

impl CloneJob {
    /// Starts cloning `url` (https only) into `<parent>/<name>`, `depth` commits deep (1 to
    /// `MAX_CLONE_DEPTH`). Refusals return before any thread starts or anything is created.
    pub fn start(url: &str, parent: PathBuf, name: &str, depth: u32) -> Result<CloneJob, Error> {
        check_https(url)?;
        if depth == 0 || depth > MAX_CLONE_DEPTH {
            return Err(invalid(Code::BadRequest, "depth must be 1 to 1000"));
        }
        Self::launch(
            url,
            parent,
            name,
            depth,
            (MAX_CLONE_BYTES, MAX_CLONE_ENTRIES, MAX_CLONE_BLOB_BYTES),
            None,
            None,
            None,
        )
    }

    /// `start`, with the GitHub token from `credentials` for a private repository: asked for
    /// once, only when the server wants credentials and only for `https://github.com`; never
    /// for another host (a clone there that needs credentials fails `authRequired`, as does
    /// one with no token or a refused one). The URL must also pass `git::remote_url` (no
    /// query or fragment). Redirects to another host are never followed.
    pub fn start_with_github(
        url: &str,
        parent: PathBuf,
        name: &str,
        depth: u32,
        credentials: Arc<dyn Credentials>,
    ) -> Result<CloneJob, Error> {
        check_https(url)?;
        remote_url(url, None).map_err(|_| {
            invalid(
                Code::BadUrl,
                "only https:// URLs without a user name or password can be cloned",
            )
        })?;
        if depth == 0 || depth > MAX_CLONE_DEPTH {
            return Err(invalid(Code::BadRequest, "depth must be 1 to 1000"));
        }
        Self::launch(
            url,
            parent,
            name,
            depth,
            (MAX_CLONE_BYTES, MAX_CLONE_ENTRIES, MAX_CLONE_BLOB_BYTES),
            None,
            Some(credentials),
            None,
        )
    }

    /// `start` over SSH: `url` is `ssh://user@host[:port]/path` or `user@host:path` (the rules
    /// of `git::remote_url`). The engine's SSH client connects with the pins in `state` (the
    /// host's state folder): an unknown or changed host key fails the clone as
    /// `hostKeyUnknown`/`hostKeyChanged` with the fingerprints in `detail`, before anything is
    /// sent and before the seed is asked of `credentials`; then the device key authenticates
    /// (`authRequired` when there is none or it is refused). One connection serves the
    /// default-branch probe and the fetch.
    pub fn start_with_ssh(
        url: &str,
        parent: PathBuf,
        name: &str,
        depth: u32,
        credentials: Arc<dyn Credentials>,
        state: PathBuf,
    ) -> Result<CloneJob, Error> {
        const REFUSED: &str =
            "only ssh://user@host/path or user@host:path URLs can be cloned this way";
        if !remote_url(url, None).is_ok_and(|r| r.is_ssh()) {
            return Err(invalid(Code::BadUrl, REFUSED));
        }
        if depth == 0 || depth > MAX_CLONE_DEPTH {
            return Err(invalid(Code::BadRequest, "depth must be 1 to 1000"));
        }
        Self::launch(
            url,
            parent,
            name,
            depth,
            (MAX_CLONE_BYTES, MAX_CLONE_ENTRIES, MAX_CLONE_BLOB_BYTES),
            None,
            Some(credentials),
            Some(state),
        )
    }

    /// Tests only: a `file://` source, any depth (0 is the whole history; libgit2's local
    /// transport refuses shallow fetches), byte and entry limits, and a progress hook.
    #[cfg(feature = "test-clone")]
    pub fn start_for_test(
        url: &str,
        parent: PathBuf,
        name: &str,
        depth: u32,
        max_bytes: u64,
        max_entries: usize,
        hook: Option<TestHook>,
    ) -> Result<CloneJob, Error> {
        check_file(url)?;
        let limits = (max_bytes, max_entries, MAX_CLONE_BLOB_BYTES);
        Self::launch(url, parent, name, depth, limits, hook, None, None)
    }

    /// Tests only: `start_for_test` of the whole history with a lower per-file limit.
    #[cfg(feature = "test-clone")]
    pub fn start_for_test_blob_limit(
        url: &str,
        parent: PathBuf,
        name: &str,
        max_blob: u64,
    ) -> Result<CloneJob, Error> {
        check_file(url)?;
        let limits = (MAX_CLONE_BYTES, MAX_CLONE_ENTRIES, max_blob);
        Self::launch(url, parent, name, 0, limits, None, None, None)
    }

    /// `limits`: bytes received and checked out, entries, and bytes of one file.
    #[allow(clippy::too_many_arguments)]
    fn launch(
        url: &str,
        parent: PathBuf,
        name: &str,
        depth: u32,
        (max_bytes, max_entries, max_blob): (u64, usize, u64),
        hook: Option<TestHook>,
        credentials: Option<Arc<dyn Credentials>>,
        ssh_state: Option<PathBuf>,
    ) -> Result<CloneJob, Error> {
        check_name(name)?;
        // The token rules (`token_host`) apply only with credentials; anonymous otherwise.
        let remote = match &credentials {
            Some(_) => remote_url(url, None).unwrap_or_else(|_| RemoteUrl::anonymous(url)),
            None => RemoteUrl::anonymous(url),
        };
        let parent = check_parent(&parent)?;
        let target = parent.join(name);
        if fs::symlink_metadata(&target).is_ok() {
            return Err(invalid(
                Code::Exists,
                "a file or folder with that name already exists",
            ));
        }
        let slot = Slot::take()?;
        sweep(&parent);
        let temp = parent.join(temp_name());
        fs::create_dir(&temp).map_err(|e| Error::Io(e.kind().to_string()))?;
        LIVE.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(temp.clone());
        let shared = Arc::new(Shared {
            state: Mutex::new(CloneState::new()),
            cancel: CancelToken::new(),
        });
        let plan = Plan {
            url: url.to_string(),
            remote,
            ssh_state,
            credentials,
            temp: temp.clone(),
            target,
            depth,
            max_bytes,
            max_entries,
            max_blob,
            hook,
        };
        let worker = shared.clone();
        let spawned = std::thread::Builder::new()
            .name("senko-clone".into())
            .spawn(move || work(&worker, plan, slot));
        if let Err(e) = spawned {
            // The closure (and the slot in it) was dropped with the error.
            forget_live(&temp);
            let _ = fs::remove_dir_all(&temp);
            return Err(Error::Io(e.kind().to_string()));
        }
        Ok(CloneJob { shared })
    }

    pub fn state(&self) -> CloneState {
        self.shared.state().clone()
    }

    /// Asks the clone to stop. It stops at its next progress report, removes its folder, and
    /// then reports `Failed` with `Cancelled`. A finished clone does not change.
    pub fn cancel(&self) {
        self.shared.cancel.cancel();
    }
}

impl Drop for CloneJob {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn forget_live(temp: &Path) {
    LIVE.lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|p| p != temp);
}

/// The clone thread. The slot is given back and the temporary folder removed before the state
/// turns terminal, so a finished state means the parent holds nothing of this clone but the
/// project itself.
fn work(shared: &Shared, mut plan: Plan, slot: Slot) {
    let outcome =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| clone(shared, &mut plan)))
            .unwrap_or(Err(CloneFailure::Io));
    if outcome.is_err() {
        let _ = fs::remove_dir_all(&plan.temp);
    }
    forget_live(&plan.temp);
    drop(slot);
    let mut state = shared.state();
    match outcome {
        Ok(()) => {
            state.phase = ClonePhase::Done;
            state.path = Some(plan.target.to_string_lossy().into_owned());
        }
        Err(failure) => {
            state.phase = ClonePhase::Failed;
            state.failure = Some(failure);
        }
    }
}

/// Why a progress callback stopped the transfer.
#[derive(Default)]
struct Stop {
    too_large: AtomicBool,
}

/// An SSH clone connects first (`remote::Link`) and lends the connection to libgit2 for the
/// probe and the fetch; it is closed once they are done, whatever the outcome.
fn clone(shared: &Shared, plan: &mut Plan) -> Result<(), CloneFailure> {
    let link = match (plan.remote.ssh(), &plan.ssh_state, &plan.credentials) {
        (Some(target), Some(state), Some(credentials)) => {
            let opened = Link::open(
                &plan.url,
                target,
                false,
                credentials.as_ref(),
                Some(state),
                &shared.cancel,
            );
            match opened {
                Ok(link) => Some(link),
                Err(e) => {
                    shared.state().detail = e.detail().cloned();
                    return Err(failure_of_ssh(&e));
                }
            }
        }
        (Some(_), _, _) => return Err(CloneFailure::UnsupportedUrl),
        _ => None,
    };
    let lent = link.as_ref().map(Link::lend);
    let outcome = clone_over(shared, plan, link.as_deref());
    drop(lent);
    if let Some(link) = link {
        Link::close(link);
    }
    outcome
}

/// A failure of the engine's SSH client (or one seen inside its stream) as a clone failure.
fn failure_of_ssh(e: &Error) -> CloneFailure {
    match e.code() {
        Code::HostKeyUnknown => CloneFailure::HostKeyUnknown,
        Code::HostKeyChanged => CloneFailure::HostKeyChanged,
        Code::Auth => CloneFailure::AuthRequired,
        Code::Cancelled => CloneFailure::Cancelled,
        Code::NotFound => CloneFailure::NotFound,
        Code::Network => CloneFailure::Network,
        Code::BadRemote | Code::BadRequest => CloneFailure::UnsupportedUrl,
        _ => CloneFailure::Io,
    }
}

fn clone_over(shared: &Shared, plan: &mut Plan, link: Option<&Link>) -> Result<(), CloneFailure> {
    let stop = Stop::default();
    let cancelled = || shared.cancel.is_cancelled();
    let remote_url = plan.remote.clone();
    let credentials = plan.credentials.clone();
    let session =
        Session::new(&remote_url, credentials.as_deref(), Purpose::Clone).with_cancel(&cancelled);
    // No redirect to another host while a token may be sent; anonymous clones keep Phase 2's
    // rule (the first request may be redirected).
    let authenticated = credentials.is_some();
    let redirects = || {
        if authenticated {
            RemoteRedirect::None
        } else {
            RemoteRedirect::Initial
        }
    };
    let fail = |e: git2::Error| -> CloneFailure {
        if let Some(inside) = link.and_then(Link::failure) {
            return failure_of_ssh(&inside);
        }
        if stop.too_large.load(Ordering::SeqCst) {
            CloneFailure::TooLarge
        } else if cancelled() {
            CloneFailure::Cancelled
        } else if session.auth_failed() {
            CloneFailure::AuthRequired
        } else {
            failure_of(&e)
        }
    };

    // The repository and its config, written before anything is fetched.
    let mut init = RepositoryInitOptions::new();
    init.external_template(false).no_reinit(true).mkpath(false);
    let repo = Repository::init_opts(&plan.temp, &init).map_err(|_| CloneFailure::Io)?;
    {
        // Set on the repository's config, which writes its own (local) file.
        let mut config = repo.config().map_err(|_| CloneFailure::Io)?;
        for (key, value) in [
            ("core.symlinks", false),
            ("core.protectHFS", true),
            ("core.protectNTFS", true),
            ("core.autocrlf", false),
        ] {
            config.set_bool(key, value).map_err(|_| CloneFailure::Io)?;
        }
    }
    // Reopened, so nothing cached from before the config was written is used.
    drop(repo);
    let repo = Repository::open(&plan.temp).map_err(|_| CloneFailure::Io)?;

    // The default branch, from the remote's HEAD.
    let branch = {
        // With a token in play: a download whose one refspec matches no ref the server can
        // have, so nothing is wanted and no pack is asked for (with no refspec at all libgit2
        // would want the remote's HEAD and download its whole history). It connects with the
        // same options as the fetch below (no redirect to another host: a rule given here,
        // never read from a config), lists the refs and stops; a cancel is seen when the
        // server asks for credentials, at any progress report, and right after. Anonymous
        // clones keep Phase 2's plain connection, which only lists the refs.
        let mut probe = repo.remote_anonymous(&plan.url).map_err(fail)?;
        let mut callbacks = RemoteCallbacks::new();
        callbacks.credentials(session.credentials_callback());
        if authenticated {
            callbacks.sideband_progress(|_| !shared.cancel.is_cancelled());
            // Nothing is received; should anything be, it stops at once.
            callbacks.transfer_progress(|p| p.received_bytes() == 0 && !cancelled());
            let mut options = FetchOptions::new();
            options
                .remote_callbacks(callbacks)
                .proxy_options(ProxyOptions::new())
                .download_tags(AutotagOption::None)
                .update_fetchhead(false)
                .follow_redirects(redirects());
            probe
                .download(&[PROBE_REFSPEC], Some(&mut options))
                .map_err(fail)?;
        } else {
            probe
                .connect_auth(Direction::Fetch, Some(callbacks), Some(ProxyOptions::new()))
                .map_err(fail)?;
        }
        let head = probe.default_branch().map_err(|e| {
            if e.code() == git2::ErrorCode::NotFound {
                CloneFailure::NotFound
            } else {
                fail(e)
            }
        })?;
        let _ = probe.disconnect();
        let head = head
            .as_str()
            .map_err(|_| CloneFailure::NotFound)?
            .to_string();
        match head.strip_prefix("refs/heads/") {
            Some(b) if !b.is_empty() && git2::Reference::is_valid_name(&head) => b.to_string(),
            _ => return Err(CloneFailure::NotFound),
        }
    };
    if cancelled() {
        return Err(CloneFailure::Cancelled);
    }

    let tracking = format!("refs/remotes/origin/{branch}");
    let spec = format!("+refs/heads/{branch}:{tracking}");
    let mut remote = repo
        .remote_with_fetch("origin", &plan.url, &spec)
        .map_err(fail)?;
    {
        let max_bytes = plan.max_bytes;
        let hook = &mut plan.hook;
        let stop = &stop;
        let mut callbacks = RemoteCallbacks::new();
        callbacks.credentials(session.credentials_callback());
        callbacks.transfer_progress(move |p| {
            let snapshot = {
                let mut state = shared.state();
                state.received_bytes = p.received_bytes() as u64;
                state.objects = u32::try_from(p.received_objects()).unwrap_or(u32::MAX);
                state.total_objects = u32::try_from(p.total_objects()).unwrap_or(u32::MAX);
                state.phase = if p.total_objects() > 0 && p.received_objects() == p.total_objects()
                {
                    ClonePhase::Resolving
                } else {
                    ClonePhase::Receiving
                };
                state.clone()
            };
            if let Some(hook) = hook.as_mut() {
                hook(&snapshot);
            }
            if snapshot.received_bytes > max_bytes {
                stop.too_large.store(true, Ordering::SeqCst);
                return false;
            }
            !shared.cancel.is_cancelled()
        });
        callbacks.sideband_progress(|_| !shared.cancel.is_cancelled());
        let mut fetch = FetchOptions::new();
        fetch
            .remote_callbacks(callbacks)
            .proxy_options(ProxyOptions::new())
            .download_tags(AutotagOption::None)
            .update_fetchhead(false)
            .follow_redirects(redirects());
        if plan.depth > 0 {
            fetch.depth(i32::try_from(plan.depth).unwrap_or(i32::MAX));
        }
        remote
            .fetch(&[&spec], Some(&mut fetch), None)
            .map_err(fail)?;
    }
    drop(remote);
    drop(session);
    if cancelled() {
        return Err(CloneFailure::Cancelled);
    }

    // A local branch tracking the fetched one, then the checkout.
    shared.state().phase = ClonePhase::CheckingOut;
    let commit = repo
        .find_reference(&tracking)
        .and_then(|r| r.peel_to_commit())
        .map_err(|_| CloneFailure::Io)?;
    let mut local = repo
        .branch(&branch, &commit, false)
        .map_err(|_| CloneFailure::Io)?;
    local
        .set_upstream(Some(&format!("origin/{branch}")))
        .map_err(|_| CloneFailure::Io)?;
    repo.set_head(&format!("refs/heads/{branch}"))
        .map_err(|_| CloneFailure::Io)?;
    // The checkout cannot be stopped once it runs, and a small pack can hold far more, so
    // the files it would write are measured first against the same limit.
    let limits = (plan.max_bytes, plan.max_entries, plan.max_blob);
    checkout_size(&repo, &commit, limits, &cancelled)?;
    repo.checkout_head(Some(CheckoutBuilder::new().force()))
        .map_err(|_| CloneFailure::Io)?;
    drop(local);
    drop(commit);
    drop(repo);
    confined(&plan.temp).map_err(|_| CloneFailure::Io)?;
    if cancelled() {
        return Err(CloneFailure::Cancelled);
    }

    // Into place. The empty folder made here holds the name; the rename replaces it only
    // while it is still empty, so nothing someone else put there is ever touched.
    match fs::create_dir(&plan.target) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(CloneFailure::NameTaken),
        Err(_) => return Err(CloneFailure::Io),
    }
    if fs::rename(&plan.temp, &plan.target).is_err() {
        let _ = fs::remove_dir(&plan.target);
        return Err(CloneFailure::NameTaken);
    }
    Ok(())
}

/// Sums the sizes of the blobs in `commit`'s tree, one per entry as the checkout writes them,
/// from object headers (nothing is inflated), and counts every entry visited. `TooLarge` once
/// past `limit` bytes or `max_entries` entries, so a tree of shared subtrees stops long before
/// it expands, or at one blob over `max_blob` bytes; `Cancelled` on cancel.
fn checkout_size(
    repo: &Repository,
    commit: &git2::Commit<'_>,
    (limit, max_entries, max_blob): (u64, usize, u64),
    cancelled: &dyn Fn() -> bool,
) -> Result<(), CloneFailure> {
    let tree = commit.tree().map_err(|_| CloneFailure::Io)?;
    let odb = repo.odb().map_err(|_| CloneFailure::Io)?;
    let mut total: u64 = 0;
    let mut entries: usize = 0;
    let mut outcome = Ok(());
    let walked = tree.walk(git2::TreeWalkMode::PreOrder, |_, entry| {
        if cancelled() {
            outcome = Err(CloneFailure::Cancelled);
            return git2::TreeWalkResult::Abort;
        }
        entries += 1;
        if entries > max_entries {
            outcome = Err(CloneFailure::TooLarge);
            return git2::TreeWalkResult::Abort;
        }
        if entry.kind() != Some(git2::ObjectType::Blob) {
            return git2::TreeWalkResult::Ok;
        }
        match odb.read_header(entry.id()) {
            Ok((size, _)) => {
                total = total.saturating_add(size as u64);
                if total > limit || size as u64 > max_blob {
                    outcome = Err(CloneFailure::TooLarge);
                    return git2::TreeWalkResult::Abort;
                }
                git2::TreeWalkResult::Ok
            }
            Err(_) => {
                outcome = Err(CloneFailure::Io);
                git2::TreeWalkResult::Abort
            }
        }
    });
    outcome?;
    walked.map_err(|_| CloneFailure::Io)
}

/// The checkout holds only plain files and folders: with `core.symlinks = false` libgit2 writes
/// links as files, and this check makes sure nothing else came out of the tree.
fn confined(root: &Path) -> io::Result<()> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                if !(dir == root && entry.file_name() == ".git") {
                    stack.push(entry.path());
                }
            } else if !kind.is_file() {
                return Err(io::Error::other("unexpected entry in the checkout"));
            }
        }
    }
    Ok(())
}

/// Where Android keeps its trusted root certificates, newest first: the Conscrypt module's copy
/// (updated through the Play system updates, Android 14 and later), then the system image's.
/// User-added roots are not trusted by apps targeting Android 7 or later, so they are not read.
pub const ANDROID_CA_DIRS: [&str; 2] = [
    "/apex/com.android.conscrypt/cacerts",
    "/system/etc/security/cacerts",
];

/// The certificate blocks (`-----BEGIN CERTIFICATE-----` to `-----END CERTIFICATE-----`, each
/// ending in a newline) of every file in the first of `dirs` that holds any, in file name
/// order. Android's `<hash>.0` files carry a text dump next to the PEM and are named by
/// OpenSSL's old hash, and the vendored OpenSSL is built without file access on Android
/// (`no-stdio`), so the host side loads these blocks from memory. Empty when no folder has one.
pub fn ca_certificates(dirs: &[&Path]) -> Vec<String> {
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        files.sort();
        let mut out = Vec::new();
        for file in files {
            let Ok(text) = fs::read_to_string(&file) else {
                continue;
            };
            let mut rest = text.as_str();
            while let Some(start) = rest.find(BEGIN) {
                let Some(len) = rest[start..].find(END) else {
                    break;
                };
                let end = start + len + END.len();
                out.push(format!("{}\n", &rest[start..end]));
                rest = &rest[end..];
            }
        }
        if !out.is_empty() {
            return out;
        }
    }
    Vec::new()
}

/// Maps a libgit2 error to a failure the app can explain. Its message is never passed on.
fn failure_of(e: &git2::Error) -> CloneFailure {
    use git2::{ErrorClass as Class, ErrorCode as Code};
    let message = e.message();
    let status = |code: &str| message.contains(&format!("status code: {code}"));
    if e.code() == Code::Auth || status("401") || status("403") {
        return CloneFailure::AuthRequired;
    }
    if status("404") {
        return CloneFailure::NotFound;
    }
    if message.contains("unsupported URL protocol") || message.contains("cannot redirect") {
        return CloneFailure::UnsupportedUrl;
    }
    if e.code() == Code::Certificate || e.class() == Class::Ssl {
        return CloneFailure::Tls;
    }
    match e.class() {
        Class::Net | Class::Http => CloneFailure::Network,
        _ => CloneFailure::Io,
    }
}
