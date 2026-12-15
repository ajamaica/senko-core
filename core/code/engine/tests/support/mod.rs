//! Temporary repositories for the git tests: a project folder with a repository made by
//! `git2::Repository::init` (branch `main`), its trash folder, and helpers that write files and
//! commit with libgit2 directly, so the code under test is never used to set a test up.
#![allow(dead_code, unsafe_code)]

pub mod git_server;

use git2::{Repository, RepositoryInitOptions, Signature};
use senko_code_engine::workspace::Workspace;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Once,
};

/// What the bridge's `git_setup` does before the first git call: no git configuration outside
/// the repository is read (the person's `~/.gitconfig` must not change what a test sees).
pub fn isolate() {
    static ONCE: Once = Once::new();
    // SAFETY: inside `Once`, before any test of this binary touches libgit2 (every fixture
    // calls this first), so no other libgit2 call runs while the globals change.
    ONCE.call_once(|| unsafe {
        for level in [
            git2::ConfigLevel::System,
            git2::ConfigLevel::XDG,
            git2::ConfigLevel::Global,
            git2::ConfigLevel::ProgramData,
        ] {
            git2::opts::set_search_path(level, "").unwrap();
        }
    });
}

pub struct Fixture {
    pub dir: tempfile::TempDir,
    /// The project folder, canonical.
    pub root: PathBuf,
    pub repo: Repository,
}

/// A project folder holding a fresh repository on `main`, with no commits.
pub fn repo() -> Fixture {
    isolate();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    fs::create_dir(&root).unwrap();
    fs::create_dir(dir.path().join("trash")).unwrap();
    let root = root.canonicalize().unwrap();
    let mut opts = RepositoryInitOptions::new();
    opts.initial_head("main");
    let repo = Repository::init_opts(&root, &opts).unwrap();
    Fixture { dir, root, repo }
}

/// A project folder that is not a repository.
pub fn plain() -> Fixture {
    isolate();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    fs::create_dir(&root).unwrap();
    fs::create_dir(dir.path().join("trash")).unwrap();
    let root = root.canonicalize().unwrap();
    // A repository opened somewhere else, only so the fixture has one to hold.
    let repo = Repository::init(dir.path().join("elsewhere")).unwrap();
    Fixture { dir, root, repo }
}

impl Fixture {
    pub fn workspace(&self) -> Workspace {
        Workspace::open(self.root.clone(), self.dir.path().join("trash")).unwrap()
    }

    pub fn write(&self, rel: &str, bytes: impl AsRef<[u8]>) {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
    }

    pub fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.root.join(rel)).unwrap()
    }

    /// Stages every file and commits on HEAD as "Test <test@example.com>".
    pub fn commit_all(&self, message: &str) -> git2::Oid {
        let mut index = self.repo.index().unwrap();
        index
            .add_all(["*"], git2::IndexAddOption::DEFAULT, None)
            .unwrap();
        index.update_all(["*"], None).unwrap();
        index.write().unwrap();
        let tree = self.repo.find_tree(index.write_tree().unwrap()).unwrap();
        let sig = Signature::now("Test", "test@example.com").unwrap();
        let parent = self.repo.head().ok().and_then(|h| h.peel_to_commit().ok());
        let parents: Vec<&git2::Commit> = parent.iter().collect();
        self.repo
            .commit(Some("HEAD"), &sig, &sig, message, &tree, &parents)
            .unwrap()
    }

    /// Makes branch `name` at HEAD without switching to it.
    pub fn branch(&self, name: &str) {
        let head = self.repo.head().unwrap().peel_to_commit().unwrap();
        self.repo.branch(name, &head, false).unwrap();
    }

    /// Switches HEAD and the files to `name` (a forced checkout: test setup only).
    pub fn switch(&self, name: &str) {
        let refname = format!("refs/heads/{name}");
        let tree = self.repo.revparse_single(&refname).unwrap();
        let mut opts = git2::build::CheckoutBuilder::new();
        opts.force();
        self.repo.checkout_tree(&tree, Some(&mut opts)).unwrap();
        self.repo.set_head(&refname).unwrap();
    }

    pub fn git_dir(&self) -> &Path {
        self.repo.path()
    }

    /// Writes a tree object byte for byte, so it can hold names libgit2's builders refuse
    /// (`.git`, `..`). `entries`: (mode, name, id), any order.
    pub fn raw_tree(&self, entries: &[(u32, &[u8], git2::Oid)]) -> git2::Oid {
        let mut entries = entries.to_vec();
        entries.sort_by(|a, b| a.1.cmp(b.1));
        let mut bytes = Vec::new();
        for (mode, name, id) in entries {
            bytes.extend_from_slice(format!("{mode:o} ").as_bytes());
            bytes.extend_from_slice(name);
            bytes.push(0);
            bytes.extend_from_slice(id.as_bytes());
        }
        self.repo
            .odb()
            .unwrap()
            .write(git2::ObjectType::Tree, &bytes)
            .unwrap()
    }

    /// The entries of HEAD's tree, for building a raw tree on top of it.
    pub fn head_entries(&self) -> Vec<(u32, Vec<u8>, git2::Oid)> {
        let tree = self.repo.head().unwrap().peel_to_tree().unwrap();
        tree.iter()
            .map(|e| (e.filemode() as u32, e.name_bytes().to_vec(), e.id()))
            .collect()
    }

    /// A commit of `tree` on HEAD, pointed to by `refname` (HEAD itself is not moved).
    pub fn commit_tree(&self, refname: &str, tree: git2::Oid, message: &str) -> git2::Oid {
        let tree = self.repo.find_tree(tree).unwrap();
        let sig = Signature::now("Test", "test@example.com").unwrap();
        let head = self.repo.head().unwrap().peel_to_commit().unwrap();
        let oid = self
            .repo
            .commit(None, &sig, &sig, message, &tree, &[&head])
            .unwrap();
        self.repo.reference(refname, oid, true, message).unwrap();
        oid
    }
}
