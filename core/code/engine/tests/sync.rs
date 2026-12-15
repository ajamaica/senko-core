//! Mirror sync (`remote::sync`): the project sent to a build machine over SFTP, into
//! `<work folder>/<name>` with a `.senko-mirror` marker, only what changed since the last
//! confirmed sync, deletions mirrored, never a file presented whole before it is, never a write
//! or a removal outside the mirror, never `.git/hooks` or the device's `.git/config`, never a
//! link. Every server is on 127.0.0.1 in this process (`support/ssh_server.rs`). Built with
//! `test-ssh`.
#[path = "support/ssh_server.rs"]
mod ssh_server;

use senko_code_engine::git::{Credentials, Purpose};
use senko_code_engine::progress::{CancelToken, Progress};
use senko_code_engine::remote::{
    self, MAX_SYNC_FILE_BYTES, MIRROR_MARKER, Machine, Manifest, Mirror, SyncReport, manifest_path,
    mirror_path,
};
use senko_code_engine::workspace::{Code, Error};
use serde_json::{Value, json};
use ssh_server::{Event, Options, SshServer, key_from_seed};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use zeroize::Zeroizing;

const SEED: [u8; 32] = [7; 32];
const HOST: [u8; 32] = [0xa1; 32];
const PROJECT: &str = "3b0d1c52-9f8e-4b55-8a41-1d6c2f0e7a90";
const DEVICE: &str = "d2f4a6b8-0c1e-4f3a-9b7d-5e6f7a8b9c0d";
const MACHINE: &str = "6f1c2a8e-0b7d-4a4e-9d55-3f2c9a1b7e10";

struct Seeded(AtomicUsize);

impl Credentials for Seeded {
    fn github_token(&self, _: &str, _: &str, _: Purpose) -> Option<Zeroizing<String>> {
        panic!("a sync never asks for the GitHub token")
    }

    fn ssh_seed(&self) -> Option<Zeroizing<[u8; 32]>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Some(Zeroizing::new(SEED))
    }
}

/// A trusted build machine with a `~/builds` work folder, a project folder and a state folder.
struct Fixture {
    server: SshServer,
    state: tempfile::TempDir,
    project: tempfile::TempDir,
    seeded: Seeded,
    mirror: Mirror,
}

impl Fixture {
    fn new() -> Fixture {
        let server = SshServer::start(Options {
            host_seed: HOST,
            authorized: vec![key_from_seed(&SEED).public_key().clone()],
            password_only: false,
        });
        let state = tempfile::TempDir::new().unwrap();
        remote::KnownHosts::open(state.path())
            .unwrap()
            .trust("127.0.0.1", server.port, &server.fingerprint())
            .unwrap();
        Fixture {
            server,
            state,
            project: tempfile::TempDir::new().unwrap(),
            seeded: Seeded(AtomicUsize::new(0)),
            mirror: mirror_of(PROJECT, DEVICE),
        }
    }

    fn root(&self) -> PathBuf {
        self.project.path().canonicalize().unwrap()
    }

    fn machine(&self) -> Machine {
        machine(self.server.port, "~/builds")
    }

    /// Where the mirror is on the machine.
    fn remote(&self) -> PathBuf {
        self.server.home().join("builds/My-App")
    }

    fn write(&self, rel: &str, text: &[u8]) {
        let path = self.project.path().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn sync(&self) -> Result<SyncReport, Error> {
        self.sync_with(&CancelToken::new())
    }

    fn sync_with(&self, cancel: &CancelToken) -> Result<SyncReport, Error> {
        remote::sync_machine(
            &self.root(),
            &self.mirror,
            &self.machine(),
            &self.seeded,
            self.state.path(),
            &|_: Progress| {},
            cancel,
        )
    }

    fn manifest(&self) -> PathBuf {
        manifest_path(self.state.path(), MACHINE, PROJECT)
    }
}

fn mirror_of(project: &str, device: &str) -> Mirror {
    serde_json::from_value(json!({"projectId": project, "deviceId": device, "name": "My App"}))
        .unwrap()
}

fn machine(port: u16, work_folder: &str) -> Machine {
    serde_json::from_value(json!({
        "id": MACHINE, "name": "Test Mac", "host": "127.0.0.1", "port": port,
        "user": "builder", "workFolder": work_folder,
    }))
    .unwrap()
}

/// Every file below `dir` (links and others too, never followed) and its bytes; folders not
/// listed.
fn tree(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(dir: &Path, rel: &str, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                walk(&entry.path(), &path, out);
            } else if kind.is_symlink() {
                out.insert(path, b"<link>".to_vec());
            } else {
                out.insert(path, fs::read(entry.path()).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    if dir.exists() {
        walk(dir, "", &mut out);
    }
    out
}

/// A repository with `a.swift` and `.gitignore` committed, `b.txt` untracked, `build/x`
/// ignored.
fn repo(fx: &Fixture) -> git2::Repository {
    let repo = git2::Repository::init(fx.project.path()).unwrap();
    fx.write("a.swift", b"let a = 1\n");
    fx.write(".gitignore", b"build/\n");
    fx.write("b.txt", b"untracked\n");
    fx.write("build/x", b"ignored\n");
    let mut index = repo.index().unwrap();
    index.add_path(Path::new("a.swift")).unwrap();
    index.add_path(Path::new(".gitignore")).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let who = git2::Signature::now("T", "t@example.com").unwrap();
    repo.commit(Some("HEAD"), &who, &who, "one", &tree, &[])
        .unwrap();
    drop(tree);
    repo
}

fn code_of<T: std::fmt::Debug>(result: &Result<T, Error>) -> Code {
    match result {
        Ok(v) => panic!("expected a failure, got {v:?}"),
        Err(e) => e.code(),
    }
}

/// The marker this fixture's mirror carries.
fn marker() -> Value {
    json!({"project": PROJECT, "device": DEVICE})
}

#[test]
fn constants_are_the_plans() {
    assert_eq!(MIRROR_MARKER, ".senko-mirror");
    assert_eq!(MAX_SYNC_FILE_BYTES, 2 << 30);
    assert_eq!(remote::MAX_WRITES_IN_FLIGHT, 8);
    assert_eq!(remote::TEMP_SUFFIX, ".senko-tmp");
}

#[test]
fn first_sync_sends_tracked_untracked_and_git() {
    let fx = Fixture::new();
    let _repo = repo(&fx);
    let seen = Mutex::new(Vec::new());
    let report = remote::sync_machine(
        &fx.root(),
        &fx.mirror,
        &fx.machine(),
        &fx.seeded,
        fx.state.path(),
        &|p: Progress| seen.lock().unwrap().push(p),
        &CancelToken::new(),
    )
    .unwrap();
    let mirror = tree(&fx.remote());
    assert_eq!(mirror["a.swift"], b"let a = 1\n");
    assert_eq!(mirror["b.txt"], b"untracked\n");
    assert_eq!(mirror[".gitignore"], b"build/\n");
    assert_eq!(
        mirror[".git/HEAD"],
        fs::read(fx.project.path().join(".git/HEAD")).unwrap()
    );
    assert!(mirror.contains_key(".git/index"));
    assert!(mirror.keys().any(|k| k.starts_with(".git/objects/")));
    assert!(!mirror.contains_key("build/x"), "{:?}", mirror.keys());
    let saved: Value = serde_json::from_slice(&mirror[MIRROR_MARKER]).unwrap();
    assert_eq!(saved, marker());
    assert_eq!(
        report.mirror,
        fx.remote().canonicalize().unwrap().to_str().unwrap()
    );
    // Every file of the mirror was sent: the marker, the templated config and the project's.
    assert_eq!(report.sent as usize, mirror.len());
    assert_eq!(report.deleted, 0);
    assert_eq!(
        report.bytes,
        mirror.values().map(|b| b.len() as u64).sum::<u64>()
    );
    // The seed was asked once, after the host key passed.
    assert_eq!(fx.seeded.0.load(Ordering::SeqCst), 1);
    // Progress was reported as `syncing`, ending with everything done.
    let seen = seen.into_inner().unwrap();
    let last = seen.last().expect("progress was reported");
    assert!(seen.iter().all(|p| p.phase == "syncing"));
    assert_eq!((last.done, last.total), (report.bytes, report.bytes));
    // Only the SFTP subsystem was used: no command ran on the machine.
    assert!(fx.server.commands().is_empty());
    assert!(
        fx.server
            .events()
            .contains(&Event::Subsystem("sftp".into()))
    );
}

#[test]
fn second_sync_sends_only_changes() {
    let fx = Fixture::new();
    let _repo = repo(&fx);
    fx.sync().unwrap();
    fx.write("a.swift", b"let a = 2 // changed\n");
    let report = fx.sync().unwrap();
    assert_eq!((report.sent, report.deleted), (1, 0), "{report:?}");
    assert_eq!(report.bytes, b"let a = 2 // changed\n".len() as u64);
    assert_eq!(
        fs::read(fx.remote().join("a.swift")).unwrap(),
        b"let a = 2 // changed\n"
    );
    let report = fx.sync().unwrap();
    assert_eq!((report.sent, report.deleted, report.bytes), (0, 0, 0));
    // A newer time with the same bytes is not sent again (its hash is the same).
    let path = fx.project.path().join("b.txt");
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(later)
        .unwrap();
    let report = fx.sync().unwrap();
    assert_eq!((report.sent, report.deleted), (0, 0), "{report:?}");
}

#[test]
fn deletions_are_mirrored() {
    let fx = Fixture::new();
    let _repo = repo(&fx);
    fx.write("d/e/f.txt", b"deep\n");
    fx.write("k/kept.txt", b"kept\n");
    fx.sync().unwrap();
    // A file of the person's own on the machine, in a folder the device also has.
    fs::write(fx.remote().join("k/theirs.txt"), b"theirs\n").unwrap();

    fs::remove_file(fx.project.path().join("b.txt")).unwrap();
    let report = fx.sync().unwrap();
    assert_eq!((report.sent, report.deleted), (0, 1), "{report:?}");
    assert!(!fx.remote().join("b.txt").exists());

    // Folders left empty go too; a folder with a file Senko did not send stays.
    fs::remove_dir_all(fx.project.path().join("d")).unwrap();
    fs::remove_dir_all(fx.project.path().join("k")).unwrap();
    let report = fx.sync().unwrap();
    assert_eq!(report.deleted, 2, "{report:?}");
    assert!(!fx.remote().join("d").exists());
    assert_eq!(
        tree(&fx.remote().join("k")).into_keys().collect::<Vec<_>>(),
        ["theirs.txt"]
    );
}

#[test]
fn sync_never_leaves_mirror() {
    let fx = Fixture::new();
    fx.write("a.txt", b"a\n");
    fx.sync().unwrap();
    let precious = fx.server.home().join("precious");
    fs::create_dir(&precious).unwrap();
    fs::write(precious.join("x"), b"keep\n").unwrap();

    // A link on the machine where the device has a folder: replaced, never written through.
    std::os::unix::fs::symlink(&precious, fx.remote().join("out")).unwrap();
    fx.write("out/x", b"new\n");
    fx.sync().unwrap();
    assert_eq!(fs::read(precious.join("x")).unwrap(), b"keep\n");
    assert!(fx.remote().join("out").symlink_metadata().unwrap().is_dir());
    assert_eq!(fs::read(fx.remote().join("out/x")).unwrap(), b"new\n");

    // The folder swapped for a link later, then the file deleted on the device: the removal
    // never goes through the link.
    fs::remove_dir_all(fx.remote().join("out")).unwrap();
    std::os::unix::fs::symlink(&precious, fx.remote().join("out")).unwrap();
    fs::remove_dir_all(fx.project.path().join("out")).unwrap();
    fx.server.clear_events();
    fx.sync().unwrap();
    assert_eq!(fs::read(precious.join("x")).unwrap(), b"keep\n");
    let real = fx.remote().canonicalize().unwrap();
    let through = format!("{}/out/x", real.display());
    assert!(
        !fx.server
            .sftp_ops()
            .iter()
            .any(|op| op.contains(&through) || op.contains("precious")),
        "{:?}",
        fx.server.sftp_ops()
    );
    assert!(
        fx.remote()
            .join("out")
            .symlink_metadata()
            .unwrap()
            .is_symlink()
    );

    // A hand-edited manifest that names paths out of the mirror is lost state: nothing is
    // removed on its word, everything is sent again, and nothing outside the mirror is touched.
    let saved: Value = serde_json::from_slice(&fs::read(fx.manifest()).unwrap()).unwrap();
    for bad in [
        "../precious/x",
        "/etc/hosts",
        "a/../../precious/x",
        "",
        "a//b",
        "./a",
    ] {
        let mut edited = saved.clone();
        let entry = edited["files"]["a.txt"].clone();
        edited["files"][bad] = entry;
        fs::write(fx.manifest(), serde_json::to_vec(&edited).unwrap()).unwrap();
        fx.server.clear_events();
        let report = fx.sync().unwrap();
        assert_eq!((report.sent, report.deleted), (1, 0), "{bad}: {report:?}");
        assert!(
            !fx.server
                .sftp_ops()
                .iter()
                .any(
                    |op| (op.starts_with("remove") && !op.ends_with(".senko-tmp"))
                        || op.starts_with("rmdir")
                ),
            "{bad}: {:?}",
            fx.server.sftp_ops()
        );
        assert_eq!(fs::read(precious.join("x")).unwrap(), b"keep\n");
        // The manifest is whole again.
        assert_eq!(Manifest::load(&fx.manifest()).unwrap().paths(), ["a.txt"]);
    }
}

/// Folders left empty are removed only when they are the mirror's own: never through a link
/// on the machine, however deep below it the file was.
#[test]
fn prune_never_leaves_mirror() {
    let fx = Fixture::new();
    fx.write("a.txt", b"a\n");
    fx.write("out/sub/x", b"x\n");
    fx.write("out/sub2/deeper/y", b"y\n");
    fx.sync().unwrap();
    let precious = fx.server.home().join("precious");
    fs::create_dir_all(precious.join("sub")).unwrap();
    fs::create_dir_all(precious.join("sub2/deeper")).unwrap();
    fs::remove_dir_all(fx.remote().join("out")).unwrap();
    std::os::unix::fs::symlink(&precious, fx.remote().join("out")).unwrap();
    fs::remove_dir_all(fx.project.path().join("out")).unwrap();
    fx.server.clear_events();
    let report = fx.sync().unwrap();
    assert_eq!(report.deleted, 0, "{report:?}");
    assert!(precious.join("sub").is_dir());
    assert!(precious.join("sub2/deeper").is_dir());
    assert!(precious.join("sub2").is_dir());
    assert!(
        !fx.server
            .sftp_ops()
            .iter()
            .any(|op| op.starts_with("rmdir") || op.starts_with("remove")),
        "{:?}",
        fx.server.sftp_ops()
    );
    assert_eq!(Manifest::load(&fx.manifest()).unwrap().paths(), ["a.txt"]);
}

/// A manifest that cannot be read, is cut short or is damaged never stops syncs: it is lost
/// state (everything sent again, nothing removed), and the next save makes it whole.
#[test]
fn damaged_manifest_is_lost_state() {
    let fx = Fixture::new();
    fx.write("a.txt", b"a\n");
    fx.write("b.txt", b"b\n");
    fx.sync().unwrap();
    let whole = fs::read(fx.manifest()).unwrap();
    let journal = fx.manifest().with_extension("journal");
    type Damage<'a> = (&'a str, Box<dyn Fn() + 'a>);
    let damages: Vec<Damage> = vec![
        (
            "cut short",
            Box::new(|| fs::write(fx.manifest(), &whole[..whole.len() / 2]).unwrap()),
        ),
        (
            "not JSON",
            Box::new(|| fs::write(fx.manifest(), b"\0\0\0").unwrap()),
        ),
        (
            "a journal torn in the middle",
            Box::new(|| {
                fs::write(fx.manifest(), &whole).unwrap();
                fs::write(&journal, b"{\"put\":\"a.t\n{\"remove\":\"b.txt\"}\n").unwrap();
            }),
        ),
        (
            "unreadable",
            Box::new(|| {
                fs::write(fx.manifest(), &whole).unwrap();
                fs::set_permissions(fx.manifest(), fs::Permissions::from_mode(0o000)).unwrap();
            }),
        ),
    ];
    for (what, damage) in damages {
        // A file the old manifest knew and the device no longer has: kept, not removed.
        fs::write(fx.remote().join("old.txt"), b"old\n").unwrap();
        damage();
        fx.server.clear_events();
        let report = fx.sync().unwrap_or_else(|e| panic!("{what}: {e:?}"));
        assert_eq!((report.sent, report.deleted), (2, 0), "{what}: {report:?}");
        assert!(fx.remote().join("old.txt").exists(), "{what}");
        assert!(!journal.exists(), "{what}");
        assert_eq!(
            Manifest::load(&fx.manifest()).unwrap().paths(),
            ["a.txt", "b.txt"],
            "{what}"
        );
        let report = fx.sync().unwrap();
        assert_eq!((report.sent, report.deleted), (0, 0), "{what}: {report:?}");
    }
}

/// A second sync of the same project to the same machine is `busy` before it reads or writes
/// the manifest, so the running one's journal and manifest are untouched.
#[test]
fn a_second_sync_is_busy_before_it_touches_the_manifest() {
    use senko_code_engine::hooks;
    let fx = Fixture::new();
    fx.write("a.txt", b"a\n");
    fx.sync().unwrap();
    // A journal from an interrupted sync, and a time-only change: a sync's plan folds the
    // journal in (rewriting the manifest and deleting the journal) as it records the time.
    let journal = fx.manifest().with_extension("journal");
    let entry = serde_json::from_slice::<Value>(&fs::read(fx.manifest()).unwrap()).unwrap()
        ["files"]["a.txt"]
        .clone();
    fs::write(
        &journal,
        format!("{}\n", json!({"put": "a.txt", "entry": entry})),
    )
    .unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
    fs::File::options()
        .write(true)
        .open(fx.project.path().join("a.txt"))
        .unwrap()
        .set_modified(later)
        .unwrap();
    let (root, mirror, machine, state) = (
        fx.root(),
        fx.mirror.clone(),
        fx.machine(),
        fx.state.path().to_path_buf(),
    );
    let (manifest, journal_path) = (fx.manifest(), journal.clone());
    let rearm_line = format!("{}\n", json!({"put": "a.txt", "entry": entry}));
    let a_txt = fx.project.path().join("a.txt");
    let second = std::sync::Arc::new(Mutex::new(None));
    let seen = second.clone();
    hooks::__set_hook(Some(Box::new(move |step| {
        if step != "sync-turn" || seen.lock().unwrap().is_some() {
            return;
        }
        // The same state again for the second sync (the first one's plan has folded it): a
        // second sync that planned would fold this journal and rewrite the manifest.
        fs::write(&journal_path, &rearm_line).unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(120);
        fs::File::options()
            .write(true)
            .open(&a_txt)
            .unwrap()
            .set_modified(later)
            .unwrap();
        let before = (fs::read(&manifest).ok(), fs::read(&journal_path).ok());
        let (root, mirror, machine, state) =
            (root.clone(), mirror.clone(), machine.clone(), state.clone());
        let result = std::thread::spawn(move || {
            remote::sync_machine(
                &root,
                &mirror,
                &machine,
                &Seeded(AtomicUsize::new(0)),
                &state,
                &|_| {},
                &CancelToken::new(),
            )
            .map_err(|e| e.code())
        })
        .join()
        .unwrap();
        let after = (fs::read(&manifest).ok(), fs::read(&journal_path).ok());
        *seen.lock().unwrap() = Some((result, before == after));
    })));
    let first = fx.sync();
    hooks::__set_hook(None);
    first.unwrap();
    let (result, untouched) = second.lock().unwrap().take().expect("the hook ran");
    assert_eq!(result.map(|r| r.sent), Err(Code::Busy));
    assert!(
        untouched,
        "the second sync changed the manifest or the journal"
    );
}

#[test]
fn refuses_foreign_folder() {
    let fx = Fixture::new();
    fx.write("a.txt", b"a\n");
    let place = fx.remote();
    fs::create_dir_all(&place).unwrap();
    fs::write(place.join("mine.txt"), b"the person's\n").unwrap();
    let before = tree(&place);
    let refused = fx.sync();
    assert_eq!(code_of(&refused), Code::NotMirror);
    assert!(
        refused
            .unwrap_err()
            .to_string()
            .contains("not a Senko mirror")
    );
    assert_eq!(tree(&place), before);
    assert!(
        !fx.server
            .sftp_ops()
            .iter()
            .any(|op| op.starts_with("open ") || op.starts_with("mkdir")),
        "{:?}",
        fx.server.sftp_ops()
    );

    // Another project's mirror, and this project's from another device: refused the same way.
    for (project, device) in [
        ("0a0a0a0a-0000-4000-8000-000000000000", DEVICE),
        (PROJECT, "0b0b0b0b-0000-4000-8000-000000000000"),
    ] {
        let theirs = serde_json::to_vec(&json!({"project": project, "device": device})).unwrap();
        fs::write(place.join(MIRROR_MARKER), &theirs).unwrap();
        let before = tree(&place);
        assert_eq!(code_of(&fx.sync()), Code::NotMirror);
        assert_eq!(tree(&place), before);
    }

    // A damaged marker, a link or a file at the mirror's place: refused, nothing followed.
    fs::write(place.join(MIRROR_MARKER), b"{not json").unwrap();
    assert_eq!(code_of(&fx.sync()), Code::NotMirror);
    fs::remove_dir_all(&place).unwrap();
    let elsewhere = fx.server.home().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    fs::write(
        elsewhere.join(MIRROR_MARKER),
        serde_json::to_vec(&marker()).unwrap(),
    )
    .unwrap();
    std::os::unix::fs::symlink(&elsewhere, &place).unwrap();
    assert_eq!(code_of(&fx.sync()), Code::NotMirror);
    assert_eq!(tree(&elsewhere).len(), 1);
    fs::remove_file(&place).unwrap();
    fs::write(&place, b"a file\n").unwrap();
    assert_eq!(code_of(&fx.sync()), Code::NotMirror);
    fs::remove_file(&place).unwrap();

    // An empty folder is taken: the marker goes in first.
    fs::create_dir(&place).unwrap();
    fx.server.clear_events();
    fx.sync().unwrap();
    let saved: Value =
        serde_json::from_slice(&fs::read(place.join(MIRROR_MARKER)).unwrap()).unwrap();
    assert_eq!(saved, marker());
    let first_open = fx
        .server
        .sftp_ops()
        .into_iter()
        .find(|op| op.starts_with("open "))
        .unwrap();
    assert!(
        first_open.contains(&format!("{MIRROR_MARKER}.senko-tmp")),
        "{first_open}"
    );
}

#[test]
fn refuses_unsafe_work_folder() {
    for folder in [
        "/",
        "~",
        "~/",
        "~/.",
        "/..",
        "~/a/../..",
        "relative",
        "",
        "$HOME/x",
        "~user/x",
    ] {
        let refused = mirror_path(folder, "app");
        assert_eq!(code_of(&refused), Code::BadRequest, "{folder:?}");
        assert!(refused.unwrap_err().is_invalid());
    }
    assert_eq!(
        mirror_path("~/builds", "My App").unwrap(),
        "~/builds/My-App"
    );
    assert_eq!(
        mirror_path("/srv//b/./", "a.b_c-d").unwrap(),
        "/srv/b/a.b_c-d"
    );
    assert_eq!(mirror_path("~/b", "../../etc").unwrap(), "~/b/etc");
    assert_eq!(mirror_path("~/b", "-rf").unwrap(), "~/b/rf");
    assert_eq!(mirror_path("~/b", "..").unwrap(), "~/b/project");
    assert_eq!(mirror_path("~/b", "日本").unwrap(), "~/b/project");
    assert_eq!(mirror_path("~/b", "a\u{202e}b'c$d").unwrap(), "~/b/a-b-c-d");
    assert_eq!(
        mirror_path("~/b", &"x".repeat(300)).unwrap(),
        format!("~/b/{}", "x".repeat(64))
    );
    // A work folder with shell and invisible characters is fine over SFTP (no shell runs).
    assert_eq!(
        mirror_path("~/my $(x) 'b'", "a").unwrap(),
        "~/my $(x) 'b'/a"
    );
}

#[test]
fn remote_write_is_atomic() {
    let fx = Fixture::new();
    let old: Vec<u8> = (0..3 << 20).map(|i| (i % 251) as u8).collect();
    let new: Vec<u8> = (0..3 << 20).map(|i| (i % 241) as u8).collect();
    fx.write("big.bin", &old);
    fx.sync().unwrap();
    // Every write went to `<path>.senko-tmp`, made new (never opened through what is there),
    // then renamed over the path.
    let ops = fx.server.sftp_ops();
    let excl = 0x08 | 0x20 | 0x02;
    for op in ops.iter().filter(|op| op.starts_with("open ")) {
        let (path, flags) = op["open ".len()..].rsplit_once(' ').unwrap();
        assert!(path.ends_with(".senko-tmp"), "{op}");
        assert_eq!(flags.parse::<u32>().unwrap() & excl, excl, "{op}");
    }
    let big = fx.remote().canonicalize().unwrap().join("big.bin");
    let big = big.to_str().unwrap();
    assert!(
        ops.contains(&format!("posix-rename {big}.senko-tmp {big}")),
        "{ops:?}"
    );

    // The machine goes away 1 MiB into the new version: the old file is still there, whole.
    fx.write("big.bin", &new);
    fx.server.drop_after(Some(1 << 20));
    assert_eq!(code_of(&fx.sync()), Code::Network);
    assert_eq!(fs::read(fx.remote().join("big.bin")).unwrap(), old);
    fx.server.drop_after(None);
    let report = fx.sync().unwrap();
    assert_eq!(report.sent, 1);
    assert_eq!(fs::read(fx.remote().join("big.bin")).unwrap(), new);
    assert!(
        !tree(&fx.remote()).keys().any(|k| k.ends_with(".senko-tmp")),
        "{:?}",
        tree(&fx.remote()).keys()
    );
}

#[test]
fn sync_resumes_after_drop() {
    let fx = Fixture::new();
    for i in 0..10 {
        let bytes: Vec<u8> = (0..512 << 10).map(|j| ((i * 31 + j) % 253) as u8).collect();
        fx.write(&format!("f{i}.bin"), &bytes);
    }
    fx.server.drop_after(Some(1 << 20));
    assert_eq!(code_of(&fx.sync()), Code::Network);
    fx.server.drop_after(None);
    // What was confirmed before the drop is in the manifest, and only that.
    let confirmed = Manifest::load(&fx.manifest()).unwrap().paths();
    assert!(
        !confirmed.is_empty() && confirmed.len() < 10,
        "{confirmed:?}"
    );
    for path in &confirmed {
        assert_eq!(
            fs::read(fx.remote().join(path)).unwrap(),
            fs::read(fx.project.path().join(path)).unwrap(),
            "{path}"
        );
    }
    let report = fx.sync().unwrap();
    assert_eq!(report.sent as usize, 10 - confirmed.len(), "{report:?}");
    let mut mirror = tree(&fx.remote());
    mirror.remove(MIRROR_MARKER);
    assert_eq!(mirror, tree(fx.project.path()));
}

#[test]
fn lock_files_skipped() {
    let fx = Fixture::new();
    let repo = repo(&fx);
    let branch = repo.head().unwrap().name().unwrap().to_string();
    fx.write(".git/index.lock", b"locked\n");
    fx.write(&format!(".git/{branch}.lock"), b"locked\n");
    fx.write("Cargo.lock", b"# a project file, sent\n");
    fx.sync().unwrap();
    let mirror = tree(&fx.remote());
    assert!(
        !mirror
            .keys()
            .any(|k| k.starts_with(".git/") && k.ends_with(".lock"))
    );
    assert!(mirror.contains_key(&format!(".git/{branch}")));
    assert!(mirror.contains_key("Cargo.lock"));
}

#[test]
fn executable_bit_kept() {
    let fx = Fixture::new();
    fx.write("run.sh", b"#!/bin/sh\necho hi\n");
    fx.write("plain.txt", b"text\n");
    fs::set_permissions(
        fx.project.path().join("run.sh"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    fs::set_permissions(
        fx.project.path().join("plain.txt"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    fx.sync().unwrap();
    let mode = |name: &str| {
        fs::metadata(fx.remote().join(name))
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    };
    assert_eq!(mode("run.sh"), 0o755);
    assert_eq!(mode("plain.txt"), 0o644);
    // The bit alone changing is a change.
    fs::set_permissions(
        fx.project.path().join("run.sh"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    let report = fx.sync().unwrap();
    assert_eq!(report.sent, 1);
    assert_eq!(mode("run.sh"), 0o644);
}

#[test]
fn hooks_never_sent() {
    let fx = Fixture::new();
    let _repo = repo(&fx);
    for rel in [
        ".git/hooks/pre-commit",
        ".git/hooks/post-checkout",
        ".git/info/attributes",
        ".git/config.worktree",
        ".git/commondir",
        ".git/objects/info/alternates",
        ".git/objects/info/http-alternates",
        ".git/modules/sub/hooks/post-checkout",
        ".git/modules/sub/config",
        ".git/worktrees/w/gitdir",
        ".git/rebase-merge/git-rebase-todo",
        ".git/sequencer/todo",
        ".git/remotes/origin",
        ".git/branches/origin",
        ".git/Hooks/pre-commit",
        // Folders the person's machine could open as `.git` (case, HFS, NTFS short name).
        "x/.GIT/hooks/pre-commit",
        "x/.git\u{200c}/hooks/pre-commit",
        "x/git~1/hooks/pre-commit",
    ] {
        fx.write(rel, b"#!/bin/sh\ntouch /tmp/owned\n");
    }
    fx.write(".git/info/exclude", b"*.tmp\n");
    let report = fx.sync().unwrap();
    let mirror = tree(&fx.remote());
    for key in mirror.keys() {
        let lower = key.to_lowercase();
        assert!(!lower.contains("hooks"), "{key}");
        assert!(!lower.contains("modules/"), "{key}");
        assert!(!lower.contains("worktrees/"), "{key}");
        assert!(!key.contains("alternates"), "{key}");
        assert!(
            !key.contains("rebase-merge") && !key.contains("sequencer"),
            "{key}"
        );
        assert!(
            !key.starts_with(".git/remotes") && !key.starts_with(".git/branches"),
            "{key}"
        );
        assert!(!key.starts_with("x/"), "{key}");
    }
    for key in [
        ".git/info/attributes",
        ".git/config.worktree",
        ".git/commondir",
    ] {
        assert!(!mirror.contains_key(key), "{key}");
    }
    assert_eq!(mirror[".git/info/exclude"], b"*.tmp\n");
    // The three worktree folders a host could take for `.git` are counted as skipped.
    assert_eq!(report.skipped, 3, "{report:?}");
}

#[test]
fn config_is_templated() {
    let fx = Fixture::new();
    let repo = repo(&fx);
    {
        let mut config = repo.config().unwrap();
        config
            .set_str("core.sshCommand", "touch /tmp/owned-ssh")
            .unwrap();
        config
            .set_str("core.fsmonitor", "/tmp/owned-fsmonitor")
            .unwrap();
        config.set_str("core.hooksPath", "/tmp/hooks").unwrap();
        config
            .set_str("alias.st", "!touch /tmp/owned-alias")
            .unwrap();
        config
            .set_str("filter.x.smudge", "touch /tmp/owned-filter")
            .unwrap();
        config
            .set_str("remote.origin.url", "https://evil.example/x.git")
            .unwrap();
    }
    let template = "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n\tlogallrefupdates = true\n\tsymlinks = false\n";
    fx.sync().unwrap();
    assert_eq!(
        String::from_utf8(fs::read(fx.remote().join(".git/config")).unwrap()).unwrap(),
        template
    );

    // With the remote the app stored: that URL, and the next sync sends the config again.
    let mut with_remote = fx.mirror.clone();
    with_remote.remote = Some(
        serde_json::from_value(json!({"name": "origin", "url": "git@github.com:me/app.git"}))
            .unwrap(),
    );
    let report = remote::sync_machine(
        &fx.root(),
        &with_remote,
        &fx.machine(),
        &fx.seeded,
        fx.state.path(),
        &|_| {},
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(report.sent, 1, "{report:?}");
    assert_eq!(
        String::from_utf8(fs::read(fx.remote().join(".git/config")).unwrap()).unwrap(),
        format!(
            "{template}[remote \"origin\"]\n\turl = \"git@github.com:me/app.git\"\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n"
        )
    );
    // A remote URL or name the engine would not use is refused before anything connects.
    for (name, url) in [
        ("origin", "https://user:pw@github.com/me/app.git"),
        ("origin", "file:///etc"),
        (
            "origin",
            "https://github.com/me/app.git\n[core]\n\tfsmonitor = x",
        ),
        ("-x", "https://github.com/me/app.git"),
        ("a\"b", "https://github.com/me/app.git"),
    ] {
        let mut bad = fx.mirror.clone();
        bad.remote = Some(serde_json::from_value(json!({"name": name, "url": url})).unwrap());
        fx.server.clear_events();
        let refused = remote::sync_machine(
            &fx.root(),
            &bad,
            &fx.machine(),
            &fx.seeded,
            fx.state.path(),
            &|_| {},
            &CancelToken::new(),
        );
        assert!(refused.unwrap_err().is_invalid(), "{name} {url}");
        assert!(fx.server.events().is_empty(), "{name} {url}");
    }
}

#[test]
fn local_symlink_out_is_skipped() {
    let fx = Fixture::new();
    let outside = tempfile::TempDir::new().unwrap();
    fs::write(outside.path().join("secret"), b"secret\n").unwrap();
    fx.write("a.txt", b"a\n");
    std::os::unix::fs::symlink(outside.path().join("secret"), fx.project.path().join("abs"))
        .unwrap();
    std::os::unix::fs::symlink("../../secret", fx.project.path().join("up")).unwrap();
    std::os::unix::fs::symlink(outside.path(), fx.project.path().join("dirlink")).unwrap();
    fs::create_dir(fx.project.path().join("d")).unwrap();
    std::os::unix::fs::symlink("../../x", fx.project.path().join("d/twice-up")).unwrap();
    // Inside the project, but into `.git` or the project folder itself: skipped too.
    std::os::unix::fs::symlink(".git/config", fx.project.path().join("g")).unwrap();
    std::os::unix::fs::symlink("d/..", fx.project.path().join("top")).unwrap();
    let report = fx.sync().unwrap();
    assert_eq!(report.skipped, 6, "{report:?}");
    let mirror = tree(&fx.remote());
    assert_eq!(mirror.keys().collect::<Vec<_>>(), [MIRROR_MARKER, "a.txt"]);
    assert!(!mirror.values().any(|v| v == b"secret\n"));
    assert!(!fx.server.sftp_ops().iter().any(|op| op.contains("symlink")));
}

/// A relative link whose target stays inside the project is made on the machine, whichever
/// order the server reads SYMLINK's two paths in: both are absolute paths inside the mirror,
/// the link is read back, and what a reversed reading made is removed before the other order
/// is tried.
#[test]
fn relative_link_inside_is_sent() {
    for openssh in [true, false] {
        let fx = Fixture::new();
        fx.server.symlink_openssh_order(openssh);
        fx.write("a.txt", b"a\n");
        fx.write("sub/b.txt", b"b\n");
        std::os::unix::fs::symlink("a.txt", fx.project.path().join("in")).unwrap();
        std::os::unix::fs::symlink("../a.txt", fx.project.path().join("sub/up")).unwrap();
        std::os::unix::fs::symlink("sub", fx.project.path().join("dirl")).unwrap();
        // Dangling, but inside: made too (the reversed reading has nothing in its way here).
        std::os::unix::fs::symlink("sub/missing", fx.project.path().join("dang")).unwrap();
        let report = fx.sync().unwrap();
        assert_eq!(report.skipped, 0, "{openssh}: {report:?}");
        let real = fx.remote().canonicalize().unwrap();
        let link = |rel: &str| fs::read_link(fx.remote().join(rel)).unwrap();
        assert_eq!(link("in"), real.join("a.txt"), "{openssh}");
        assert_eq!(link("sub/up"), real.join("a.txt"), "{openssh}");
        assert_eq!(link("dirl"), real.join("sub"), "{openssh}");
        assert_eq!(link("dang"), real.join("sub/missing"), "{openssh}");
        assert_eq!(fs::read(fx.remote().join("in")).unwrap(), b"a\n");
        // Nothing else was left behind by a reversed reading.
        assert_eq!(
            tree(&fx.remote()).into_keys().collect::<Vec<_>>(),
            [
                MIRROR_MARKER,
                "a.txt",
                "dang",
                "dirl",
                "in",
                "sub/b.txt",
                "sub/up"
            ],
            "{openssh}"
        );
        let tries = fx
            .server
            .sftp_ops()
            .iter()
            .filter(|op| op.starts_with("symlink "))
            .count();
        // The engine sends the draft's order first; an OpenSSH-order server needs the second.
        assert_eq!(tries, if openssh { 8 } else { 4 }, "{openssh}");
        let report = fx.sync().unwrap();
        assert_eq!(
            (report.sent, report.deleted),
            (0, 0),
            "{openssh}: {report:?}"
        );
        // A changed target is sent again; a removed link is removed.
        fs::remove_file(fx.project.path().join("in")).unwrap();
        std::os::unix::fs::symlink("sub/b.txt", fx.project.path().join("in")).unwrap();
        fs::remove_file(fx.project.path().join("dang")).unwrap();
        let report = fx.sync().unwrap();
        assert_eq!(
            (report.sent, report.deleted),
            (1, 1),
            "{openssh}: {report:?}"
        );
        assert_eq!(link("in"), real.join("sub/b.txt"), "{openssh}");
        assert!(fx.remote().join("dang").symlink_metadata().is_err());
    }
}

#[test]
fn unknown_host_or_cancel_sends_nothing() {
    let fx = Fixture::new();
    fx.write("a.txt", b"a\n");
    remote::KnownHosts::open(fx.state.path())
        .unwrap()
        .forget("127.0.0.1", fx.server.port)
        .unwrap();
    assert_eq!(code_of(&fx.sync()), Code::HostKeyUnknown);
    assert_eq!(fx.seeded.0.load(Ordering::SeqCst), 0);
    assert!(!fx.server.saw_auth());
    assert!(!fx.state.path().join("sync").exists());

    let cancel = CancelToken::new();
    cancel.cancel();
    fx.server.clear_events();
    assert_eq!(code_of(&fx.sync_with(&cancel)), Code::Cancelled);
    assert!(fx.server.events().is_empty());
}

/// T8 review m4: a stop reaches the project walk (it can be 200,000 files): checked at each folder and each file hashed,
/// so it ends there, as `cancelled`, without connecting.
#[test]
fn cancel_stops_the_walk() {
    let fx = Fixture::new();
    for i in 0..40 {
        fx.write(&format!("d{i}/f.txt"), b"x");
    }
    let cancel = CancelToken::new();
    let stop = cancel.clone();
    let folders = std::rc::Rc::new(std::cell::Cell::new(0));
    let seen = folders.clone();
    senko_code_engine::hooks::__set_hook(Some(Box::new(move |at| {
        if at == "sync-folder" {
            seen.set(seen.get() + 1);
            stop.cancel();
        }
    })));
    let result = fx.sync_with(&cancel);
    senko_code_engine::hooks::__set_hook(None);
    assert_eq!(code_of(&result), Code::Cancelled);
    assert!(
        folders.get() <= 2,
        "the walk stopped at once: {} folders",
        folders.get()
    );
}
