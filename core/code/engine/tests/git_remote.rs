//! Network git: fetch, push and the credentialed clone, against servers on this machine only
//! (`support::git_server`: `file://` bare repositories, `git http-backend` on 127.0.0.1, a proxy
//! that drops or slows the connection). Built with `test-remote`, under which
//! `http://127.0.0.1:<port>` stands for GitHub and `http://localhost:<port>` for another host.
//! Clone tests hold `SERIAL`: at most two clones run at once in the process.
mod support;

use senko_code_engine::clone::{CloneFailure, CloneJob, ClonePhase, CloneState};
use senko_code_engine::git::{
    Credentials, FetchRequest, Git, Purpose, PushRequest, Transfer, remote_url,
};
use senko_code_engine::progress::{CancelToken, Progress};
use senko_code_engine::workspace::{Code, Error};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};
use support::git_server::{self, Counter, Flaky, FlakyProxy, HttpServer, Options};
use zeroize::Zeroizing;

const SENTINEL: &str = "SENKO-SENTINEL-7f3a";

static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// A provider that records every request and answers with `token`.
#[derive(Default)]
struct Recorder {
    token: Option<String>,
    calls: Mutex<Vec<(String, String, Purpose)>>,
}

impl Recorder {
    fn with(token: &str) -> Arc<Recorder> {
        Arc::new(Recorder {
            token: Some(token.to_string()),
            calls: Mutex::new(Vec::new()),
        })
    }

    fn none() -> Arc<Recorder> {
        Arc::new(Recorder::default())
    }

    fn calls(&self) -> Vec<(String, String, Purpose)> {
        self.calls.lock().unwrap().clone()
    }
}

impl Credentials for Recorder {
    fn github_token(&self, url: &str, host: &str, purpose: Purpose) -> Option<Zeroizing<String>> {
        self.calls
            .lock()
            .unwrap()
            .push((url.to_string(), host.to_string(), purpose));
        self.token.clone().map(Zeroizing::new)
    }

    fn ssh_seed(&self) -> Option<Zeroizing<[u8; 32]>> {
        None
    }
}

fn no_progress(_: Progress) {}

fn transfer<'a>(
    credentials: &'a dyn Credentials,
    file_root: Option<&'a Path>,
    cancel: &'a CancelToken,
) -> Transfer<'a> {
    Transfer {
        credentials,
        file_root,
        cancel,
        progress: &no_progress,
    }
}

fn fetch_req(url: &str) -> FetchRequest {
    FetchRequest {
        url: url.to_string(),
        remote_name: "origin".into(),
        unshallow: false,
    }
}

/// A push of `branch` as it is now in the repository at `root` (`expect` = its commit, or
/// zeros when there is no such branch).
fn push_req(root: &Path, url: &str, branch: &str, set_upstream: bool) -> PushRequest {
    let expect = git2::Repository::open(root)
        .ok()
        .and_then(|r| {
            r.find_reference(&format!("refs/heads/{branch}"))
                .ok()
                .and_then(|r| r.target())
        })
        .map_or_else(|| "0".repeat(40), |oid| oid.to_string());
    PushRequest {
        url: url.to_string(),
        remote_name: "origin".into(),
        branch: branch.into(),
        set_upstream,
        expect,
        outgoing: None,
    }
}

fn code(result: Result<impl std::fmt::Debug, Error>) -> Code {
    result.expect_err("the operation fails").code()
}

/// Polls a clone until it finishes (60 s at most).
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

/// A test's folders: `remotes` (bare repositories, the server's root and the file:// root)
/// and `parent` (where clones go).
struct Place {
    /// Removed with the test.
    _dir: tempfile::TempDir,
    remotes: PathBuf,
    parent: PathBuf,
}

fn place() -> Place {
    support::isolate();
    let dir = tempfile::tempdir().unwrap();
    let remotes = git_server::remotes(dir.path());
    let parent = dir.path().join("parent");
    fs::create_dir(&parent).unwrap();
    let parent = parent.canonicalize().unwrap();
    Place {
        _dir: dir,
        remotes,
        parent,
    }
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// A project repository with one commit on `main`, pushed to the bare repository `r.git`
/// under `remotes` (through libgit2 directly, not the code under test).
fn project_pushed(remotes: &Path) -> (support::Fixture, git2::Repository) {
    let bare = git_server::bare(&remotes.join("r.git"));
    let f = support::repo();
    f.write("a.txt", "one\n");
    f.commit_all("one");
    let mut remote = f
        .repo
        .remote_anonymous(&git_server::file_url(&remotes.join("r.git")))
        .unwrap();
    remote
        .push(&["refs/heads/main:refs/heads/main"], None)
        .unwrap();
    drop(remote);
    (f, bare)
}

fn target(repo: &git2::Repository, name: &str) -> Option<git2::Oid> {
    repo.find_reference(name).ok().and_then(|r| r.target())
}

#[test]
fn clone_is_shallow() {
    let _serial = serial();
    let p = place();
    let bare = git_server::bare(&p.remotes.join("r.git"));
    git_server::commits(&bare, "main", 120, 0);
    let server = HttpServer::start(&p.remotes, Options::default());
    let url = server.github_url("r.git");
    let job = CloneJob::start(&url, p.parent.clone(), "p", 50).unwrap();
    let state = finish(&job);
    assert_eq!(state.phase, ClonePhase::Done, "{state:?}");
    let root = p.parent.join("p");
    let git = Git::at(&root);
    assert!(git.status().unwrap().shallow);
    assert_eq!(git.log(None, 0, 200).unwrap().len(), 50);
    // The anonymous clone's probe only connects: only the fetch's rounds, and only the
    // shallow history in the store.
    assert_eq!(commit_objects(&root), 50);
    assert_eq!(
        server
            .seen()
            .accepted
            .iter()
            .filter(|r| r.contains("info/refs"))
            .count(),
        2,
        "one ref listing for the probe, one for the fetch"
    );

    let none = Recorder::none();
    let cancel = CancelToken::new();
    let request = FetchRequest {
        unshallow: true,
        ..fetch_req(&url)
    };
    let result = git
        .fetch(&request, &transfer(&*none, None, &cancel))
        .unwrap();
    assert!(!result.shallow);
    assert!(!git.status().unwrap().shallow);
    assert_eq!(git.log(None, 0, 200).unwrap().len(), 120);
    assert!(none.calls().is_empty(), "a public server never asks");
}

/// The `git-upload-pack` POSTs the server served past its auth check (negotiation and pack
/// rounds; a shallow fetch takes more than one).
fn pack_requests(server: &HttpServer) -> usize {
    server
        .seen()
        .accepted
        .iter()
        .filter(|r| r.starts_with("POST") && r.ends_with("git-upload-pack"))
        .count()
}

/// Commit objects in a repository's object store.
fn commit_objects(root: &Path) -> usize {
    let repo = git2::Repository::open(root).unwrap();
    let odb = repo.odb().unwrap();
    let mut commits = 0;
    odb.foreach(|oid| {
        if odb.read_header(*oid).unwrap().1 == git2::ObjectType::Commit {
            commits += 1;
        }
        true
    })
    .unwrap();
    commits
}

#[test]
fn token_clone_is_shallow() {
    let _serial = serial();
    let p = place();
    let bare = git_server::bare(&p.remotes.join("r.git"));
    git_server::commits(&bare, "main", 120, 0);
    let server = HttpServer::start(
        &p.remotes,
        Options {
            token: Some("tok-123".into()),
            ..Options::default()
        },
    );
    let recorder = Recorder::with("tok-123");
    let url = server.github_url("r.git");
    let job =
        CloneJob::start_with_github(&url, p.parent.clone(), "p", 50, recorder.clone()).unwrap();
    let state = finish(&job);
    assert_eq!(state.phase, ClonePhase::Done, "{state:?}");
    let root = p.parent.join("p");
    let git = Git::at(&root);
    assert!(git.status().unwrap().shallow);
    assert_eq!(git.log(None, 0, 200).unwrap().len(), 50);
    assert_eq!(
        commit_objects(&root),
        50,
        "only the shallow history was downloaded"
    );
    assert!(
        !root.join(".git/refs/senko-probe").exists(),
        "the probe wrote no ref"
    );
    // The probe asked for no pack: the token clone makes exactly the pack requests an
    // anonymous clone of the same repository makes (the fetch's own rounds).
    let open = HttpServer::start(&p.remotes, Options::default());
    let job = CloneJob::start(&open.github_url("r.git"), p.parent.clone(), "q", 50).unwrap();
    assert_eq!(finish(&job).phase, ClonePhase::Done);
    assert!(pack_requests(&open) >= 1);
    assert_eq!(
        pack_requests(&server),
        pack_requests(&open),
        "{:?}",
        server.seen().accepted
    );
    assert_eq!(recorder.calls().len(), 1);
}

#[test]
fn cancel_token_clone_during_probe() {
    let _serial = serial();
    let p = place();
    let bare = git_server::bare(&p.remotes.join("r.git"));
    git_server::commits(&bare, "main", 1, 4 << 20);
    let server = HttpServer::start(
        &p.remotes,
        Options {
            token: Some("tok-123".into()),
            ..Options::default()
        },
    );
    // Slow enough that the probe's first answer (the 401) takes a while to arrive.
    let proxy = FlakyProxy::start(
        server.port,
        Flaky {
            throttle: Some((16, Duration::from_millis(40))),
            ..Flaky::default()
        },
    );
    let recorder = Recorder::with("tok-123");
    let job = CloneJob::start_with_github(
        &proxy.github_url("r.git"),
        p.parent.clone(),
        "p",
        50,
        recorder.clone(),
    )
    .unwrap();
    let asked = Instant::now();
    job.cancel();
    let state = finish(&job);
    assert_eq!(state.failure, Some(CloneFailure::Cancelled), "{state:?}");
    assert!(
        asked.elapsed() < Duration::from_secs(3),
        "{:?}",
        asked.elapsed()
    );
    assert!(
        recorder.calls().is_empty(),
        "a cancelled clone asks for no token"
    );
    assert_eq!(pack_requests(&server), 0);
    assert!(entries(&p.parent).is_empty());
}

#[test]
fn https_clone_asks_once_for_github_host() {
    let _serial = serial();
    let p = place();
    let bare = git_server::bare(&p.remotes.join("r.git"));
    git_server::commits(&bare, "main", 3, 0);
    let server = HttpServer::start(
        &p.remotes,
        Options {
            token: Some("tok-123".into()),
            ..Options::default()
        },
    );
    let url = server.github_url("r.git");

    // Anonymous: the provider is never asked, and the server's 401 is authRequired.
    let unused = Recorder::with("tok-123");
    let job = CloneJob::start(&url, p.parent.clone(), "anon", 50).unwrap();
    assert_eq!(finish(&job).failure, Some(CloneFailure::AuthRequired));
    assert!(unused.calls().is_empty());

    let recorder = Recorder::with("tok-123");
    let job =
        CloneJob::start_with_github(&url, p.parent.clone(), "p", 50, recorder.clone()).unwrap();
    let state = finish(&job);
    assert_eq!(state.phase, ClonePhase::Done, "{state:?}");
    assert_eq!(
        recorder.calls(),
        [(url.clone(), "127.0.0.1".to_string(), Purpose::Clone)]
    );
    let seen = server.seen();
    assert!(!seen.users.is_empty());
    assert!(seen.users.iter().all(|u| u == "x-access-token"));
    drop(seen);
    assert_eq!(entries(&p.parent), ["p"]);
    // The URL in the new repository's config has no user name or token.
    let config = fs::read_to_string(p.parent.join("p/.git/config")).unwrap();
    assert!(config.contains(&url) && !config.contains("tok-123") && !config.contains('@'));
}

#[test]
fn token_only_for_github_host() {
    let _serial = serial();
    let p = place();
    let (f, _bare) = project_pushed(&p.remotes);
    let server = HttpServer::start(
        &p.remotes,
        Options {
            token: Some("tok-123".into()),
            ..Options::default()
        },
    );
    let recorder = Recorder::with("tok-123");
    let url = server.other_url("r.git");
    let job =
        CloneJob::start_with_github(&url, p.parent.clone(), "p", 50, recorder.clone()).unwrap();
    assert_eq!(finish(&job).failure, Some(CloneFailure::AuthRequired));
    assert!(recorder.calls().is_empty());
    assert!(entries(&p.parent).is_empty());

    let cancel = CancelToken::new();
    let t = transfer(&*recorder, None, &cancel);
    assert_eq!(
        code(Git::at(&f.root).fetch(&fetch_req(&url), &t)),
        Code::Auth
    );
    assert_eq!(
        code(Git::at(&f.root).push(&push_req(&f.root, &url, "main", false), &t)),
        Code::Auth
    );
    assert!(recorder.calls().is_empty());
    assert!(
        server.seen().authorizations.is_empty(),
        "no credential went out"
    );

    // Only https on github.com (port 443 or none) and the test's 127.0.0.1 get a token.
    for (url, host) in [
        ("https://github.com/o/r.git", Some("github.com")),
        ("https://GitHub.com:443/o/r", Some("github.com")),
        ("http://127.0.0.1:9/o/r.git", Some("127.0.0.1")),
        ("https://github.com:8443/o/r.git", None),
        ("https://gist.github.com/o/r.git", None),
        ("https://github.com.evil.example/o/r.git", None),
        ("https://example.com/github.com/r.git", None),
        ("http://localhost:9/o/r.git", None),
    ] {
        let checked = remote_url(url, None).unwrap();
        assert_eq!(checked.token_host(), host, "{url}");
    }
}

#[test]
fn missing_token_is_auth() {
    let _serial = serial();
    let p = place();
    let (f, _bare) = project_pushed(&p.remotes);
    let server = HttpServer::start(
        &p.remotes,
        Options {
            token: Some("tok-123".into()),
            ..Options::default()
        },
    );
    let url = server.github_url("r.git");
    let none = Recorder::none();
    let job = CloneJob::start_with_github(&url, p.parent.clone(), "p", 50, none.clone()).unwrap();
    assert_eq!(finish(&job).failure, Some(CloneFailure::AuthRequired));
    assert!(
        entries(&p.parent).is_empty(),
        "no folder left under the parent"
    );
    assert_eq!(none.calls().len(), 1);

    let cancel = CancelToken::new();
    let t = transfer(&*none, None, &cancel);
    assert_eq!(
        code(Git::at(&f.root).fetch(&fetch_req(&url), &t)),
        Code::Auth
    );
    assert_eq!(
        code(Git::at(&f.root).push(&push_req(&f.root, &url, "main", false), &t)),
        Code::Auth
    );

    // A wrong token is asked for once per operation and refused, never retried forever.
    let wrong = Recorder::with("wrong");
    let t = transfer(&*wrong, None, &cancel);
    assert_eq!(
        code(Git::at(&f.root).fetch(&fetch_req(&url), &t)),
        Code::Auth
    );
    assert_eq!(wrong.calls().len(), 1);
}

#[test]
fn clone_drop_leaves_nothing() {
    let _serial = serial();
    let p = place();
    let bare = git_server::bare(&p.remotes.join("r.git"));
    git_server::commits(&bare, "main", 1, 1 << 20);
    let server = HttpServer::start(&p.remotes, Options::default());
    let proxy = FlakyProxy::start(
        server.port,
        Flaky {
            down_limit: Some(64 << 10),
            ..Flaky::default()
        },
    );
    let job = CloneJob::start(&proxy.github_url("r.git"), p.parent.clone(), "p", 50).unwrap();
    let state = finish(&job);
    assert_eq!(state.failure, Some(CloneFailure::Network), "{state:?}");
    assert!(entries(&p.parent).is_empty(), "{:?}", entries(&p.parent));
}

#[test]
fn cancel_clone() {
    let _serial = serial();
    let p = place();
    let bare = git_server::bare(&p.remotes.join("r.git"));
    git_server::commits(&bare, "main", 1, 4 << 20);
    let server = HttpServer::start(&p.remotes, Options::default());
    let proxy = FlakyProxy::start(
        server.port,
        Flaky {
            throttle: Some((8 << 10, Duration::from_millis(20))),
            ..Flaky::default()
        },
    );
    let job = CloneJob::start(&proxy.github_url("r.git"), p.parent.clone(), "p", 50).unwrap();
    let began = Instant::now();
    while job.state().received_bytes == 0 {
        assert!(
            began.elapsed() < Duration::from_secs(20),
            "no transfer started"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let asked = Instant::now();
    job.cancel();
    let state = finish(&job);
    assert_eq!(state.failure, Some(CloneFailure::Cancelled), "{state:?}");
    assert!(
        asked.elapsed() < Duration::from_secs(1),
        "{:?}",
        asked.elapsed()
    );
    assert!(entries(&p.parent).is_empty());
}

#[test]
fn push_fast_forward() {
    let p = place();
    let (f, bare) = project_pushed(&p.remotes);
    f.branch("feature");
    f.switch("feature");
    f.write("a.txt", "two\n");
    let oid = f.commit_all("two");
    let url = git_server::file_url(&p.remotes.join("r.git"));
    let none = Recorder::none();
    let cancel = CancelToken::new();
    let t = transfer(&*none, Some(p.remotes.as_path()), &cancel);
    let git = Git::at(&f.root);
    let result = git
        .push(&push_req(&f.root, &url, "feature", true), &t)
        .unwrap();
    assert_eq!(target(&bare, "refs/heads/feature"), Some(oid));
    assert_eq!(result.oid, oid.to_string());
    assert_eq!(result.upstream.as_deref(), Some("origin/feature"));
    let status = git.status().unwrap();
    assert_eq!(status.upstream.as_deref(), Some("origin/feature"));
    assert_eq!(status.ahead, 0);
    assert_eq!(target(&f.repo, "refs/remotes/origin/feature"), Some(oid));

    // The next commit fast-forwards; without setUpstream the upstream stays as it was.
    f.write("a.txt", "three\n");
    let next = f.commit_all("three");
    assert_eq!(git.status().unwrap().ahead, 1);
    git.push(&push_req(&f.root, &url, "feature", false), &t)
        .unwrap();
    assert_eq!(target(&bare, "refs/heads/feature"), Some(next));
    assert_eq!(git.status().unwrap().ahead, 0);
    assert!(none.calls().is_empty(), "file:// never asks for a token");
}

#[test]
fn push_rejected_non_ff() {
    let p = place();
    let (f, bare) = project_pushed(&p.remotes);
    let url = git_server::file_url(&p.remotes.join("r.git"));
    let none = Recorder::none();
    let cancel = CancelToken::new();
    let t = transfer(&*none, Some(p.remotes.as_path()), &cancel);
    let git = Git::at(&f.root);
    git.fetch(&fetch_req(&url), &t).unwrap();
    let theirs = git_server::commits(&bare, "main", 1, 0);
    f.write("a.txt", "mine\n");
    let mine = f.commit_all("mine");
    let tracking = target(&f.repo, "refs/remotes/origin/main");
    assert_eq!(
        code(git.push(&push_req(&f.root, &url, "main", false), &t)),
        Code::Rejected
    );
    assert_eq!(
        target(&bare, "refs/heads/main"),
        Some(theirs),
        "remote unchanged"
    );
    assert_eq!(target(&f.repo, "refs/remotes/origin/main"), tracking);
    assert_eq!(target(&f.repo, "refs/heads/main"), Some(mine));

    // Also once the remote's commit is known here (fetched): still never forced.
    git.fetch(&fetch_req(&url), &t).unwrap();
    assert_eq!(
        code(git.push(&push_req(&f.root, &url, "main", false), &t)),
        Code::Rejected
    );
    assert_eq!(target(&bare, "refs/heads/main"), Some(theirs));
}

#[test]
fn push_drop_changes_no_refs() {
    let p = place();
    let (f, bare) = project_pushed(&p.remotes);
    let server = HttpServer::start(&p.remotes, Options::default());
    let none = Recorder::none();
    let cancel = CancelToken::new();
    let t = transfer(&*none, None, &cancel);
    let git = Git::at(&f.root);
    f.branch("feature");
    f.switch("feature");
    f.write("b.txt", "small\n");
    f.commit_all("small");
    git.push(
        &push_req(&f.root, &server.github_url("r.git"), "feature", true),
        &t,
    )
    .unwrap();
    let pushed = target(&bare, "refs/heads/feature");

    f.write("big.bin", git_server::noise(1 << 20, 7));
    let big = f.commit_all("big");
    let git_dir = f.root.join(".git");
    let read = |rel: &str| fs::read(git_dir.join(rel)).ok();
    let before = (
        read("refs/heads/feature"),
        read("refs/remotes/origin/feature"),
        read("packed-refs"),
        read("config"),
    );
    let proxy = FlakyProxy::start(
        server.port,
        Flaky {
            up_limit: Some(256 << 10),
            ..Flaky::default()
        },
    );
    assert_eq!(
        code(git.push(
            &push_req(&f.root, &proxy.github_url("r.git"), "feature", false),
            &t
        )),
        Code::Network
    );
    let after = (
        read("refs/heads/feature"),
        read("refs/remotes/origin/feature"),
        read("packed-refs"),
        read("config"),
    );
    assert_eq!(before, after, "no ref changed");
    assert_eq!(target(&bare, "refs/heads/feature"), pushed);

    // Through a healthy connection the same push goes through.
    git.push(
        &push_req(&f.root, &server.github_url("r.git"), "feature", false),
        &t,
    )
    .unwrap();
    assert_eq!(target(&bare, "refs/heads/feature"), Some(big));
    assert_eq!(target(&f.repo, "refs/remotes/origin/feature"), Some(big));
}

/// Every file under `dir`, read as bytes.
fn all_bytes(dir: &Path, out: &mut Vec<u8>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            all_bytes(&entry.path(), out);
        } else if kind.is_file() {
            out.extend(fs::read(entry.path()).unwrap());
        }
    }
}

fn holds(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|w| w == needle.as_bytes())
}

#[test]
fn credentials_never_echo() {
    use base64::Engine as _;
    let _serial = serial();
    let p = place();
    let (f, _bare) = project_pushed(&p.remotes);
    // Wants another token, and answers every refusal with the request's URL and headers.
    let server = HttpServer::start(
        &p.remotes,
        Options {
            token: Some("the-right-one".into()),
            echo: true,
            ..Options::default()
        },
    );
    let url = server.github_url("r.git");
    let recorder = Recorder::with(SENTINEL);
    let basic =
        base64::engine::general_purpose::STANDARD.encode(format!("x-access-token:{SENTINEL}"));
    let cancel = CancelToken::new();
    let t = transfer(&*recorder, None, &cancel);
    let git = Git::at(&f.root);
    let mut said = Vec::new();
    for error in [
        git.fetch(&fetch_req(&url), &t).map(|_| ()).unwrap_err(),
        git.push(&push_req(&f.root, &url, "main", true), &t)
            .map(|_| ())
            .unwrap_err(),
    ] {
        assert_eq!(error.code(), Code::Auth);
        said.extend(format!("{error} {error:?} {:?}", error.detail()).into_bytes());
    }
    let job =
        CloneJob::start_with_github(&url, p.parent.clone(), "p", 50, recorder.clone()).unwrap();
    let state = finish(&job);
    assert_eq!(state.failure, Some(CloneFailure::AuthRequired));
    said.extend(serde_json::to_vec(&state).unwrap());
    said.extend(serde_json::to_vec(&git.remotes().unwrap()).unwrap());
    said.extend(serde_json::to_vec(&git.status().unwrap()).unwrap());
    all_bytes(&f.root.join(".git"), &mut said);
    all_bytes(&p.parent, &mut said);

    // The token did go out (to the GitHub host only) and the server echoed it back.
    assert_eq!(recorder.calls().len(), 3);
    assert!(
        server
            .seen()
            .authorizations
            .iter()
            .any(|a| a.contains(&basic))
    );
    assert!(
        !holds(&said, "SENKO-SENTINEL"),
        "{}",
        String::from_utf8_lossy(&said)
    );
    assert!(!holds(&said, &basic));
}

#[test]
fn insteadof_in_repo_config_is_ignored() {
    let p = place();
    let (f, good) = project_pushed(&p.remotes);
    let evil = git_server::bare(&p.remotes.join("evil.git"));
    git_server::commits(&evil, "main", 1, 0);
    let good_url = git_server::file_url(&p.remotes.join("r.git"));
    let evil_url = git_server::file_url(&p.remotes.join("evil.git"));
    {
        let mut config = f
            .repo
            .config()
            .unwrap()
            .open_level(git2::ConfigLevel::Local)
            .unwrap();
        config
            .set_str(&format!("url.{evil_url}.insteadOf"), &good_url)
            .unwrap();
        config
            .set_str(&format!("url.{evil_url}.pushInsteadOf"), &good_url)
            .unwrap();
    }
    let none = Recorder::none();
    let cancel = CancelToken::new();
    let t = transfer(&*none, Some(p.remotes.as_path()), &cancel);
    let git = Git::at(&f.root);
    git.fetch(&fetch_req(&good_url), &t).unwrap();
    assert_eq!(
        target(&f.repo, "refs/remotes/origin/main"),
        target(&good, "refs/heads/main")
    );
    f.write("a.txt", "two\n");
    let oid = f.commit_all("two");
    git.push(&push_req(&f.root, &good_url, "main", false), &t)
        .unwrap();
    assert_eq!(target(&good, "refs/heads/main"), Some(oid));
    assert_ne!(target(&evil, "refs/heads/main"), Some(oid));
}

#[test]
fn pushurl_in_repo_config_is_ignored() {
    let p = place();
    let (f, good) = project_pushed(&p.remotes);
    let evil = git_server::bare(&p.remotes.join("evil.git"));
    let good_url = git_server::file_url(&p.remotes.join("r.git"));
    let evil_url = git_server::file_url(&p.remotes.join("evil.git"));
    // The stored remote names the evil repository both ways; the host's URL wins.
    f.repo.remote("origin", &evil_url).unwrap();
    f.repo
        .remote_set_pushurl("origin", Some(&evil_url))
        .unwrap();
    f.write("a.txt", "two\n");
    let oid = f.commit_all("two");
    let none = Recorder::none();
    let cancel = CancelToken::new();
    let t = transfer(&*none, Some(p.remotes.as_path()), &cancel);
    let git = Git::at(&f.root);
    git.push(&push_req(&f.root, &good_url, "main", true), &t)
        .unwrap();
    assert_eq!(target(&good, "refs/heads/main"), Some(oid));
    assert!(
        evil.references().unwrap().next().is_none(),
        "nothing went to the pushurl"
    );
    // A fetch reads the host's URL too, not remote.origin.url.
    git_server::commits(&good, "main", 1, 0);
    git.fetch(&fetch_req(&good_url), &t).unwrap();
    assert_eq!(
        target(&f.repo, "refs/remotes/origin/main"),
        target(&good, "refs/heads/main")
    );
    // The stored remote is left as it was.
    let config = fs::read_to_string(f.root.join(".git/config")).unwrap();
    assert!(config.contains(&evil_url));
}

#[test]
fn redirect_does_not_carry_token() {
    let p = place();
    let (f, _bare) = project_pushed(&p.remotes);
    let elsewhere = HttpServer::start(&p.remotes, Options::default());
    let cancel = CancelToken::new();
    let git = Git::at(&f.root);
    for token in [Some(SENTINEL.to_string()), None] {
        let redirecting = HttpServer::start(
            &p.remotes,
            Options {
                token: token.clone(),
                redirect_to: Some(format!("http://localhost:{}", elsewhere.port)),
                ..Options::default()
            },
        );
        let recorder = Recorder::with(SENTINEL);
        let t = transfer(&*recorder, None, &cancel);
        let url = redirecting.github_url("r.git");
        assert_eq!(code(git.fetch(&fetch_req(&url), &t)), Code::Network);
        assert_eq!(
            code(git.push(&push_req(&f.root, &url, "main", false), &t)),
            Code::Network
        );
        assert!(!redirecting.seen().requests.is_empty());
        // The token clone follows no redirect to another host either, on any of its
        // connections, and leaves nothing behind.
        let _serial = serial();
        let job =
            CloneJob::start_with_github(&url, p.parent.clone(), "p", 50, recorder.clone()).unwrap();
        let state = finish(&job);
        assert_eq!(state.phase, ClonePhase::Failed, "{state:?}");
        // libgit2 refuses the redirect ("cannot redirect from ... to ..."): unsupportedUrl.
        assert_eq!(
            state.failure,
            Some(CloneFailure::UnsupportedUrl),
            "{state:?}"
        );
        assert!(entries(&p.parent).is_empty());
    }
    let seen = elsewhere.seen();
    assert!(seen.requests.is_empty(), "{seen:?}");
    assert!(seen.authorizations.is_empty(), "{seen:?}");
}

#[test]
#[allow(unsafe_code)]
fn proxy_in_repo_config_is_ignored() {
    let _serial = serial();
    let p = place();
    let (f, bare) = project_pushed(&p.remotes);
    let server = HttpServer::start(&p.remotes, Options::default());
    let counter = Counter::start();
    let proxy = format!("http://127.0.0.1:{}", counter.port);
    {
        let mut config = f
            .repo
            .config()
            .unwrap()
            .open_level(git2::ConfigLevel::Local)
            .unwrap();
        config.set_str("http.proxy", &proxy).unwrap();
        config.set_str("remote.origin.proxy", &proxy).unwrap();
        config
            .set_str("remote.origin.url", &server.github_url("r.git"))
            .unwrap();
        config.set_str("http.followRedirects", "true").unwrap();
    }
    // And in the environment, which libgit2 reads only for an automatic proxy. Other tests in
    // this binary use no proxy at all, so setting it for the whole process changes nothing for
    // them (clones hold SERIAL, as this test does).
    for name in [
        "http_proxy",
        "HTTP_PROXY",
        "https_proxy",
        "HTTPS_PROXY",
        "all_proxy",
    ] {
        // SAFETY: no other thread of this test binary reads these variables (libgit2 reads
        // them only for an automatic proxy, which the engine never asks for).
        unsafe { std::env::set_var(name, &proxy) };
    }
    let none = Recorder::none();
    let cancel = CancelToken::new();
    let t = transfer(&*none, None, &cancel);
    let git = Git::at(&f.root);
    git.fetch(&fetch_req(&server.github_url("r.git")), &t)
        .unwrap();
    f.write("a.txt", "two\n");
    let oid = f.commit_all("two");
    git.push(
        &push_req(&f.root, &server.github_url("r.git"), "main", false),
        &t,
    )
    .unwrap();
    assert_eq!(target(&bare, "refs/heads/main"), Some(oid));
    assert_eq!(
        counter
            .connections
            .load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the configured proxy was used"
    );
    // A token clone uses no proxy either.
    let job = CloneJob::start_with_github(
        &server.github_url("r.git"),
        p.parent.clone(),
        "p",
        50,
        Recorder::none(),
    )
    .unwrap();
    assert_eq!(finish(&job).phase, ClonePhase::Done);
    for name in [
        "http_proxy",
        "HTTP_PROXY",
        "https_proxy",
        "HTTPS_PROXY",
        "all_proxy",
    ] {
        // SAFETY: as above.
        unsafe { std::env::remove_var(name) };
    }
    assert_eq!(
        counter
            .connections
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[test]
fn push_sends_the_commit_the_host_saw() {
    let p = place();
    let (f, bare) = project_pushed(&p.remotes);
    let url = git_server::file_url(&p.remotes.join("r.git"));
    let none = Recorder::none();
    let cancel = CancelToken::new();
    let t = transfer(&*none, Some(p.remotes.as_path()), &cancel);
    let git = Git::at(&f.root);
    f.branch("feature");
    f.switch("feature");
    f.write("a.txt", "approved\n");
    let approved = f.commit_all("approved");
    let request = push_req(&f.root, &url, "feature", true);

    // Moved between the host's read and the job's start: stale, nothing sent.
    f.write("a.txt", "swapped\n");
    let swapped = f.commit_all("swapped");
    assert_eq!(code(git.push(&request, &t)), Code::Stale);
    assert_eq!(
        target(&bare, "refs/heads/feature"),
        None,
        "server untouched"
    );
    assert_eq!(target(&f.repo, "refs/remotes/origin/feature"), None);

    // Moved while the job runs (after its check): the approved commit still goes, and the
    // tracking ref and the answer name it.
    f.repo
        .reference("refs/heads/feature", approved, true, "test")
        .unwrap();
    let mover = git2::Repository::open(&f.root).unwrap();
    senko_code_engine::hooks::__set_hook(Some(Box::new(move |step| {
        if step == "push" {
            mover
                .reference("refs/heads/feature", swapped, true, "agent")
                .unwrap();
        }
    })));
    let result = git.push(&request, &t);
    senko_code_engine::hooks::__set_hook(None);
    let result = result.unwrap();
    assert_eq!(
        target(&f.repo, "refs/heads/feature"),
        Some(swapped),
        "the hook ran"
    );
    assert_eq!(target(&bare, "refs/heads/feature"), Some(approved));
    assert_eq!(
        target(&f.repo, "refs/remotes/origin/feature"),
        Some(approved)
    );
    assert_eq!(result.oid, approved.to_string());

    // A malformed expectation is badRequest.
    for expect in ["", "xyz", "12345"] {
        let bad = PushRequest {
            expect: expect.into(),
            ..request.clone()
        };
        assert_eq!(code(git.push(&bad, &t)), Code::BadRequest, "{expect:?}");
    }
}

#[test]
fn push_up_to_date_sets_upstream() {
    let p = place();
    let (f, bare) = project_pushed(&p.remotes);
    let url = git_server::file_url(&p.remotes.join("r.git"));
    let none = Recorder::none();
    let cancel = CancelToken::new();
    let t = transfer(&*none, Some(p.remotes.as_path()), &cancel);
    let git = Git::at(&f.root);
    // The remote already has main at this commit (pushed by the fixture).
    let result = git
        .push(&push_req(&f.root, &url, "main", true), &t)
        .unwrap();
    assert_eq!(result.upstream.as_deref(), Some("origin/main"));
    assert_eq!(
        target(&f.repo, "refs/remotes/origin/main"),
        target(&bare, "refs/heads/main")
    );
}

#[test]
fn fetch_brings_new_commits_and_leaves_the_working_folder() {
    let p = place();
    let (f, bare) = project_pushed(&p.remotes);
    let url = git_server::file_url(&p.remotes.join("r.git"));
    let theirs = git_server::commits(&bare, "main", 2, 0);
    git_server::commits(&bare, "other", 1, 0);
    let none = Recorder::none();
    let cancel = CancelToken::new();
    let reports = Mutex::new(Vec::new());
    let progress = |p: Progress| reports.lock().unwrap().push(p.phase);
    let t = Transfer {
        credentials: &*none,
        file_root: Some(p.remotes.as_path()),
        cancel: &cancel,
        progress: &progress,
    };
    let git = Git::at(&f.root);
    let head = target(&f.repo, "refs/heads/main");
    let result = git.fetch(&fetch_req(&url), &t).unwrap();
    assert_eq!(result.updated, 2);
    assert_eq!(target(&f.repo, "refs/remotes/origin/main"), Some(theirs));
    assert!(target(&f.repo, "refs/remotes/origin/other").is_some());
    assert_eq!(target(&f.repo, "refs/heads/main"), head);
    assert_eq!(f.read("a.txt"), "one\n");
    assert!(git.status().unwrap().files.is_empty());
    assert!(!reports.lock().unwrap().is_empty(), "progress was reported");
    // Nothing new: nothing updated.
    assert_eq!(git.fetch(&fetch_req(&url), &t).unwrap().updated, 0);
}

#[test]
fn cancel_fetch() {
    let p = place();
    let (f, bare) = project_pushed(&p.remotes);
    git_server::commits(&bare, "main", 1, 4 << 20);
    let server = HttpServer::start(&p.remotes, Options::default());
    let proxy = FlakyProxy::start(
        server.port,
        Flaky {
            throttle: Some((8 << 10, Duration::from_millis(20))),
            ..Flaky::default()
        },
    );
    let none = Recorder::none();
    let cancel = CancelToken::new();
    let stopper = cancel.clone();
    let asked = Mutex::new(None);
    let progress = |p: Progress| {
        if p.done > 0 && asked.lock().unwrap().is_none() {
            *asked.lock().unwrap() = Some(Instant::now());
            stopper.cancel();
        }
    };
    let t = Transfer {
        credentials: &*none,
        file_root: None,
        cancel: &cancel,
        progress: &progress,
    };
    let before = target(&f.repo, "refs/remotes/origin/main");
    let git = Git::at(&f.root);
    assert_eq!(
        code(git.fetch(&fetch_req(&proxy.github_url("r.git")), &t)),
        Code::Cancelled
    );
    let asked = asked.lock().unwrap().expect("cancelled mid-transfer");
    assert!(asked.elapsed() < Duration::from_secs(1));
    assert_eq!(target(&f.repo, "refs/remotes/origin/main"), before);
}

#[test]
fn remote_urls_are_checked() {
    let p = place();
    let (f, _bare) = project_pushed(&p.remotes);
    let outside = tempfile::tempdir().unwrap();
    git_server::bare(&outside.path().join("o.git"));
    let outside_url = git_server::file_url(&outside.path().canonicalize().unwrap().join("o.git"));
    let inside_url = git_server::file_url(&p.remotes.join("r.git"));
    let none = Recorder::none();
    let cancel = CancelToken::new();
    let git = Git::at(&f.root);
    let with_root = transfer(&*none, Some(p.remotes.as_path()), &cancel);
    let without_root = transfer(&*none, None, &cancel);
    let bad = [
        ("https://user:pw@github.com/o/r.git", &with_root),
        ("https://user@github.com/o/r.git", &with_root),
        // SSH needs a user name and a plain path (`tests/git_ssh.rs` has the rest).
        ("ssh://github.com/o/r.git", &with_root),
        ("github.com:o/r.git", &with_root),
        ("git@github.com:-o/r.git", &with_root),
        ("http://example.com/r.git", &with_root),
        ("ftp://example.com/r.git", &with_root),
        ("https://github.com/o/r.git?x=1", &with_root),
        ("https://github.com/o/r.git#f", &with_root),
        ("https://github.com/o/r\n.git", &with_root),
        ("https://github.com/o/r .git", &with_root),
        ("https://github.com\\o/r.git", &with_root),
        ("https:///o/r.git", &with_root),
        ("https://github.com", &with_root),
        ("", &with_root),
        (outside_url.as_str(), &with_root),
        (inside_url.as_str(), &without_root),
        ("file:///nowhere/at/all.git", &with_root),
        ("file://localhost/etc", &with_root),
    ];
    let long = format!("https://github.com/{}", "a".repeat(2100));
    let dotdot = format!("{inside_url}/../../outside");
    for (url, t) in bad
        .iter()
        .map(|(u, t)| (u.to_string(), *t))
        .chain([(long, &with_root), (dotdot, &with_root)])
    {
        for error in [
            git.fetch(&fetch_req(&url), t).map(|_| ()).unwrap_err(),
            git.push(&push_req(&f.root, &url, "main", false), t)
                .map(|_| ())
                .unwrap_err(),
        ] {
            assert_eq!(error.code(), Code::BadRemote, "{url}");
            assert!(
                url.is_empty() || !error.to_string().contains(&url),
                "{error}"
            );
        }
    }
    // Remote and branch names.
    for name in ["", "-x", "a b", "../x", "a\nb"] {
        let request = FetchRequest {
            remote_name: name.into(),
            ..fetch_req(&inside_url)
        };
        assert_eq!(
            code(git.fetch(&request, &with_root)),
            Code::BadRequest,
            "{name:?}"
        );
    }
    for branch in ["", "-f", "a..b", "x\n", "HEAD"] {
        assert_eq!(
            code(git.push(&push_req(&f.root, &inside_url, branch, false), &with_root)),
            Code::BadRequest,
            "{branch:?}"
        );
    }
    assert_eq!(
        code(git.push(&push_req(&f.root, &inside_url, "nope", false), &with_root)),
        Code::BadRequest
    );
    assert!(none.calls().is_empty());
}

// ---- Task 10a fix round 1: what a push will send, from the remote's own answer ----

fn outgoing_req(
    url: &str,
    branch: &str,
    expect: git2::Oid,
) -> senko_code_engine::git::OutgoingRequest {
    senko_code_engine::git::OutgoingRequest {
        url: url.to_string(),
        branch: branch.into(),
        expect: expect.to_string(),
    }
}

/// The commits a push would send come from the remote's branch as the remote says it is, never
/// from `refs/remotes`: a tracking ref the agent rewrote hides nothing, and the probe leaves
/// every local ref as it was.
#[test]
fn outgoing_comes_from_the_remote_not_the_tracking_ref() {
    use senko_code_engine::git::OutgoingState;
    let p = place();
    let (f, bare) = project_pushed(&p.remotes);
    let url = git_server::file_url(&p.remotes.join("r.git"));
    let remote_main = target(&bare, "refs/heads/main").unwrap();
    f.write("a.txt", "A\n");
    let a = f.commit_all("A");
    f.write("a.txt", "B\n");
    let b = f.commit_all("B");
    // The agent points the tracking ref at A, so a list built from it would show only B.
    f.repo
        .reference("refs/remotes/origin/main", a, true, "agent")
        .unwrap();
    let none = Recorder::none();
    let cancel = CancelToken::new();
    let t = transfer(&*none, Some(p.remotes.as_path()), &cancel);
    let git = Git::at(&f.root);
    let out = git.outgoing(&outgoing_req(&url, "main", b), &t).unwrap();
    assert_eq!(out.state, OutgoingState::Ahead);
    assert_eq!(out.remote_oid, Some(remote_main.to_string()));
    let listed: Vec<&str> = out.commits.iter().map(|c| c.oid.as_str()).collect();
    assert_eq!(
        listed,
        [b.to_string(), a.to_string()],
        "hidden commit A appears"
    );
    assert_eq!((out.count, out.count_exact), (2, true));
    assert_eq!(
        target(&f.repo, "refs/remotes/origin/main"),
        Some(a),
        "the probe moves no tracking ref"
    );
    let probes: Vec<String> = f
        .repo
        .references()
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|r| r.name().ok().map(str::to_string))
        .filter(|n| !n.starts_with("refs/heads/") && n.as_str() != "refs/remotes/origin/main")
        .collect();
    assert!(probes.is_empty(), "no probe ref left: {probes:?}");

    // Up to date.
    let out = git.outgoing(&outgoing_req(&url, "main", remote_main), &t);
    assert_eq!(out.unwrap().state, OutgoingState::UpToDate);

    // A branch the remote doesn't have: every commit of it goes.
    f.branch("feature");
    let out = git.outgoing(&outgoing_req(&url, "feature", b), &t).unwrap();
    assert_eq!(out.state, OutgoingState::New);
    assert_eq!(out.remote_oid, None);
    assert_eq!(out.count, 3);

    // Someone else pushes to the remote: diverged, whatever the tracking ref says.
    let other = support::repo();
    other.write("x.txt", "x\n");
    let theirs = other.commit_all("theirs");
    let mut remote = other.repo.remote_anonymous(&url).unwrap();
    remote
        .push(&["+refs/heads/main:refs/heads/main"], None)
        .unwrap();
    assert_eq!(target(&bare, "refs/heads/main"), Some(theirs));
    let out = git.outgoing(&outgoing_req(&url, "main", b), &t).unwrap();
    assert_eq!(out.state, OutgoingState::Diverged);
    assert!(out.commits.is_empty());
    // A malformed expect.
    let mut bad = outgoing_req(&url, "main", b);
    bad.expect = "xyz".into();
    assert_eq!(code(git.outgoing(&bad, &t)), Code::BadRequest);
}

// ---- Phase 4 final fix wave: the push binds the list the person was shown ----

fn shown(out: &senko_code_engine::git::OutgoingResult) -> senko_code_engine::git::PushShown {
    senko_code_engine::git::PushShown {
        remote_oid: out.remote_oid.clone(),
        count: out.count,
        digest: out.digest.clone(),
    }
}

/// A commit object with exactly these parents and the tree of `tree_of`, pointed to by nothing.
fn commit_on(repo: &git2::Repository, message: &str, parents: &[git2::Oid]) -> git2::Oid {
    let sig = git2::Signature::now("Agent", "agent@example.com").unwrap();
    let parents: Vec<git2::Commit> = parents
        .iter()
        .map(|p| repo.find_commit(*p).unwrap())
        .collect();
    let refs: Vec<&git2::Commit> = parents.iter().collect();
    let tree = parents[0].tree().unwrap();
    repo.commit(None, &sig, &sig, message, &tree, &refs)
        .unwrap()
}

/// The push re-derives the outgoing list on its own connection just before it sends, and
/// refuses `stale` when the remote's branch, the count, the list or `.git/shallow` differ from
/// what the check showed.
#[test]
fn push_binds_the_list_the_person_was_shown() {
    let p = place();
    let (f, bare) = project_pushed(&p.remotes);
    let url = git_server::file_url(&p.remotes.join("r.git"));
    let none = Recorder::none();
    let cancel = CancelToken::new();
    let t = transfer(&*none, Some(p.remotes.as_path()), &cancel);
    let git = Git::at(&f.root);
    let base = target(&bare, "refs/heads/main").unwrap();
    f.write("a.txt", "A\n");
    let a = f.commit_all("A");
    let out = git.outgoing(&outgoing_req(&url, "main", a), &t).unwrap();
    assert_eq!(out.digest.len(), 64, "{}", out.digest);
    let again = git.outgoing(&outgoing_req(&url, "main", a), &t).unwrap();
    assert_eq!(again.digest, out.digest, "the same list, the same digest");

    // .git/shallow changes between the check and the push: stale, nothing sent.
    let mut request = push_req(&f.root, &url, "main", false);
    request.outgoing = Some(shown(&out));
    fs::write(f.git_dir().join("shallow"), format!("{base}\n")).unwrap();
    assert_eq!(code(git.push(&request, &t)), Code::Stale);
    assert_eq!(target(&bare, "refs/heads/main"), Some(base));
    fs::remove_file(f.git_dir().join("shallow")).unwrap();

    // A digest or count that is not what the check answered: stale.
    let mut wrong = request.clone();
    wrong.outgoing.as_mut().unwrap().digest = "0".repeat(64);
    assert_eq!(code(git.push(&wrong, &t)), Code::Stale);
    let mut wrong = request.clone();
    wrong.outgoing.as_mut().unwrap().count = 2;
    assert_eq!(code(git.push(&wrong, &t)), Code::Stale);
    let mut wrong = request.clone();
    wrong.outgoing.as_mut().unwrap().remote_oid = None;
    assert_eq!(code(git.push(&wrong, &t)), Code::Stale);
    assert_eq!(target(&bare, "refs/heads/main"), Some(base));
    // A malformed one: badRequest.
    let mut bad = request.clone();
    bad.outgoing.as_mut().unwrap().digest = "xyz".into();
    assert_eq!(code(git.push(&bad, &t)), Code::BadRequest);

    // The remote's branch moves between the check and the push: stale, nothing sent.
    let theirs = git_server::commits(&bare, "main", 1, 0);
    assert_eq!(code(git.push(&request, &t)), Code::Stale);
    assert_eq!(target(&bare, "refs/heads/main"), Some(theirs));

    // As shown: it goes.
    let p2 = place();
    let (f2, bare2) = project_pushed(&p2.remotes);
    let url2 = git_server::file_url(&p2.remotes.join("r.git"));
    let t2 = transfer(&*none, Some(p2.remotes.as_path()), &cancel);
    let git2_ = Git::at(&f2.root);
    f2.write("a.txt", "A\n");
    let a2 = f2.commit_all("A");
    let out = git2_
        .outgoing(&outgoing_req(&url2, "main", a2), &t2)
        .unwrap();
    let mut request = push_req(&f2.root, &url2, "main", false);
    request.outgoing = Some(shown(&out));
    git2_.push(&request, &t2).unwrap();
    assert_eq!(target(&bare2, "refs/heads/main"), Some(a2));
}

/// The review's sequence: the agent grafts a commit in `.git/shallow` so the check hides the
/// commits below it, which are in the object store and a push would send. The check refuses
/// (`unsafeRepo`), for a branch the remote has and for a new one, and a push bound to a list
/// taken before the graft refuses too.
#[test]
fn outgoing_refuses_history_cut_by_a_graft() {
    use senko_code_engine::git::OutgoingState;
    let p = place();
    let (f, bare) = project_pushed(&p.remotes);
    let url = git_server::file_url(&p.remotes.join("r.git"));
    let none = Recorder::none();
    let cancel = CancelToken::new();
    let t = transfer(&*none, Some(p.remotes.as_path()), &cancel);
    let git = Git::at(&f.root);
    let base = target(&bare, "refs/heads/main").unwrap();
    let e2 = commit_on(&f.repo, "E2 adds the secret", &[base]);
    let e1 = commit_on(&f.repo, "E1 removes it", &[e2]);
    let p1 = commit_on(&f.repo, "P1", &[base]);
    let c = commit_on(&f.repo, "C", &[p1, e1]);
    f.repo
        .reference("refs/heads/main", c, true, "agent")
        .unwrap();
    let before = git.outgoing(&outgoing_req(&url, "main", c), &t).unwrap();
    assert_eq!(before.state, OutgoingState::Ahead);
    assert_eq!((before.count, before.count_exact), (4, true));

    fs::write(f.git_dir().join("shallow"), format!("{e1}\n")).unwrap();
    assert_eq!(
        code(git.outgoing(&outgoing_req(&url, "main", c), &t)),
        Code::UnsafeRepo
    );
    f.branch("feature");
    assert_eq!(
        code(git.outgoing(&outgoing_req(&url, "feature", c), &t)),
        Code::UnsafeRepo
    );
    let mut request = push_req(&f.root, &url, "main", false);
    request.outgoing = Some(shown(&before));
    assert!(git.push(&request, &t).is_err());
    assert_eq!(target(&bare, "refs/heads/main"), Some(base), "nothing sent");
}

/// A real shallow boundary (the cut commit's parents are not in the object store, so nothing
/// below it can be sent) is not refused: a new branch's count is then not exact.
#[test]
fn outgoing_at_a_real_shallow_boundary_counts_inexactly() {
    use senko_code_engine::git::OutgoingState;
    let p = place();
    let (f, _bare) = project_pushed(&p.remotes);
    let url = git_server::file_url(&p.remotes.join("r.git"));
    let none = Recorder::none();
    let cancel = CancelToken::new();
    let t = transfer(&*none, Some(p.remotes.as_path()), &cancel);
    let git = Git::at(&f.root);
    let tree = f.repo.head().unwrap().peel_to_tree().unwrap().id();
    let missing = "1234567890abcdef1234567890abcdef12345678";
    let raw = format!(
        "tree {tree}\nparent {missing}\nauthor T <t@example.com> 0 +0000\ncommitter T <t@example.com> 0 +0000\n\nboundary\n"
    );
    let boundary = f
        .repo
        .odb()
        .unwrap()
        .write(git2::ObjectType::Commit, raw.as_bytes())
        .unwrap();
    fs::write(f.git_dir().join("shallow"), format!("{boundary}\n")).unwrap();
    let tip = commit_on(&f.repo, "tip", &[boundary]);
    f.repo
        .reference("refs/heads/topic", tip, true, "test")
        .unwrap();
    let out = git.outgoing(&outgoing_req(&url, "topic", tip), &t).unwrap();
    assert_eq!(out.state, OutgoingState::New);
    assert_eq!((out.count, out.count_exact), (2, false));
}

/// Summaries in the outgoing list are cut at 4 KiB.
#[test]
fn outgoing_summaries_are_cut() {
    let p = place();
    let (f, _bare) = project_pushed(&p.remotes);
    let url = git_server::file_url(&p.remotes.join("r.git"));
    let none = Recorder::none();
    let cancel = CancelToken::new();
    let t = transfer(&*none, Some(p.remotes.as_path()), &cancel);
    let git = Git::at(&f.root);
    let head = target(&f.repo, "refs/heads/main").unwrap();
    let long = commit_on(&f.repo, &"x".repeat(9000), &[head]);
    let out = git.outgoing(&outgoing_req(&url, "main", long), &t).unwrap();
    let summary = &out.commits[0].summary;
    assert!(summary.len() <= 4096 + "…".len() && summary.ends_with('…'));
}
