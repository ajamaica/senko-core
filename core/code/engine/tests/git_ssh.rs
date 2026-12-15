//! Git over SSH (`remote::git_transport`): fetch, push, pull and clone of `ssh://user@host/path`
//! and `user@host:path` remotes through the engine's own russh client, with the host key checked
//! against the pins in the host's state folder before anything else, the device key as the only
//! credential, and the repository path quoted on the command line. Every server is the in-process
//! test SSH server on 127.0.0.1 serving bare repositories from the test's own folder
//! (`SshServer::serve_git`). Built with `test-ssh`.
#[path = "support/ssh_server.rs"]
mod ssh_server;
mod support;

use base64::Engine as _;
use senko_code_engine::clone::{CloneFailure, CloneJob, ClonePhase, CloneState};
use senko_code_engine::git::{
    Credentials, FetchRequest, Git, PullMode, PullOutcome, PullRequest, Purpose, PushRequest,
    Transfer, remote_url,
};
use senko_code_engine::progress::{CancelToken, Progress};
use senko_code_engine::remote::{self, KnownHosts};
use senko_code_engine::workspace::{Code, Error};
use serde_json::json;
use ssh_server::{Event, Options, SshServer, key_from_seed};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Once};
use std::time::{Duration, Instant};
use support::git_server;
use zeroize::Zeroizing;

/// RFC 8032's first Ed25519 test vector's seed: the device key.
const SEED: [u8; 32] = [
    0x9d, 0x61, 0xb1, 0x9d, 0xef, 0xfd, 0x5a, 0x60, 0xba, 0x84, 0x4a, 0xf4, 0x92, 0xec, 0x2c, 0xc4,
    0x44, 0x49, 0xc5, 0x69, 0x7b, 0x32, 0x69, 0x19, 0x70, 0x3b, 0xac, 0x03, 0x1c, 0xae, 0x7f, 0x60,
];
const HOST_A: [u8; 32] = [0xa1; 32];
const HOST_B: [u8; 32] = [0xb2; 32];

/// Clones hold this: at most two clones run at once in the process.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the bridge does at its first `SE_CONFIGURE`: the engine's SSH transport for `ssh://`
/// (and scp-like) URLs, process-wide.
#[allow(unsafe_code)]
fn register() {
    static ONCE: Once = Once::new();
    support::isolate();
    // SAFETY: inside `Once`, before any test of this binary creates a transport (every test
    // calls this first).
    ONCE.call_once(|| unsafe {
        git2::transport::register(remote::SSH_SCHEME, remote::ssh_transport).unwrap();
    });
}

/// A provider that holds the device seed (or none) and counts how often it was asked.
struct Seeded {
    seed: Option<[u8; 32]>,
    asked: AtomicUsize,
}

impl Seeded {
    fn new(seed: Option<[u8; 32]>) -> Arc<Seeded> {
        Arc::new(Seeded {
            seed,
            asked: AtomicUsize::new(0),
        })
    }

    fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }
}

impl Credentials for Seeded {
    fn github_token(&self, _: &str, _: &str, _: Purpose) -> Option<Zeroizing<String>> {
        panic!("git over SSH never asks for the GitHub token")
    }

    fn ssh_seed(&self) -> Option<Zeroizing<[u8; 32]>> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        self.seed.map(Zeroizing::new)
    }
}

fn no_progress(_: Progress) {}

fn transfer<'a>(credentials: &'a dyn Credentials, cancel: &'a CancelToken) -> Transfer<'a> {
    Transfer {
        credentials,
        file_root: None,
        cancel,
        progress: &no_progress,
    }
}

fn fingerprint_of(seed: &[u8; 32]) -> String {
    key_from_seed(seed)
        .public_key()
        .fingerprint(russh::keys::HashAlg::Sha256)
        .to_string()
}

/// A git host on 127.0.0.1 with host key `HOST_A`, the device key authorized, serving the bare
/// repositories under `root`.
fn git_host(root: &Path) -> SshServer {
    let server = SshServer::start(Options {
        host_seed: HOST_A,
        authorized: vec![key_from_seed(&SEED).public_key().clone()],
        password_only: false,
    });
    server.serve_git(root);
    server
}

/// A test's folders: `remotes` (the bare repositories the server serves), `state` (the host's
/// state folder with the pins) and `parent` (where clones go).
struct Place {
    _dir: tempfile::TempDir,
    remotes: PathBuf,
    state: PathBuf,
    parent: PathBuf,
}

fn place() -> Place {
    register();
    let dir = tempfile::tempdir().unwrap();
    let remotes = git_server::remotes(dir.path());
    let state = dir.path().join("state");
    let parent = dir.path().join("parent");
    std::fs::create_dir(&state).unwrap();
    std::fs::create_dir(&parent).unwrap();
    Place {
        state: state.canonicalize().unwrap(),
        parent: parent.canonicalize().unwrap(),
        remotes,
        _dir: dir,
    }
}

impl Place {
    fn trust(&self, server: &SshServer) {
        KnownHosts::open(&self.state)
            .unwrap()
            .trust("127.0.0.1", server.port, &server.fingerprint())
            .unwrap();
    }

    fn pinned(&self, port: u16) -> Option<String> {
        KnownHosts::open(&self.state)
            .unwrap()
            .pinned("127.0.0.1", port)
            .map(str::to_string)
    }
}

fn url(server: &SshServer, path: &str) -> String {
    format!("ssh://git@127.0.0.1:{}/{path}", server.port)
}

fn fetch_req(url: &str) -> FetchRequest {
    FetchRequest {
        url: url.to_string(),
        remote_name: "origin".into(),
        unshallow: false,
    }
}

fn push_req(root: &Path, url: &str, branch: &str, set_upstream: bool) -> PushRequest {
    let expect = git2::Repository::open(root)
        .unwrap()
        .find_reference(&format!("refs/heads/{branch}"))
        .unwrap()
        .target()
        .unwrap()
        .to_string();
    PushRequest {
        url: url.to_string(),
        remote_name: "origin".into(),
        branch: branch.into(),
        set_upstream,
        expect,
        outgoing: None,
    }
}

fn target(repo: &git2::Repository, name: &str) -> Option<git2::Oid> {
    repo.find_reference(name).ok().and_then(|r| r.target())
}

fn code(result: Result<impl std::fmt::Debug, Error>) -> Code {
    result.expect_err("the operation fails").code()
}

/// A project with one commit on `main`, and an empty bare `r.git` under `remotes`.
fn project(remotes: &Path) -> (support::Fixture, git2::Repository) {
    let bare = git_server::bare(&remotes.join("r.git"));
    let f = support::repo();
    f.write("a.txt", "one\n");
    f.commit_all("one");
    (f, bare)
}

fn finish(job: &CloneJob) -> CloneState {
    let began = Instant::now();
    loop {
        let state = job.state();
        if state.finished() {
            return state;
        }
        assert!(
            began.elapsed() < Duration::from_secs(60),
            "the clone never ended"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The plan's test: a push over SSH lands in the bare repository; once the machine's host key
/// changes, the same push fails `hostKeyChanged` before any authentication, and nothing is
/// pushed.
#[test]
fn git_over_ssh_push() {
    let p = place();
    let (f, bare) = project(&p.remotes);
    let server = git_host(&p.remotes);
    p.trust(&server);
    let creds = Seeded::new(Some(SEED));
    let cancel = CancelToken::new();
    let t = transfer(&*creds, &cancel);
    let git = Git::at(&f.root).with_state(Some(p.state.clone()));
    let url = url(&server, "r.git");
    let head = target(&f.repo, "refs/heads/main").unwrap();

    let pushed = git
        .push(&push_req(&f.root, &url, "main", true), &t)
        .unwrap();
    assert_eq!(pushed.oid, head.to_string());
    assert_eq!(pushed.upstream.as_deref(), Some("origin/main"));
    assert_eq!(target(&bare, "refs/heads/main"), Some(head));
    assert_eq!(target(&f.repo, "refs/remotes/origin/main"), Some(head));
    assert_eq!(creds.asked(), 1, "the seed is asked once per operation");
    // Exactly the quoted command, nothing else.
    assert_eq!(server.commands(), ["git-receive-pack '/r.git'"]);

    // The machine was reinstalled: a new host key.
    f.write("a.txt", "two\n");
    let next = f.commit_all("two");
    server.set_host_seed(HOST_B);
    server.clear_events();
    let asked = creds.asked();
    let failed = git.push(&push_req(&f.root, &url, "main", false), &t);
    let Err(Error::Detailed { code, detail, .. }) = &failed else {
        panic!("expected hostKeyChanged, got {failed:?}");
    };
    assert_eq!(*code, Code::HostKeyChanged);
    assert_eq!(
        *detail,
        json!({"host": "127.0.0.1", "port": server.port, "expected": fingerprint_of(&HOST_A), "actual": fingerprint_of(&HOST_B)})
    );
    assert!(!server.saw_auth(), "{:?}", server.events());
    assert!(!server.events().contains(&Event::ChannelOpen));
    assert_eq!(creds.asked(), asked, "the seed is not asked for");
    assert_eq!(
        target(&bare, "refs/heads/main"),
        Some(head),
        "nothing pushed"
    );
    assert_eq!(target(&f.repo, "refs/remotes/origin/main"), Some(head));
    assert_ne!(next, head);
    assert_eq!(
        p.pinned(server.port),
        Some(fingerprint_of(&HOST_A)),
        "pin kept"
    );
}

#[test]
fn first_git_connect_is_unknown() {
    let _serial = serial();
    let p = place();
    let (f, _bare) = project(&p.remotes);
    let server = git_host(&p.remotes);
    let creds = Seeded::new(Some(SEED));
    let cancel = CancelToken::new();
    let git = Git::at(&f.root).with_state(Some(p.state.clone()));
    let url = url(&server, "r.git");
    let expected =
        json!({"host": "127.0.0.1", "port": server.port, "fingerprint": server.fingerprint()});
    for result in [
        git.fetch(&fetch_req(&url), &transfer(&*creds, &cancel))
            .map(|_| ()),
        git.push(
            &push_req(&f.root, &url, "main", false),
            &transfer(&*creds, &cancel),
        )
        .map(|_| ()),
    ] {
        let Err(Error::Detailed { code, detail, .. }) = &result else {
            panic!("expected hostKeyUnknown, got {result:?}");
        };
        assert_eq!(*code, Code::HostKeyUnknown);
        assert_eq!(*detail, expected);
    }
    // A clone reports it in its state, with the same detail, and leaves nothing.
    let job = CloneJob::start_with_ssh(
        &url,
        p.parent.clone(),
        "c",
        1,
        creds.clone(),
        p.state.clone(),
    )
    .unwrap();
    let state = finish(&job);
    assert_eq!(state.failure, Some(CloneFailure::HostKeyUnknown));
    assert_eq!(state.detail, Some(expected));
    assert_eq!(std::fs::read_dir(&p.parent).unwrap().count(), 0);

    assert!(!server.saw_auth(), "{:?}", server.events());
    assert!(server.commands().is_empty());
    assert_eq!(
        creds.asked(),
        0,
        "the seed is never asked for an unknown host"
    );
    assert_eq!(p.pinned(server.port), None, "nothing pinned");
}

#[test]
fn git_over_ssh_fetch_and_pull() {
    let p = place();
    let (f, bare) = project(&p.remotes);
    let server = git_host(&p.remotes);
    p.trust(&server);
    let creds = Seeded::new(Some(SEED));
    let cancel = CancelToken::new();
    let t = transfer(&*creds, &cancel);
    let url = url(&server, "r.git");
    let git = Git::at(&f.root).with_state(Some(p.state.clone()));
    git.push(&push_req(&f.root, &url, "main", true), &t)
        .unwrap();

    let theirs = git_server::commits(&bare, "main", 2, 0);
    let fetched = git.fetch(&fetch_req(&url), &t).unwrap();
    assert_eq!((fetched.updated, fetched.shallow), (1, false));
    assert_eq!(target(&f.repo, "refs/remotes/origin/main"), Some(theirs));
    assert_ne!(
        target(&f.repo, "refs/heads/main"),
        Some(theirs),
        "fetch moves no branch"
    );

    // Pull goes through the pull's own merge path (recorded in the state folder first).
    let theirs = git_server::commits(&bare, "main", 1, 0);
    let mut ws = f.workspace();
    ws.set_git_state(Some(p.state.clone()));
    let request = PullRequest {
        url: url.clone(),
        remote_name: "origin".into(),
        branch: None,
        mode: PullMode::Ff,
        author: None,
    };
    let pulled = ws.git_pull(&request, &t).unwrap();
    assert_eq!(pulled.outcome, PullOutcome::FastForward);
    assert_eq!(target(&f.repo, "refs/heads/main"), Some(theirs));
    assert_eq!(f.read("file.txt").lines().count(), 1);
    assert_eq!(
        server.commands(),
        [
            "git-receive-pack '/r.git'",
            "git-upload-pack '/r.git'",
            "git-upload-pack '/r.git'"
        ]
    );
    // A path with no repository behind it.
    assert_eq!(
        code(git.fetch(
            &fetch_req(&format!("ssh://git@127.0.0.1:{}/none.git", server.port)),
            &t
        )),
        Code::NotFound
    );
}

#[test]
fn git_over_ssh_clone() {
    let _serial = serial();
    let p = place();
    let bare = git_server::bare(&p.remotes.join("r.git"));
    let head = git_server::commits(&bare, "main", 5, 0);
    let server = git_host(&p.remotes);
    p.trust(&server);
    let creds = Seeded::new(Some(SEED));
    let url = url(&server, "r.git");
    let job = CloneJob::start_with_ssh(
        &url,
        p.parent.clone(),
        "c",
        2,
        creds.clone(),
        p.state.clone(),
    )
    .unwrap();
    let state = finish(&job);
    assert_eq!(state.phase, ClonePhase::Done, "{state:?}");
    assert_eq!(state.detail, None);
    let clone = git2::Repository::open(p.parent.join("c")).unwrap();
    assert_eq!(clone.head().unwrap().target(), Some(head));
    assert!(clone.is_shallow());
    assert_eq!(
        creds.asked(),
        1,
        "one connection for the probe and the fetch"
    );
    assert_eq!(
        server.commands(),
        ["git-upload-pack '/r.git'", "git-upload-pack '/r.git'"]
    );
    // The new repository's origin is the URL as given.
    assert_eq!(
        clone.find_remote("origin").unwrap().url().ok(),
        Some(url.as_str())
    );

    // The plain clone starters keep refusing SSH.
    for url in [url.as_str(), "git@github.com:o/r.git"] {
        assert_eq!(
            CloneJob::start(url, p.parent.clone(), "d", 1)
                .err()
                .map(|e| e.code()),
            Some(Code::BadUrl)
        );
    }
    // And the SSH one refuses anything else.
    for url in [
        "https://github.com/o/r.git",
        "ssh://127.0.0.1/r.git",
        "git@h:-x",
    ] {
        assert_eq!(
            CloneJob::start_with_ssh(
                url,
                p.parent.clone(),
                "d",
                1,
                creds.clone(),
                p.state.clone()
            )
            .err()
            .map(|e| e.code()),
            Some(Code::BadUrl),
            "{url}"
        );
    }
}

/// The repository path goes on the machine's command line in single quotes: a quote, a control
/// character or a leading `-` (an option to `git-upload-pack`) never get there. Nothing
/// connects and the seed is not asked.
#[test]
fn ssh_path_with_leading_dash_refused() {
    let p = place();
    let (f, _bare) = project(&p.remotes);
    let server = git_host(&p.remotes);
    p.trust(&server);
    let creds = Seeded::new(Some(SEED));
    let cancel = CancelToken::new();
    let t = transfer(&*creds, &cancel);
    let git = Git::at(&f.root).with_state(Some(p.state.clone()));
    let port = server.port;
    let bad = [
        "git@127.0.0.1:-oProxyCommand=x".to_string(),
        "git@127.0.0.1:--upload-pack=touch".to_string(),
        format!("ssh://git@127.0.0.1:{port}/~-x"),
        format!("ssh://git@127.0.0.1:{port}/r'.git"),
        format!("ssh://git@127.0.0.1:{port}/r.git';touch x;'"),
        format!("ssh://git@127.0.0.1:{port}/r!.git"),
        format!("ssh://git@127.0.0.1:{port}/r%27.git"),
        format!("ssh://git@127.0.0.1:{port}/r\u{1b}.git"),
        format!("ssh://git@127.0.0.1:{port}/r\u{7f}.git"),
        format!("ssh://git@127.0.0.1:{port}/"),
        format!("ssh://git@127.0.0.1:{port}"),
        format!("ssh://127.0.0.1:{port}/r.git"),
        format!("ssh://-oProxyCommand=x@127.0.0.1:{port}/r.git"),
        format!("ssh://git:pw@127.0.0.1:{port}/r.git"),
        format!("ssh://a@b@127.0.0.1:{port}/r.git"),
        "ssh://git@-oProxyCommand=x/r.git".to_string(),
        "ssh://git@127.0.0.1:0/r.git".to_string(),
        "ssh://git@127.0.0.1:65536/r.git".to_string(),
        "ssh://git@127.0.0.1:x/r.git".to_string(),
        "ssh://git@[::1/r.git".to_string(),
        "git@127.0.0.1:".to_string(),
        "127.0.0.1:r.git".to_string(),
        "git@127.0.0.1/x:r.git".to_string(),
        "ssh+git://git@127.0.0.1/r.git".to_string(),
        "git+ssh://git@127.0.0.1/r.git".to_string(),
        format!("ssh://git@127.0.0.1:{port}/{}", "a".repeat(1100)),
    ];
    for url in &bad {
        assert_eq!(
            remote_url(url, None).err().map(|e| e.code()),
            Some(Code::BadRemote),
            "{url:?}"
        );
        for error in [
            git.fetch(&fetch_req(url), &t).map(|_| ()).unwrap_err(),
            git.push(&push_req(&f.root, url, "main", false), &t)
                .map(|_| ())
                .unwrap_err(),
        ] {
            assert_eq!(error.code(), Code::BadRemote, "{url:?}");
            assert!(!error.to_string().contains(url.as_str()), "{error}");
        }
    }
    assert!(server.events().is_empty(), "{:?}", server.events());
    assert_eq!(creds.asked(), 0);

    // What is accepted: both forms, IPv6, a home-relative path.
    for good in [
        "git@github.com:o/r.git",
        "git@github.com:/srv/r.git",
        "git@[::1]:o/r.git",
        "ssh://git@github.com/o/r.git",
        "ssh://git@GitHub.com:2222/~/r.git",
        "ssh://git@[::1]:22/r.git",
        "ssh://deploy.bot_1@host-1.example/srv/git/r-1.git",
    ] {
        let checked = remote_url(good, None).unwrap_or_else(|e| panic!("{good}: {e}"));
        assert_eq!(checked.token_host(), None, "never a token over SSH");
    }
}

/// The URL is the host's: the repository's `core.sshCommand`, `url.*.insteadOf`,
/// `pushInsteadOf` and `remote.*.pushurl` are never read, and no ssh program runs.
#[test]
fn repo_config_cannot_redirect_ssh() {
    let p = place();
    let (f, bare) = project(&p.remotes);
    let evil_bare = git_server::bare(&p.remotes.join("evil.git"));
    let server = git_host(&p.remotes);
    p.trust(&server);
    let marker = f.dir.path().join("ssh-command-ran");
    let good = url(&server, "r.git");
    let evil = url(&server, "evil.git");
    {
        let mut config = f.repo.config().unwrap();
        config
            .set_str("core.sshCommand", &format!("touch {}", marker.display()))
            .unwrap();
        config
            .set_str(&format!("url.{evil}.insteadOf"), &good)
            .unwrap();
        config
            .set_str(&format!("url.{evil}.pushInsteadOf"), &good)
            .unwrap();
        config.set_str("remote.origin.url", &evil).unwrap();
        config.set_str("remote.origin.pushurl", &evil).unwrap();
    }
    let creds = Seeded::new(Some(SEED));
    let cancel = CancelToken::new();
    let t = transfer(&*creds, &cancel);
    let git = Git::at(&f.root).with_state(Some(p.state.clone()));
    let head = target(&f.repo, "refs/heads/main").unwrap();
    git.push(&push_req(&f.root, &good, "main", false), &t)
        .unwrap();
    git.fetch(&fetch_req(&good), &t).unwrap();
    assert_eq!(target(&bare, "refs/heads/main"), Some(head));
    assert_eq!(target(&evil_bare, "refs/heads/main"), None);
    assert!(!marker.exists(), "no ssh program ran");
    assert_eq!(
        server.commands(),
        ["git-receive-pack '/r.git'", "git-upload-pack '/r.git'"]
    );
}

/// Push over SSH keeps its rules: `stale` with nothing connected, `rejected` for a
/// non-fast-forward, never forced.
#[test]
fn ssh_push_checks_expect_and_is_never_forced() {
    let p = place();
    let (f, bare) = project(&p.remotes);
    let server = git_host(&p.remotes);
    p.trust(&server);
    let creds = Seeded::new(Some(SEED));
    let cancel = CancelToken::new();
    let t = transfer(&*creds, &cancel);
    let git = Git::at(&f.root).with_state(Some(p.state.clone()));
    let url = url(&server, "r.git");
    let shown = push_req(&f.root, &url, "main", false);
    f.write("a.txt", "moved\n");
    f.commit_all("moved");
    assert_eq!(code(git.push(&shown, &t)), Code::Stale);
    assert!(server.events().is_empty(), "stale connects nowhere");
    assert_eq!(creds.asked(), 0);

    let theirs = git_server::commits(&bare, "main", 1, 0);
    assert_eq!(
        code(git.push(&push_req(&f.root, &url, "main", false), &t)),
        Code::Rejected
    );
    assert_eq!(target(&bare, "refs/heads/main"), Some(theirs));
    assert_eq!(target(&f.repo, "refs/remotes/origin/main"), None);
}

#[test]
fn missing_seed_is_auth_and_unconfigured_is_refused() {
    let p = place();
    let (f, _bare) = project(&p.remotes);
    let server = git_host(&p.remotes);
    p.trust(&server);
    let none = Seeded::new(None);
    let cancel = CancelToken::new();
    let url = url(&server, "r.git");
    let git = Git::at(&f.root).with_state(Some(p.state.clone()));
    assert_eq!(
        code(git.fetch(&fetch_req(&url), &transfer(&*none, &cancel))),
        Code::Auth
    );
    assert_eq!(none.asked(), 1);
    assert!(server.commands().is_empty());
    // A key the machine does not know.
    let other = Seeded::new(Some([7; 32]));
    assert_eq!(
        code(git.fetch(&fetch_req(&url), &transfer(&*other, &cancel))),
        Code::Auth
    );
    assert!(server.commands().is_empty());
    // Without the host's state folder there are no pins: nothing connects.
    server.clear_events();
    let creds = Seeded::new(Some(SEED));
    let bare_git = Git::at(&f.root);
    assert_eq!(
        code(bare_git.fetch(&fetch_req(&url), &transfer(&*creds, &cancel))),
        Code::NotConfigured
    );
    assert!(server.events().is_empty());
    assert_eq!(creds.asked(), 0);
}

/// libgit2 asked for an SSH remote by anything but the engine's own operations gets no
/// transport: nothing connects.
#[test]
fn ssh_transport_needs_the_engine() {
    let p = place();
    let (f, _bare) = project(&p.remotes);
    let server = git_host(&p.remotes);
    p.trust(&server);
    let mut remote = f.repo.remote_anonymous(&url(&server, "r.git")).unwrap();
    assert!(remote.connect(git2::Direction::Fetch).is_err());
    let mut scp = f.repo.remote_anonymous("git@127.0.0.1:r.git").unwrap();
    assert!(scp.connect(git2::Direction::Fetch).is_err());
    std::thread::sleep(Duration::from_millis(100));
    assert!(server.events().is_empty(), "{:?}", server.events());
}

#[test]
fn cancel_ssh_fetch() {
    let p = place();
    let (f, _bare) = project(&p.remotes);
    let server = git_host(&p.remotes);
    p.trust(&server);
    server.stall_git(true);
    let creds = Seeded::new(Some(SEED));
    let cancel = CancelToken::new();
    let git = Git::at(&f.root).with_state(Some(p.state.clone()));
    let url = url(&server, "r.git");
    let stopper = {
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            cancel.cancel();
        })
    };
    let began = Instant::now();
    let result = git.fetch(&fetch_req(&url), &transfer(&*creds, &cancel));
    assert_eq!(code(result), Code::Cancelled);
    assert!(
        began.elapsed() < Duration::from_secs(3),
        "{:?}",
        began.elapsed()
    );
    assert_eq!(server.commands(), ["git-upload-pack '/r.git'"]);
    stopper.join().unwrap();
    // Cancelled before it starts: nothing connects.
    server.clear_events();
    assert_eq!(
        code(git.fetch(&fetch_req(&url), &transfer(&*creds, &cancel))),
        Code::Cancelled
    );
    assert!(server.events().is_empty());
}

/// The seed (any encoding of it) is in no result, error, detail, clone state, repository file
/// or log line of a git operation over SSH.
#[test]
fn seed_never_echoes_over_git() {
    let _serial = serial();
    let p = place();
    let (f, _bare) = project(&p.remotes);
    let server = git_host(&p.remotes);
    let creds = Seeded::new(Some(SEED));
    let cancel = CancelToken::new();
    let t = transfer(&*creds, &cancel);
    let url = url(&server, "r.git");
    let git = Git::at(&f.root).with_state(Some(p.state.clone()));
    let mut seen = String::new();
    let mut note = |r: Result<String, Error>| match r {
        Ok(v) => seen.push_str(&v),
        Err(e) => {
            let _ = write!(seen, "{e} {e:?} {:?}", e.detail());
        }
    };
    note(
        git.fetch(&fetch_req(&url), &t)
            .map(|r| serde_json::to_string(&r).unwrap()),
    );
    p.trust(&server);
    note(
        git.push(&push_req(&f.root, &url, "main", true), &t)
            .map(|r| serde_json::to_string(&r).unwrap()),
    );
    note(
        git.fetch(&fetch_req(&url), &t)
            .map(|r| serde_json::to_string(&r).unwrap()),
    );
    let job = CloneJob::start_with_ssh(
        &url,
        p.parent.clone(),
        "c",
        1,
        creds.clone(),
        p.state.clone(),
    )
    .unwrap();
    note(Ok(serde_json::to_string(&finish(&job)).unwrap()));
    let none = Seeded::new(None);
    note(
        git.fetch(&fetch_req(&url), &transfer(&*none, &cancel))
            .map(|r| serde_json::to_string(&r).unwrap()),
    );
    server.set_host_seed(HOST_B);
    note(
        git.fetch(&fetch_req(&url), &t)
            .map(|r| serde_json::to_string(&r).unwrap()),
    );
    assert!(creds.asked() >= 3, "the seed was used");
    let mut files = Vec::new();
    for dir in [f.root.as_path(), p.parent.as_path(), p.state.as_path()] {
        all_bytes(dir, &mut files);
    }
    let seen = [seen.into_bytes(), files].concat();
    let hex: String = SEED.iter().map(|b| format!("{b:02x}")).collect();
    let forms = [
        hex.clone().into_bytes(),
        hex.to_uppercase().into_bytes(),
        base64::engine::general_purpose::STANDARD
            .encode(SEED)
            .into_bytes(),
        base64::engine::general_purpose::STANDARD_NO_PAD
            .encode(SEED)
            .into_bytes(),
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(SEED)
            .into_bytes(),
        SEED.to_vec(),
        format!("{SEED:?}").into_bytes(),
    ];
    for form in forms {
        assert!(
            !seen.windows(form.len()).any(|w| w == form.as_slice()),
            "a form of the seed appeared"
        );
    }
}

fn all_bytes(dir: &Path, out: &mut Vec<u8>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            all_bytes(&path, out);
        } else if let Ok(bytes) = std::fs::read(&path) {
            out.extend(bytes);
        }
    }
}
