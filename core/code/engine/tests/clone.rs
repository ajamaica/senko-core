//! Anonymous clone. Sources are local bare repositories reached through `file://`, which only
//! `CloneJob::start_for_test` accepts. Every test holds `SERIAL`: the running-clone count is
//! global to the process and the limit test fills it.
use git2::{Repository, Signature, Time};
use senko_code_engine::clone::{
    self, CloneFailure, CloneJob, ClonePhase, CloneState, MAX_CLONE_BLOB_BYTES, MAX_CLONE_BYTES,
    MAX_CLONE_ENTRIES, MAX_CLONES, TestHook,
};
use senko_code_engine::workspace::{Code, Error, Workspace};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, mpsc},
    time::{Duration, Instant, SystemTime},
};
use tempfile::TempDir;

static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// Text that does not compress or delta against the other files.
fn noise(seed: u64, bytes: usize) -> String {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut out = String::with_capacity(bytes + 1);
    while out.len() < bytes {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.push_str(&format!("{x:016x}"));
        if out.len().is_multiple_of(64) {
            out.push('\n');
        }
    }
    out
}

/// A bare repository at `<dir>/src.git` with `commits` commits on `main` (HEAD), each adding one
/// file of `file_bytes`, plus `README` and `src/main.rs` from the first.
fn source(dir: &Path, commits: usize, file_bytes: usize) -> PathBuf {
    let path = dir.join("src.git");
    let repo = Repository::init_bare(&path).unwrap();
    let main_rs = repo.blob(b"fn main() {}\n").unwrap();
    let mut src = repo.treebuilder(None).unwrap();
    src.insert("main.rs", main_rs, 0o100644).unwrap();
    let src = src.write().unwrap();
    let readme = repo.blob(b"A test project\n").unwrap();
    let mut parent: Option<git2::Oid> = None;
    let mut tree: Option<git2::Oid> = None;
    for i in 0..commits {
        let prev = tree.map(|t| repo.find_tree(t).unwrap());
        let mut builder = repo.treebuilder(prev.as_ref()).unwrap();
        if i == 0 {
            builder.insert("README", readme, 0o100644).unwrap();
            builder.insert("src", src, 0o040000).unwrap();
        }
        let blob = repo
            .blob(noise(i as u64 + 1, file_bytes).as_bytes())
            .unwrap();
        builder
            .insert(format!("f{i:03}.txt"), blob, 0o100644)
            .unwrap();
        let t = builder.write().unwrap();
        tree = Some(t);
        let sig = Signature::new(
            "Test",
            "test@example.com",
            &Time::new(1_700_000_000 + i as i64, 0),
        )
        .unwrap();
        let parents: Vec<git2::Commit> = parent
            .iter()
            .map(|p| repo.find_commit(*p).unwrap())
            .collect();
        let parents: Vec<&git2::Commit> = parents.iter().collect();
        let c = repo
            .commit(
                Some("refs/heads/main"),
                &sig,
                &sig,
                &format!("commit {i}"),
                &repo.find_tree(t).unwrap(),
                &parents,
            )
            .unwrap();
        parent = Some(c);
    }
    repo.set_head("refs/heads/main").unwrap();
    path
}

fn url_of(path: &Path) -> String {
    format!("file://{}", path.display())
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn wait(job: &CloneJob) -> CloneState {
    let start = Instant::now();
    loop {
        let state = job.state();
        if matches!(state.phase, ClonePhase::Done | ClonePhase::Failed) {
            return state;
        }
        assert!(
            start.elapsed() < Duration::from_secs(120),
            "clone never finished: {state:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn wait_idle() {
    let start = Instant::now();
    while clone::running() != 0 {
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "clones still running"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn start(url: &str, parent: &Path, name: &str, depth: u32) -> Result<CloneJob, Error> {
    CloneJob::start_for_test(
        url,
        parent.to_path_buf(),
        name,
        depth,
        MAX_CLONE_BYTES,
        MAX_CLONE_ENTRIES,
        None,
    )
}

/// A hook that, once `objects` objects have arrived, reports it and blocks until released.
fn pause_at(objects: u32) -> (TestHook, mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (reached_tx, reached_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let mut fired = false;
    let hook: TestHook = Box::new(move |state: &CloneState| {
        if !fired && state.objects >= objects {
            fired = true;
            let _ = reached_tx.send(());
            let _ = go_rx.recv_timeout(Duration::from_secs(60));
        }
    });
    (hook, reached_rx, go_tx)
}

fn history(path: &Path) -> usize {
    let repo = Repository::open(path).unwrap();
    let mut walk = repo.revwalk().unwrap();
    walk.push_head().unwrap();
    walk.count()
}

/// Blocked: libgit2 1.9.7's local transport refuses any shallow fetch ("shallow fetch is not
/// supported by the local transport", transports/local.c), and the test constructor takes only
/// file:// sources, so this fails with `Network`. Depth is covered over HTTPS by
/// `clone_real_https_smoke`; the rest of this test by `clone_checks_out_full_history_over_file_url`.
#[test]
#[ignore = "libgit2's local (file://) transport refuses shallow fetches"]
fn clone_checks_out_shallow() {
    let _s = serial();
    let src = TempDir::new().unwrap();
    let parent = TempDir::new().unwrap();
    let trash = TempDir::new().unwrap();
    let url = url_of(&source(src.path(), 80, 256));
    let job = start(&url, parent.path(), "proj", 50).unwrap();
    let state = wait(&job);
    assert_eq!(state.phase, ClonePhase::Done, "{state:?}");
    let path = parent.path().canonicalize().unwrap().join("proj");
    assert_eq!(state.path.as_deref(), Some(path.to_str().unwrap()));
    assert_eq!(history(&path), 50);
    let ws = Workspace::open(path, trash.path().to_path_buf()).unwrap();
    let listed: Vec<String> = ws
        .list_dir("")
        .unwrap()
        .into_iter()
        .map(|e| e.path)
        .collect();
    assert!(listed.contains(&"README".to_string()), "{listed:?}");
    assert!(listed.contains(&"src".to_string()), "{listed:?}");
    assert_eq!(entries(parent.path()), ["proj"]);
}

#[test]
fn clone_checks_out_full_history_over_file_url() {
    let _s = serial();
    let src = TempDir::new().unwrap();
    let parent = TempDir::new().unwrap();
    let trash = TempDir::new().unwrap();
    let url = url_of(&source(src.path(), 80, 256));
    let job = start(&url, parent.path(), "proj", 0).unwrap();
    let state = wait(&job);
    assert_eq!(state.phase, ClonePhase::Done, "{state:?}");
    assert_eq!(state.failure, None);
    assert!(
        state.objects > 0 && state.objects == state.total_objects,
        "{state:?}"
    );
    assert!(state.received_bytes > 0);
    let path = parent.path().canonicalize().unwrap().join("proj");
    assert_eq!(state.path.as_deref(), Some(path.to_str().unwrap()));
    assert_eq!(history(&path), 80);
    // Only the default branch, tracked by a local branch of the same name.
    let repo = Repository::open(&path).unwrap();
    assert_eq!(repo.head().unwrap().name().ok(), Some("refs/heads/main"));
    let config = repo.config().unwrap();
    assert!(!config.get_bool("core.symlinks").unwrap());
    assert_eq!(config.get_string("branch.main.remote").unwrap(), "origin");
    assert_eq!(
        fs::read_to_string(path.join("src/main.rs")).unwrap(),
        "fn main() {}\n"
    );
    let ws = Workspace::open(path, trash.path().to_path_buf()).unwrap();
    let listed: Vec<String> = ws
        .list_dir("")
        .unwrap()
        .into_iter()
        .map(|e| e.path)
        .collect();
    assert!(listed.contains(&"README".to_string()), "{listed:?}");
    assert!(listed.contains(&"f079.txt".to_string()), "{listed:?}");
    assert_eq!(entries(parent.path()), ["proj"]);
    wait_idle();
}

#[test]
fn clone_failure_leaves_nothing() {
    let _s = serial();
    // The source disappears after 10 objects.
    let src = TempDir::new().unwrap();
    let parent = TempDir::new().unwrap();
    let repo = source(src.path(), 80, 4096);
    let url = url_of(&repo);
    let doomed = repo.clone();
    let mut fired = false;
    let hook: TestHook = Box::new(move |state: &CloneState| {
        if !fired && state.objects >= 10 {
            fired = true;
            fs::remove_dir_all(&doomed).unwrap();
        }
    });
    let job = CloneJob::start_for_test(
        &url,
        parent.path().to_path_buf(),
        "proj",
        0,
        MAX_CLONE_BYTES,
        MAX_CLONE_ENTRIES,
        Some(hook),
    )
    .unwrap();
    let state = wait(&job);
    assert_eq!(state.phase, ClonePhase::Failed, "{state:?}");
    assert!(
        matches!(
            state.failure,
            Some(CloneFailure::Network | CloneFailure::Io)
        ),
        "{state:?}"
    );
    assert_eq!(state.path, None);
    assert!(
        entries(parent.path()).is_empty(),
        "{:?}",
        entries(parent.path())
    );

    // Cancelled mid-receive.
    let parent = TempDir::new().unwrap();
    let url = url_of(&source(src.path(), 80, 4096));
    let (hook, reached, go) = pause_at(10);
    let job = CloneJob::start_for_test(
        &url,
        parent.path().to_path_buf(),
        "proj",
        0,
        MAX_CLONE_BYTES,
        MAX_CLONE_ENTRIES,
        Some(hook),
    )
    .unwrap();
    reached.recv_timeout(Duration::from_secs(60)).unwrap();
    assert_eq!(job.state().phase, ClonePhase::Receiving);
    job.cancel();
    go.send(()).unwrap();
    let state = wait(&job);
    assert_eq!(state.phase, ClonePhase::Failed, "{state:?}");
    assert_eq!(state.failure, Some(CloneFailure::Cancelled));
    assert!(
        entries(parent.path()).is_empty(),
        "{:?}",
        entries(parent.path())
    );

    // A pack larger than the (test-lowered) byte limit.
    let src = TempDir::new().unwrap();
    let parent = TempDir::new().unwrap();
    let url = url_of(&source(src.path(), 80, 4096));
    let job = CloneJob::start_for_test(
        &url,
        parent.path().to_path_buf(),
        "proj",
        0,
        64 << 10,
        MAX_CLONE_ENTRIES,
        None,
    )
    .unwrap();
    let state = wait(&job);
    assert_eq!(state.phase, ClonePhase::Failed, "{state:?}");
    assert_eq!(state.failure, Some(CloneFailure::TooLarge));
    assert!(
        entries(parent.path()).is_empty(),
        "{:?}",
        entries(parent.path())
    );

    // A source that is not there at all.
    let parent = TempDir::new().unwrap();
    let url = url_of(&src.path().join("missing.git"));
    let state = wait(&start(&url, parent.path(), "proj", 0).unwrap());
    assert_eq!(state.phase, ClonePhase::Failed, "{state:?}");
    assert!(entries(parent.path()).is_empty());
    wait_idle();
}

#[test]
fn clone_refuses_a_checkout_larger_than_the_limit() {
    let _s = serial();
    // 40 files of 64 KiB that compress to almost nothing: a pack of a few KiB that would check
    // out 2.5 MiB, against a 256 KiB limit.
    let src = TempDir::new().unwrap();
    let path = src.path().join("bomb.git");
    let repo = Repository::init_bare(&path).unwrap();
    let mut tree = repo.treebuilder(None).unwrap();
    for i in 0..40 {
        let mut text = vec![b'a'; 64 << 10];
        text.extend_from_slice(format!("{i}\n").as_bytes());
        let blob = repo.blob(&text).unwrap();
        tree.insert(format!("f{i:02}.txt"), blob, 0o100644).unwrap();
    }
    let tree = repo.find_tree(tree.write().unwrap()).unwrap();
    let sig = Signature::new("Test", "test@example.com", &Time::new(1_700_000_000, 0)).unwrap();
    repo.commit(Some("refs/heads/main"), &sig, &sig, "bomb", &tree, &[])
        .unwrap();
    repo.set_head("refs/heads/main").unwrap();
    let parent = TempDir::new().unwrap();
    let limit = 256 << 10;
    let job = CloneJob::start_for_test(
        &url_of(&path),
        parent.path().to_path_buf(),
        "proj",
        0,
        limit,
        MAX_CLONE_ENTRIES,
        None,
    )
    .unwrap();
    let state = wait(&job);
    assert!(
        state.received_bytes < limit,
        "the pack itself is small: {state:?}"
    );
    assert_eq!(state.phase, ClonePhase::Failed, "{state:?}");
    assert_eq!(state.failure, Some(CloneFailure::TooLarge));
    assert!(
        entries(parent.path()).is_empty(),
        "{:?}",
        entries(parent.path())
    );
    wait_idle();
}

#[test]
fn clone_refuses_a_tree_of_shared_subtrees() {
    let _s = serial();
    // A "git bomb": each level holds 10 entries that all name the level below, 6 levels deep.
    // Under 1 KiB of objects that would check out 10^6 empty files in 111,111 folders.
    let src = TempDir::new().unwrap();
    let path = src.path().join("bomb.git");
    let repo = Repository::init_bare(&path).unwrap();
    let empty = repo.blob(b"").unwrap();
    let mut level = repo.treebuilder(None).unwrap();
    for i in 0..10 {
        level.insert(format!("f{i}"), empty, 0o100644).unwrap();
    }
    let mut below = level.write().unwrap();
    for _ in 0..5 {
        let mut level = repo.treebuilder(None).unwrap();
        for i in 0..10 {
            level.insert(format!("d{i}"), below, 0o040000).unwrap();
        }
        below = level.write().unwrap();
    }
    let tree = repo.find_tree(below).unwrap();
    let sig = Signature::new("Test", "test@example.com", &Time::new(1_700_000_000, 0)).unwrap();
    repo.commit(Some("refs/heads/main"), &sig, &sig, "bomb", &tree, &[])
        .unwrap();
    repo.set_head("refs/heads/main").unwrap();
    let parent = TempDir::new().unwrap();
    let started = Instant::now();
    let job = CloneJob::start_for_test(
        &url_of(&path),
        parent.path().to_path_buf(),
        "proj",
        0,
        MAX_CLONE_BYTES,
        10_000,
        None,
    )
    .unwrap();
    let state = wait(&job);
    assert!(
        state.received_bytes < 4096,
        "the pack itself is small: {state:?}"
    );
    assert_eq!(state.phase, ClonePhase::Failed, "{state:?}");
    assert_eq!(state.failure, Some(CloneFailure::TooLarge));
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "took {:?}",
        started.elapsed()
    );
    assert!(
        entries(parent.path()).is_empty(),
        "{:?}",
        entries(parent.path())
    );
    wait_idle();
}

#[test]
fn clone_refuses_bad_urls() {
    let _s = serial();
    let parent = TempDir::new().unwrap();
    let long = format!("https://example.com/{}", "a".repeat(9 << 10));
    for url in [
        "http://x/y",
        "file:///etc",
        "ssh://git@x/y",
        "git@x:y",
        "https://alice:pw@x/y",
        "https://",
        long.as_str(),
        "https://x/y z",
        "https://x\n/y",
        "HTTPS://alice:pw@x/y",
    ] {
        let refused = CloneJob::start(url, parent.path().to_path_buf(), "proj", 50);
        let Err(error) = refused else {
            panic!("{url:?} was not refused as Invalid");
        };
        assert_eq!(error.code(), Code::BadUrl, "{url:?}");
        let text = error.to_string();
        assert!(!text.contains("pw") && !text.contains("alice"), "{text}");
        assert_eq!(clone::running(), 0, "{url:?} started a clone");
    }
    // The test constructor takes file:// and nothing else.
    for url in ["https://example.com/a.git", "http://x/y", "file://host/etc"] {
        assert!(
            matches!(
                start(url, parent.path(), "proj", 0),
                Err(Error::Invalid(_) | Error::Refused { .. })
            ),
            "{url}"
        );
    }
    assert!(entries(parent.path()).is_empty());
}

#[test]
fn clone_name_rules() {
    let _s = serial();
    let src = TempDir::new().unwrap();
    let parent = TempDir::new().unwrap();
    fs::create_dir(parent.path().join("taken")).unwrap();
    let url = url_of(&source(src.path(), 2, 16));
    let long = "a".repeat(129);
    for name in [
        "",
        "a/b",
        "..",
        ".",
        ".git",
        ".hidden",
        "a\\b",
        "a\0b",
        long.as_str(),
        "taken",
    ] {
        let refused = start(&url, parent.path(), name, 0);
        let code = if name == "taken" {
            Code::Exists
        } else {
            Code::BadName
        };
        assert_eq!(refused.err().map(|e| e.code()), Some(code), "{name:?}");
        let refused = CloneJob::start(
            "https://example.com/a.git",
            parent.path().to_path_buf(),
            name,
            50,
        );
        assert!(
            matches!(refused, Err(Error::Invalid(_) | Error::Refused { .. })),
            "{name:?}"
        );
    }
    assert_eq!(entries(parent.path()), ["taken"]);
    // The parent must be an absolute, existing folder.
    for parent in [PathBuf::from("relative"), src.path().join("missing")] {
        let refused = start(&url, &parent, "proj", 0);
        assert_eq!(refused.err().map(|e| e.code()), Some(Code::BadPath));
    }
    assert_eq!(clone::running(), 0);
}

#[test]
fn clone_name_taken_while_cloning() {
    let _s = serial();
    let src = TempDir::new().unwrap();
    let parent = TempDir::new().unwrap();
    let url = url_of(&source(src.path(), 20, 256));
    let (hook, reached, go) = pause_at(1);
    let job = CloneJob::start_for_test(
        &url,
        parent.path().to_path_buf(),
        "proj",
        0,
        MAX_CLONE_BYTES,
        MAX_CLONE_ENTRIES,
        Some(hook),
    )
    .unwrap();
    reached.recv_timeout(Duration::from_secs(60)).unwrap();
    fs::create_dir(parent.path().join("proj")).unwrap();
    fs::write(parent.path().join("proj/mine.txt"), "keep").unwrap();
    go.send(()).unwrap();
    let state = wait(&job);
    assert_eq!(state.failure, Some(CloneFailure::NameTaken), "{state:?}");
    assert_eq!(entries(parent.path()), ["proj"]);
    assert_eq!(entries(&parent.path().join("proj")), ["mine.txt"]);
    wait_idle();
}

#[test]
fn clone_limit() {
    let _s = serial();
    let src = TempDir::new().unwrap();
    let parent = TempDir::new().unwrap();
    let url = url_of(&source(src.path(), 20, 256));
    let mut jobs = Vec::new();
    for i in 0..MAX_CLONES {
        let (hook, reached, go) = pause_at(1);
        let job = CloneJob::start_for_test(
            &url,
            parent.path().to_path_buf(),
            &format!("p{i}"),
            0,
            MAX_CLONE_BYTES,
            MAX_CLONE_ENTRIES,
            Some(hook),
        )
        .unwrap();
        reached.recv_timeout(Duration::from_secs(60)).unwrap();
        jobs.push((job, go));
    }
    assert_eq!(clone::running(), MAX_CLONES);
    let third = start(&url, parent.path(), "third", 0);
    assert!(matches!(third, Err(Error::Limit(_))));
    assert!(!parent.path().join("third").exists());
    for (job, go) in &jobs {
        job.cancel();
        go.send(()).unwrap();
    }
    for (job, _) in &jobs {
        assert_eq!(wait(job).failure, Some(CloneFailure::Cancelled));
    }
    wait_idle();
    assert!(
        entries(parent.path()).is_empty(),
        "{:?}",
        entries(parent.path())
    );
    // A slot frees up once a clone finishes.
    let job = start(&url, parent.path(), "third", 0).unwrap();
    assert_eq!(wait(&job).phase, ClonePhase::Done);
    wait_idle();
}

#[test]
fn cancel_is_idempotent_and_state_is_camel_case_json() {
    let _s = serial();
    let src = TempDir::new().unwrap();
    let parent = TempDir::new().unwrap();
    let url = url_of(&source(src.path(), 2, 16));
    let job = start(&url, parent.path(), "proj", 0).unwrap();
    let done = wait(&job);
    job.cancel();
    job.cancel();
    assert_eq!(job.state(), done, "a cancel after the end changes nothing");
    let json = serde_json::to_value(&done).unwrap();
    assert_eq!(json["phase"], "done");
    assert!(json["receivedBytes"].is_u64());
    assert!(json["totalObjects"].is_u64());
    assert!(json["failure"].is_null());
    let failed = CloneState {
        phase: ClonePhase::Failed,
        received_bytes: 0,
        objects: 0,
        total_objects: 0,
        failure: Some(CloneFailure::AuthRequired),
        path: None,
        detail: None,
    };
    let json = serde_json::to_value(&failed).unwrap();
    assert_eq!(json["failure"], "authRequired");
    assert_eq!(json["phase"], "failed");
    // `detail` is there only for the SSH host-key failures.
    assert!(json.get("detail").is_none());
    let unknown = CloneState {
        failure: Some(CloneFailure::HostKeyUnknown),
        detail: Some(serde_json::json!({"host": "h", "port": 22, "fingerprint": "SHA256:x"})),
        ..failed
    };
    let json = serde_json::to_value(&unknown).unwrap();
    assert_eq!(json["failure"], "hostKeyUnknown");
    assert_eq!(json["detail"]["port"], 22);
    wait_idle();
}

/// A one-commit bare repository on `main` whose root tree is written raw, entry by entry
/// (`mode`, `name`, `blob text`), so names libgit2's tree builder refuses can be made.
fn raw_source(dir: &Path, entries: &[(&str, &str, &str)]) -> PathBuf {
    let path = dir.join("raw.git");
    let repo = Repository::init_bare(&path).unwrap();
    let odb = repo.odb().unwrap();
    let mut tree = Vec::new();
    for (mode, name, text) in entries {
        let blob = repo.blob(text.as_bytes()).unwrap();
        tree.extend_from_slice(format!("{mode} {name}\0").as_bytes());
        tree.extend_from_slice(blob.as_bytes());
    }
    let tree = odb.write(git2::ObjectType::Tree, &tree).unwrap();
    let sig = Signature::new("Test", "test@example.com", &Time::new(1_700_000_000, 0)).unwrap();
    repo.commit(
        Some("refs/heads/main"),
        &sig,
        &sig,
        "raw",
        &repo.find_tree(tree).unwrap(),
        &[],
    )
    .unwrap();
    repo.set_head("refs/heads/main").unwrap();
    path
}

#[test]
fn clone_writes_links_as_plain_files() {
    let _s = serial();
    let src = TempDir::new().unwrap();
    let parent = TempDir::new().unwrap();
    let url = url_of(&raw_source(
        src.path(),
        &[
            ("100644", "a.txt", "a\n"),
            ("120000", "etc", "/etc"),
            ("120000", "up", "../../.."),
        ],
    ));
    let state = wait(&start(&url, parent.path(), "proj", 0).unwrap());
    assert_eq!(state.phase, ClonePhase::Done, "{state:?}");
    let proj = parent.path().join("proj");
    for (name, target) in [("etc", "/etc"), ("up", "../../..")] {
        let meta = fs::symlink_metadata(proj.join(name)).unwrap();
        assert!(meta.is_file(), "{name} is not a plain file");
        assert_eq!(fs::read_to_string(proj.join(name)).unwrap(), target);
    }
    wait_idle();
}

#[test]
fn clone_refuses_hostile_tree_names() {
    let _s = serial();
    for name in ["..", ".git", ".GIT", ".git\u{200c}", "GIT~1"] {
        let src = TempDir::new().unwrap();
        // The parent sits alone in `outer`, so anything written beside it shows.
        let outer = TempDir::new().unwrap();
        let parent = outer.path().join("parent");
        fs::create_dir(&parent).unwrap();
        let url = url_of(&raw_source(
            src.path(),
            &[("100644", name, "hostile"), ("100644", "ok.txt", "ok")],
        ));
        let state = wait(&start(&url, &parent, "proj", 0).unwrap());
        assert_eq!(state.phase, ClonePhase::Failed, "{name:?}: {state:?}");
        assert_eq!(state.failure, Some(CloneFailure::Io), "{name:?}");
        assert!(entries(&parent).is_empty(), "{name:?}");
        assert_eq!(entries(outer.path()), ["parent"], "{name:?}");
    }
    wait_idle();
}

#[test]
fn clone_sweeps_stale_temp_folders() {
    let _s = serial();
    let parent = TempDir::new().unwrap();
    let old = parent.path().join(".senko-clone-old");
    let new = parent.path().join(".senko-clone-new");
    let other = parent.path().join(".other");
    for dir in [&old, &new, &other] {
        fs::create_dir(dir).unwrap();
        fs::write(dir.join("x"), "x").unwrap();
    }
    let two_hours_ago = SystemTime::now() - Duration::from_secs(2 * 3600);
    for dir in [&old, &other] {
        fs::File::open(dir)
            .unwrap()
            .set_modified(two_hours_ago)
            .unwrap();
    }
    let src = TempDir::new().unwrap();
    let url = url_of(&source(src.path(), 2, 16));
    assert_eq!(
        wait(&start(&url, parent.path(), "proj", 0).unwrap()).phase,
        ClonePhase::Done
    );
    assert_eq!(
        entries(parent.path()),
        [".other", ".senko-clone-new", "proj"]
    );
    wait_idle();
}

#[test]
fn clone_real_https_smoke() {
    if std::env::var_os("CODE_NETWORK_TESTS").is_none() {
        println!("clone_real_https_smoke skipped: CODE_NETWORK_TESTS is unset");
        return;
    }
    if cfg!(target_os = "android") {
        // The bridge loads Android's trusted roots before the first clone; without it every
        // HTTPS clone is `tls`. The bridge's clone_real_https_through_the_bridge covers Android.
        println!("clone_real_https_smoke skipped on Android: the roots come from the bridge");
        return;
    }
    let _s = serial();
    let parent = TempDir::new().unwrap();
    // chalk/ansi-styles: small (under 1 MB) with a linear history of well over 50 commits on
    // `main` (120 on 2026-11-25; the newest merge commit is 75 commits back), so a depth-50
    // clone has exactly 50 commits and is shallow.
    let job = CloneJob::start(
        "https://github.com/chalk/ansi-styles.git",
        parent.path().to_path_buf(),
        "styles",
        50,
    )
    .unwrap();
    let state = wait(&job);
    assert_eq!(state.phase, ClonePhase::Done, "{state:?}");
    let path = PathBuf::from(state.path.unwrap());
    assert!(Repository::open(&path).unwrap().is_shallow(), "not shallow");
    assert_eq!(history(&path), 50);
    assert!(path.join("package.json").exists());
    // A repository that does not exist asks for sign-in (GitHub answers 401) or is not found.
    let missing = CloneJob::start(
        "https://github.com/octocat/this-repository-does-not-exist-senko.git",
        parent.path().to_path_buf(),
        "missing",
        50,
    )
    .unwrap();
    let state = wait(&missing);
    assert!(
        matches!(
            state.failure,
            Some(CloneFailure::AuthRequired | CloneFailure::NotFound)
        ),
        "{state:?}"
    );
    assert_eq!(entries(parent.path()), ["styles"]);
}

/// One file larger than the per-file limit (libgit2 reads each whole into memory) stops the
/// clone as `tooLarge` before checkout, though the total is far below the byte limit; files
/// under it check out.
#[test]
fn clone_refuses_one_file_larger_than_the_blob_limit() {
    let _s = serial();
    assert_eq!(MAX_CLONE_BLOB_BYTES, 100 << 20);
    let src = TempDir::new().unwrap();
    let make = |name: &str, sizes: &[usize]| {
        let path = src.path().join(name);
        let repo = Repository::init_bare(&path).unwrap();
        let mut tree = repo.treebuilder(None).unwrap();
        for (i, &size) in sizes.iter().enumerate() {
            let blob = repo.blob(&vec![0u8; size]).unwrap();
            tree.insert(format!("f{i}.bin"), blob, 0o100644).unwrap();
        }
        let tree = repo.find_tree(tree.write().unwrap()).unwrap();
        let sig = Signature::new("Test", "test@example.com", &Time::new(1_700_000_000, 0)).unwrap();
        repo.commit(Some("refs/heads/main"), &sig, &sig, "big", &tree, &[])
            .unwrap();
        repo.set_head("refs/heads/main").unwrap();
        path
    };
    let limit = 1 << 20;
    let big = make("big.git", &[1000, (1 << 20) + 1]);
    let small = make("small.git", &[1 << 20, 1 << 20]);
    let parent = TempDir::new().unwrap();
    let job = CloneJob::start_for_test_blob_limit(
        &url_of(&big),
        parent.path().to_path_buf(),
        "big",
        limit,
    )
    .unwrap();
    let state = wait(&job);
    assert_eq!(state.failure, Some(CloneFailure::TooLarge), "{state:?}");
    assert!(entries(parent.path()).is_empty());
    let job = CloneJob::start_for_test_blob_limit(
        &url_of(&small),
        parent.path().to_path_buf(),
        "small",
        limit,
    )
    .unwrap();
    let state = wait(&job);
    assert_eq!(state.phase, ClonePhase::Done, "{state:?}");
    assert_eq!(entries(parent.path()), ["small"]);
    wait_idle();
}

/// Android keeps its trusted roots one PEM per file (`<hash>.0`, the PEM followed by a text dump)
/// in `/apex/com.android.conscrypt/cacerts` (Android 14 and later) or
/// `/system/etc/security/cacerts`; the vendored OpenSSL reads neither. The roots are every
/// certificate block of the first of those folders that has any, and nothing else.
#[test]
fn ca_certificates_are_the_pem_blocks_of_the_first_folder_with_any() {
    let pem = |n: u8| format!("-----BEGIN CERTIFICATE-----\nQUJD{n}\n-----END CERTIFICATE-----\n");
    let dir = TempDir::new().unwrap();
    let (apex, system, missing) = (
        dir.path().join("apex"),
        dir.path().join("system"),
        dir.path().join("missing"),
    );
    fs::create_dir(&apex).unwrap();
    fs::create_dir(&system).unwrap();
    fs::write(
        system.join("a.0"),
        format!("{}Certificate:\n    Data: text dump\n", pem(1)),
    )
    .unwrap();
    fs::write(system.join("b.0"), format!("Subject: x\n{}", pem(2))).unwrap();
    fs::write(system.join("junk.0"), "no certificate here\n").unwrap();
    // An empty apex folder falls through to the system one.
    let roots = clone::ca_certificates(&[&missing, &apex, &system]);
    assert_eq!(roots, [pem(1), pem(2)]);
    fs::write(apex.join("c.0"), pem(3)).unwrap();
    assert_eq!(clone::ca_certificates(&[&apex, &system]), [pem(3)]);
    assert!(clone::ca_certificates(&[&missing]).is_empty());
    assert_eq!(clone::ANDROID_CA_DIRS.len(), 2);
}
