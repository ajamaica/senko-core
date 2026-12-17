//! Filesystem confinement for one session view (a Code project's agent shell).
//!
//! The host sets it when it creates the session; it lives with the view's mount namespace,
//! so every process of the session (children included) shares it and no guest call can
//! change or drop it. Every guest path is resolved first (symlinks, `..`, `/proc/self/fd`,
//! relative to the cwd) and then classified by the longest root that contains it:
//!
//! - `Write`: anything may change. Device inodes (null, zero, full, random, urandom) also
//!   take data writes from anywhere.
//! - `Read`: visible, read-only. Paths under no root are this too.
//! - `Hidden`: no access at all (EACCES), not even a lookup. A hidden directory that leads to
//!   a visible root (`/var/senko` above the project) can still be passed through and looked
//!   up, but not listed.
//!
//! Mutations (create, write, truncate, unlink, rename and link at both ends, mkdir/rmdir,
//! symlink, chmod/chown/utimes) need `Write`, checked on the resolved path for path calls and
//! on every name of the inode for descriptor calls, so a hard link, an old descriptor or a
//! rename can't carry a write outside the roots. Reads refuse an inode with any name in a
//! hidden root, so a hard link can't carry a read either. No confinement set: nothing here
//! runs, and the view behaves exactly as before.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reach {
    Write,
    Read,
    Hidden,
}

/// The roots of one confined view, as guest paths. Built by the host, checked here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Confinement {
    roots: Vec<(String, Reach)>,
    /// Inside writable roots, a repository's configuration, hooks, info and `objects/info` (and
    /// its `.git` name itself) are read-only (`git_rule`).
    protect_git: bool,
}

/// How a path under a writable root touches a git repository's trusted files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Git {
    /// The `.git` entry itself (a directory, or a `gitdir:` file or link): it can be made as a
    /// directory (`git init`), never as a file or link, and never removed, renamed or replaced.
    Name,
    /// `config`, `hooks/**`, `info/**`, `objects/info/**` of a repository, a submodule's
    /// (`modules/**`) or a worktree's (`worktrees/<name>/`, also its `config.worktree`,
    /// `commondir`, `gitdir`): read-only.
    Inside,
}

/// A name as a case-insensitive host folder compares it (APFS folds case, Kelvin sign, long s
/// and the Latin ligatures U+FB00–U+FB06 included), so `.GIT/Hooks` is `.git/hooks` and `conﬁg`
/// is `config`. Not a full folding table: inside a git directory any non-ASCII name where a
/// trusted one could sit is protected anyway (`trusted_name`), which is the real guard.
fn fold(part: &str) -> String {
    let mut folded = String::with_capacity(part.len());
    for c in part.chars() {
        match c {
            '\u{17f}' => folded.push('s'),
            '\u{fb00}' => folded.push_str("ff"),
            '\u{fb01}' => folded.push_str("fi"),
            '\u{fb02}' => folded.push_str("fl"),
            '\u{fb03}' => folded.push_str("ffi"),
            '\u{fb04}' => folded.push_str("ffl"),
            '\u{fb05}' | '\u{fb06}' => folded.push_str("st"),
            c => folded.extend(c.to_lowercase()),
        }
    }
    folded
}

/// Whether `part`, at a place in a git directory where git reads a trusted name, may be one on
/// the host volume: one of `names` once folded, or any name with a non-ASCII character (a host
/// volume's folding and normalization can make one of those any of the trusted names).
fn trusted_name(part: &str, names: &[&str]) -> bool {
    !part.is_ascii() || names.contains(&fold(part).as_str())
}

/// The git rule for `parts`, a path's components below its writable root. The `.git` name is
/// compared folded only: no non-ASCII name folds to `.git` (Unicode full case folding maps no
/// non-ASCII character to `.`, `g`, `i` or `t`, with or without canonical decomposition; see
/// `no_non_ascii_name_folds_to_dot_git`).
pub(crate) fn git_rule(parts: &[&str]) -> Option<Git> {
    let mut found = None;
    for (at, part) in parts.iter().enumerate() {
        if fold(part) != ".git" {
            continue;
        }
        if at + 1 == parts.len() {
            found = found.or(Some(Git::Name));
        } else if git_dir_protects(&parts[at + 1..]) {
            return Some(Git::Inside);
        }
    }
    found
}
/// Whether `rest`, a path inside a git directory, is one of its trusted files. A non-ASCII
/// name in a compared place counts as trusted (`trusted_name`); deeper names (`refs/heads/…`,
/// `objects/<xx>/…` and `objects/pack/…`, a worktree's own name) are never compared, so non-ASCII branch names still work.
fn git_dir_protects(rest: &[&str]) -> bool {
    let Some(first) = rest.first() else {
        return false;
    };
    if trusted_name(first, &["config", "config.worktree", "hooks", "info", "commondir"]) {
        return true;
    }
    match fold(first).as_str() {
        // A submodule's name can hold slashes: any later git directory part counts (this can
        // also protect a submodule's own `objects/info`, and any non-ASCII part below modules).
        "modules" => (1..rest.len()).any(|at| git_dir_protects(&rest[at..])),
        "worktrees" => rest.len() > 2 && (git_dir_protects(&rest[2..]) || trusted_name(rest[2], &["gitdir"])),
        // `objects/info/alternates` and `http-alternates` send a host git to another object
        // store: `objects/info/**` is trusted. Loose objects and packs stay writable.
        "objects" => rest.get(1).is_some_and(|part| trusted_name(part, &["info"])),
        _ => false,
    }
}

const EACCES: i64 = -13;
const EROFS: i64 = -30;

fn contains(parent: &str, path: &str) -> bool {
    path == parent || path.strip_prefix(parent).is_some_and(|rest| rest.starts_with('/'))
}

impl Confinement {
    /// `writable`, `readable` and `hidden` are canonical absolute guest paths (no `.`, `..`,
    /// empty parts or trailing slash), never `/`, at most 64 in all. A path in two lists is
    /// refused. The longest root containing a path decides, so a writable project inside a
    /// hidden folder is writable for its own subtree only.
    pub fn new(writable: &[String], readable: &[String], hidden: &[String]) -> std::result::Result<Self, Error> {
        let mut roots = Vec::new();
        for (paths, reach) in [(writable, Reach::Write), (readable, Reach::Read), (hidden, Reach::Hidden)] {
            for path in paths {
                if path == "/" || !store::valid_path(path) || path.len() > 4096 || roots.iter().any(|(root, _)| root == path) {
                    return Err(Error::UnsupportedElf("invalid or duplicate confinement root"));
                }
                roots.push((path.clone(), reach));
            }
        }
        if roots.len() > 64 {
            return Err(Error::Limit("confinement roots"));
        }
        Ok(Self { roots, protect_git: false })
    }
    /// Also keep every repository's configuration, hooks, info and `objects/info` inside the
    /// writable roots read-only, and its `.git` entry in place (`Git`). The rest of `.git` stays writable.
    pub fn protecting_git(mut self) -> Self {
        self.protect_git = true;
        self
    }
    /// The git rule for `path` when it lies under a writable root and git is protected.
    pub(crate) fn git(&self, path: &str) -> Option<Git> {
        git_rule(&self.git_parts(path)?)
    }
    /// Whether `path`, under a writable root with git protected, is a `.git` entry or lies
    /// inside one (the repository's own git directory, its `modules/**` and `worktrees/*` too):
    /// no link may be made there, since a host git follows links in its git directory.
    pub(crate) fn in_git_dir(&self, path: &str) -> bool {
        self.git_parts(path).is_some_and(|parts| parts.iter().any(|part| fold(part) == ".git"))
    }
    /// `path`'s parts below its writable root, when git is protected.
    fn git_parts<'a>(&self, path: &'a str) -> Option<Vec<&'a str>> {
        if !self.protect_git {
            return None;
        }
        let root = self
            .roots
            .iter()
            .filter(|(root, _)| contains(root, path))
            .max_by_key(|(root, _)| root.len())
            .filter(|(_, reach)| *reach == Reach::Write)?;
        Some(path[root.0.len()..].split('/').filter(|part| !part.is_empty()).collect())
    }
    pub(crate) fn writable_roots(&self) -> impl Iterator<Item = &str> {
        self.roots.iter().filter(|(_, reach)| *reach == Reach::Write).map(|(root, _)| root.as_str())
    }
    pub(crate) fn reach(&self, path: &str) -> Reach {
        match self.root_reach(path) {
            Reach::Write if self.git(path).is_some() => Reach::Read,
            reach => reach,
        }
    }
    fn root_reach(&self, path: &str) -> Reach {
        self.roots
            .iter()
            .filter(|(root, _)| contains(root, path))
            .max_by_key(|(root, _)| root.len())
            .map_or(Reach::Read, |(_, reach)| *reach)
    }
    /// A hidden directory on the way to a root that isn't hidden.
    fn passage(&self, path: &str) -> bool {
        self.roots.iter().any(|(root, reach)| *reach != Reach::Hidden && root != path && contains(path, root))
    }
    pub(crate) fn visible(&self, path: &str) -> bool {
        self.reach(path) != Reach::Hidden || self.passage(path)
    }
    /// `path` is a root, or a root that isn't writable lies below it: removing or renaming
    /// `path` would remove or move that root.
    fn protects(&self, path: &str) -> bool {
        self.git(path).is_some() || self.roots.iter().any(|(root, reach)| root == path || *reach != Reach::Write && contains(path, root))
    }
}

impl Rootfs {
    pub(super) fn confinement(&self) -> Option<&Confinement> {
        self.mounts.policies.get(&self.mounts.active).map(|policy| &**policy)
    }
    /// Host-only: confine the active namespace. Once set, it stays for the view's lifetime.
    pub(crate) fn confine_namespace(&mut self, confinement: Confinement) -> std::result::Result<(), Error> {
        let namespace = self.mounts.active;
        if namespace == 0 || self.mounts.policies.contains_key(&namespace) {
            return Err(Error::UnsupportedElf("confinement needs a session view of its own, set once"));
        }
        for root in confinement.writable_roots() {
            let canonical = self.resolve("/", root, true, false).ok().filter(|resolved| resolved == root);
            let id = canonical.and_then(|_| self.names.get(self.physical(root).as_ref()).copied());
            if !id.is_some_and(|id| matches!(self.nodes[id].contents, Contents::Dir)) {
                return Err(Error::UnsupportedElf("a writable confinement root must be a canonical directory"));
            }
        }
        self.mounts.policies.insert(namespace, Rc::new(confinement));
        Ok(())
    }
    /// In `resolve`: every step and the result must be visible.
    pub(crate) fn ensure_visible(&self, path: &str) -> Result<()> {
        match self.confinement() {
            Some(policy) if !policy.visible(path) => Err(EACCES),
            _ => Ok(()),
        }
    }
    /// A path a call would create, remove, rename or link.
    pub(crate) fn ensure_confined_path_writable(&self, path: &str) -> Result<()> {
        let Some(policy) = self.confinement() else {
            return Ok(());
        };
        match policy.reach(path) {
            Reach::Write => Ok(()),
            _ if policy.visible(path) => Err(EROFS),
            _ => Err(EACCES),
        }
    }
    /// A path a call would create as a directory (`dir`) or another entry: writable, except that
    /// a repository's `.git` may be made as a directory (`git init`), never as a file or link.
    pub(super) fn ensure_confined_creatable(&self, path: &str, dir: bool) -> Result<()> {
        match self.confinement() {
            Some(policy) if dir && policy.git(path) == Some(Git::Name) && policy.root_reach(path) == Reach::Write => Ok(()),
            _ => self.ensure_confined_path_writable(path),
        }
    }
    /// A link (symlink) a call would make at `path`, by creating, hard-linking or moving it:
    /// refused inside a git directory, and as a `.git` entry (`Confinement::in_git_dir`).
    pub(crate) fn ensure_confined_link_allowed(&self, path: &str) -> Result<()> {
        match self.confinement() {
            Some(policy) if policy.in_git_dir(path) => Err(EROFS),
            _ => Ok(()),
        }
    }
    /// A path unlink or rename would take away (either end of a rename): writable, not a root
    /// itself, with no protected root below it, and (a directory) holding no protected git entry.
    pub(super) fn ensure_confined_removable(&self, path: &str) -> Result<()> {
        self.ensure_confined_path_writable(path)?;
        let Some(policy) = self.confinement() else {
            return Ok(());
        };
        if policy.protect_git {
            let prefix = format!("{}/", self.physical(path));
            let held = self.names.range(prefix.clone()..).take_while(|(name, _)| name.starts_with(&prefix));
            if held.filter_map(|(name, _)| self.logical(name)).any(|name| policy.git(&name).is_some()) {
                return Err(EROFS);
            }
        }
        match self.confinement() {
            Some(policy) if policy.protects(path) => Err(EROFS),
            _ => Ok(()),
        }
    }
    /// The guest paths this view shows for inode `id`. None: it has a name this view can't see.
    fn visible_names(&self, id: usize) -> Option<Vec<String>> {
        self.names.iter().filter(|(_, node)| **node == id).map(|(path, _)| self.logical(path)).collect()
    }
    /// An inode a descriptor or path call would change. `data`: a write of file contents, which
    /// device inodes always take. An unlinked inode (no name left) belongs to no root.
    pub(super) fn ensure_confined_inode_writable(&self, id: usize, data: bool) -> Result<()> {
        let Some(policy) = self.confinement() else {
            return Ok(());
        };
        if data && self.nodes[id].device().is_some() {
            return Ok(());
        }
        match self.visible_names(id) {
            Some(names) if names.iter().all(|name| policy.reach(name) == Reach::Write) => Ok(()),
            Some(names) if names.iter().all(|name| policy.visible(name)) => Err(EROFS),
            _ => Err(EACCES),
        }
    }
    /// An inode a call would read or execute: refused when any name it has is hidden.
    pub(super) fn ensure_confined_inode_readable(&self, id: usize) -> Result<()> {
        let Some(policy) = self.confinement() else {
            return Ok(());
        };
        if matches!(self.nodes[id].contents, Contents::Dir) {
            return Ok(()); // One name only, already checked on the way in.
        }
        let hidden = self
            .names
            .iter()
            .filter(|(_, node)| **node == id)
            .filter_map(|(path, _)| self.logical(path))
            .any(|name| !policy.visible(&name));
        if hidden { Err(EACCES) } else { Ok(()) }
    }
    /// A hidden directory this view may only pass through: `stat` shows it without the count or
    /// times of what is in it.
    pub(crate) fn confined_passage(&self, id: usize) -> bool {
        self.confinement().is_some_and(|policy| self.path(id).is_ok_and(|path| policy.root_reach(&path) == Reach::Hidden))
    }
    /// Listing a directory: a hidden one can't be listed, even when it leads to a root.
    pub(super) fn ensure_confined_listable(&self, path: &str) -> Result<()> {
        match self.confinement() {
            Some(policy) if policy.reach(path) == Reach::Hidden => Err(EACCES),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SharedRootfs;

    fn paths(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }
    /// /root (hidden, with a secret), /proj (writable, inside hidden /var), /etc (read-only),
    /// /dev/null, and an ordinary view next to the confined one over the same files.
    fn views() -> (SharedRootfs, SharedRootfs) {
        let base = SharedRootfs::new(Rootfs::fixture());
        {
            let mut fs = base.borrow_mut();
            for dir in ["/root", "/var", "/var/senko", "/var/senko/proj", "/var/senko/skills", "/home", "/home/code", "/dev"] {
                fs.mkdir("/", dir, 0o755).unwrap();
            }
            for (path, text) in [("/root/.bashrc", "secret"), ("/var/senko/skills/SKILL.md", "skill"), ("/var/senko/proj/a", "a")] {
                let (id, _) = fs.open("/", path, 0x41, 0o644).unwrap();
                fs.write(id, 0, text.as_bytes()).unwrap();
            }
            fs.ensure_devices().unwrap();
        }
        let confined = base.with_mounts(&[]).unwrap();
        let policy = Confinement::new(&paths(&["/var/senko/proj", "/home/code", "/tmp"]), &[], &paths(&["/root", "/var/senko"])).unwrap();
        confined.borrow_mut().confine_namespace(policy).unwrap();
        (base, confined)
    }

    #[test]
    fn mutations_outside_the_roots_fail_with_erofs_or_eacces() {
        let (base, confined) = views();
        let mut fs = confined.borrow_mut();
        let etc = fs.lookup("/", "/etc/value", true).unwrap();
        // Create, write, truncate, open for writing.
        assert_eq!(fs.open("/", "/etc/new", 0x41, 0o644), Err(EROFS));
        assert_eq!(fs.open("/", "/root/new", 0x41, 0o644), Err(EACCES));
        assert_eq!(fs.open("/", "/etc/value", 1, 0), Err(EROFS));
        assert_eq!(fs.open("/", "/etc/value", 0x201, 0), Err(EROFS));
        assert_eq!(fs.write(etc, 0, b"x"), Err(EROFS));
        assert_eq!(fs.truncate(etc, 0), Err(EROFS));
        // mkdir, rmdir, unlink, symlink, link and rename in both directions.
        assert_eq!(fs.mkdir("/", "/etc/dir", 0o755), Err(EROFS));
        assert_eq!(fs.mkdir("/", "/var/senko/skills/x", 0o755), Err(EACCES));
        assert_eq!(fs.unlink("/", "/etc/value", false), Err(EROFS));
        assert_eq!(fs.unlink("/", "/tmp", true), Err(EROFS)); // A root's parent is outside it.
        assert_eq!(fs.symlink("/", "/var/senko/proj/a", "/etc/link"), Err(EROFS));
        assert_eq!(fs.hardlink("/", "/etc/value", "/", "/var/senko/proj/etc-value", false), Err(EROFS));
        assert_eq!(fs.hardlink("/", "/var/senko/proj/a", "/", "/etc/a", false), Err(EROFS));
        assert_eq!(fs.rename("/", "/var/senko/proj/a", "/", "/etc/a"), Err(EROFS));
        assert_eq!(fs.rename("/", "/etc/value", "/", "/var/senko/proj/value"), Err(EROFS));
        assert_eq!(fs.rename("/", "/var/senko/proj/a", "/", "/var/senko/skills/a"), Err(EACCES));
        // Metadata changes go through the inode check.
        assert_eq!(fs.ensure_writable(etc), Err(EROFS));
        let null = fs.lookup("/", "/dev/null", true).unwrap();
        assert_eq!(fs.ensure_writable(null), Err(EROFS)); // chmod /dev/null: no.
        drop(fs);
        let fs = base.borrow();
        assert_eq!(fs.file(fs.lookup("/", "/etc/value", true).unwrap()).unwrap(), b"abc");
        assert_eq!(fs.file(fs.lookup("/", "/var/senko/proj/a", true).unwrap()).unwrap(), b"a");
        assert!(fs.lookup("/", "/etc/new", true).is_err());
    }

    #[test]
    fn mutations_inside_the_roots_and_device_writes_still_work() {
        let (_base, confined) = views();
        let mut fs = confined.borrow_mut();
        let (id, _) = fs.open("/var/senko/proj", "new", 0x41, 0o644).unwrap();
        fs.write(id, 0, b"made").unwrap();
        fs.truncate(id, 2).unwrap();
        fs.ensure_writable(id).unwrap();
        fs.mkdir("/", "/var/senko/proj/dir", 0o755).unwrap();
        fs.symlink("/", "../a", "/var/senko/proj/dir/link").unwrap();
        fs.hardlink("/", "/var/senko/proj/new", "/", "/var/senko/proj/dir/hard", false).unwrap();
        fs.rename("/", "/var/senko/proj/dir", "/", "/var/senko/proj/moved").unwrap();
        fs.unlink("/", "/var/senko/proj/moved/hard", false).unwrap();
        let (home, _) = fs.open("/", "/home/code/.profile", 0x41, 0o644).unwrap();
        fs.write(home, 0, b"ok").unwrap();
        let (scratch, _) = fs.open("/", "/tmp/scratch", 0x41, 0o644).unwrap();
        fs.write(scratch, 0, b"ok").unwrap();
        // Device data writes happen at the descriptor; opening for them is what's checked here.
        let (null, _) = fs.open("/", "/dev/null", 1, 0).unwrap();
        assert_eq!(fs.ensure_data_writable(null), Ok(()));
        assert_eq!(fs.lookup("/", "/var/senko/proj/moved/link", true), fs.lookup("/", "/var/senko/proj/a", true));
    }

    #[test]
    fn hidden_roots_refuse_every_lookup_but_lead_to_their_visible_roots() {
        let (_base, confined) = views();
        let mut fs = confined.borrow_mut();
        assert_eq!(fs.lookup("/", "/root/.bashrc", true), Err(EACCES));
        assert_eq!(fs.lookup("/", "/root", true), Err(EACCES));
        assert_eq!(fs.open("/", "/root/.bashrc", 0, 0), Err(EACCES));
        assert_eq!(fs.lookup("/", "/var/senko/skills/SKILL.md", true), Err(EACCES));
        assert_eq!(fs.lookup("/root", "missing", true), Err(EACCES)); // Relative, from a cwd inside.
        assert_eq!(fs.lookup("/var/senko/proj", "../skills/SKILL.md", true), Err(EACCES));
        assert_eq!(fs.lookup("/var/senko/proj", "../../../root/.bashrc", true), Err(EACCES));
        // A link planted inside the project can't reach them either.
        fs.symlink("/", "/root/.bashrc", "/var/senko/proj/to-root").unwrap();
        fs.symlink("/", "../skills", "/var/senko/proj/to-skills").unwrap();
        assert_eq!(fs.open("/", "/var/senko/proj/to-root", 0, 0), Err(EACCES));
        assert_eq!(fs.open("/", "/var/senko/proj/to-root", 1, 0), Err(EACCES));
        assert_eq!(fs.open("/", "/var/senko/proj/to-skills/SKILL.md", 0x241, 0o644), Err(EACCES));
        // The hidden folder above the project is a passage: looked up, never listed.
        let passage = fs.lookup("/", "/var/senko", true).unwrap();
        assert_eq!(fs.entries(passage), Err(EACCES));
        let project = fs.lookup("/", "/var/senko/proj", true).unwrap();
        assert!(fs.entries(project).unwrap().iter().any(|entry| entry.2 == "a"));
        assert!(fs.lookup("/", "/etc/value", true).is_ok()); // Outside every root: readable.
    }

    #[test]
    fn hard_links_and_descriptors_cant_carry_access_out() {
        let (base, confined) = views();
        // An ordinary session links a hidden file into the project, and a project file into /etc.
        base.borrow_mut().hardlink("/", "/root/.bashrc", "/", "/var/senko/proj/bashrc", false).unwrap();
        base.borrow_mut().hardlink("/", "/var/senko/proj/a", "/", "/etc/a", false).unwrap();
        let mut fs = confined.borrow_mut();
        assert_eq!(fs.lookup("/", "/var/senko/proj/bashrc", true), Err(EACCES));
        assert_eq!(fs.open("/", "/var/senko/proj/bashrc", 0, 0), Err(EACCES));
        let a = fs.lookup("/", "/var/senko/proj/a", true).unwrap();
        assert_eq!(fs.open("/", "/var/senko/proj/a", 1, 0), Err(EROFS));
        assert_eq!(fs.write(a, 0, b"x"), Err(EROFS));
        // A descriptor opened while the file was in the project: its writes stop when it leaves.
        let (id, _) = fs.open("/", "/var/senko/proj/later", 0x42, 0o644).unwrap();
        drop(fs);
        base.borrow_mut().rename("/", "/var/senko/proj/later", "/", "/root/later").unwrap();
        let mut fs = confined.borrow_mut();
        assert_eq!(fs.write(id, 0, b"x"), Err(EACCES));
        // An unlinked file of its own stays writable (tmpfile()).
        let (gone, _) = fs.open("/", "/tmp/gone", 0x42, 0o644).unwrap();
        fs.unlink("/", "/tmp/gone", false).unwrap();
        assert_eq!(fs.write(gone, 0, b"x"), Ok(1));
        drop(fs);
        let fs = base.borrow();
        assert_eq!(fs.file(fs.lookup("/", "/root/.bashrc", true).unwrap()).unwrap(), b"secret");
        assert_eq!(fs.file(fs.lookup("/", "/var/senko/proj/a", true).unwrap()).unwrap(), b"a");
    }

    #[test]
    fn renaming_a_folder_that_holds_a_protected_root_is_refused() {
        let base = SharedRootfs::new(Rootfs::fixture());
        for dir in ["/work", "/work/a", "/work/a/keep", "/work/empty"] {
            base.borrow_mut().mkdir("/", dir, 0o755).unwrap();
        }
        let confined = base.with_mounts(&[]).unwrap();
        let policy = Confinement::new(&paths(&["/work", "/work/empty"]), &paths(&["/work/a/keep"]), &[]).unwrap();
        confined.borrow_mut().confine_namespace(policy).unwrap();
        let mut fs = confined.borrow_mut();
        fs.mkdir("/", "/work/other", 0o755).unwrap();
        assert_eq!(fs.rename("/", "/work/a", "/", "/work/b"), Err(EROFS)); // Would move /work/a/keep.
        assert_eq!(fs.rename("/", "/work/a/keep", "/", "/work/kept"), Err(EROFS));
        assert_eq!(fs.mkdir("/", "/work/a/keep/x", 0o755), Err(EROFS));
        // A root itself can't be removed, renamed or replaced.
        assert_eq!(fs.unlink("/", "/work/empty", true), Err(EROFS));
        assert_eq!(fs.rename("/", "/work/empty", "/", "/work/gone"), Err(EROFS));
        assert_eq!(fs.rename("/", "/work/other", "/", "/work/empty"), Err(EROFS));
        fs.rename("/", "/work/other", "/", "/work/renamed").unwrap();
        fs.unlink("/", "/work/renamed", true).unwrap();
    }

    #[test]
    fn confinement_is_per_view_set_once_and_checked() {
        let (base, confined) = views();
        // The ordinary view over the same files is untouched.
        {
            let mut fs = base.borrow_mut();
            assert!(fs.lookup("/", "/root/.bashrc", true).is_ok());
            let (id, _) = fs.open("/", "/etc/ordinary", 0x41, 0o644).unwrap();
            fs.write(id, 0, b"ok").unwrap();
        }
        let again = Confinement::new(&[], &[], &[]).unwrap();
        assert!(confined.borrow_mut().confine_namespace(again.clone()).is_err());
        assert!(base.borrow_mut().confine_namespace(again).is_err()); // The base view: never.
        for bad in [&["/"][..], &["relative"], &["/a/../b"], &["/a/"]] {
            assert!(Confinement::new(&paths(bad), &[], &[]).is_err());
        }
        assert!(Confinement::new(&paths(&["/a"]), &[], &paths(&["/a"])).is_err());
        // A writable root must exist as a canonical directory.
        let view = base.with_mounts(&[]).unwrap();
        base.borrow_mut().symlink("/", "/var/senko/proj", "/var/alias").unwrap();
        for root in ["/missing", "/etc/value", "/var/alias"] {
            assert!(view.borrow_mut().confine_namespace(Confinement::new(&paths(&[root]), &[], &[]).unwrap()).is_err());
        }
        drop(confined);
        assert!(base.borrow().mounts.policies.is_empty(), "a closed view drops its policy");
    }

    /// A repository in the project: /var/senko/proj/.git with hooks, config, info, objects, a
    /// submodule's git directory and a worktree's, and a nested repository under src/.
    fn git_views() -> (SharedRootfs, SharedRootfs) {
        let base = SharedRootfs::new(Rootfs::fixture());
        {
            let mut fs = base.borrow_mut();
            for dir in [
                "/var",
                "/var/proj",
                "/var/proj/.git",
                "/var/proj/.git/hooks",
                "/var/proj/.git/info",
                "/var/proj/.git/objects",
                "/var/proj/.git/modules",
                "/var/proj/.git/modules/lib",
                "/var/proj/.git/modules/lib/a",
                "/var/proj/.git/modules/lib/a/hooks",
                "/var/proj/.git/worktrees",
                "/var/proj/.git/worktrees/w",
                "/var/proj/src",
                "/var/proj/src/sub",
                "/var/proj/src/sub/.git",
                "/var/proj/other",
            ] {
                fs.mkdir("/", dir, 0o755).unwrap();
            }
            for path in [
                "/var/proj/.git/config",
                "/var/proj/.git/index",
                "/var/proj/.git/modules/lib/a/config",
                "/var/proj/.git/worktrees/w/gitdir",
            ] {
                let (id, _) = fs.open("/", path, 0x41, 0o644).unwrap();
                fs.write(id, 0, b"x").unwrap();
            }
        }
        let confined = base.with_mounts(&[]).unwrap();
        let policy = Confinement::new(&paths(&["/var/proj"]), &[], &[]).unwrap().protecting_git();
        confined.borrow_mut().confine_namespace(policy).unwrap();
        (base, confined)
    }

    #[test]
    fn git_config_hooks_and_info_are_read_only_and_the_rest_of_git_writable() {
        let (_base, confined) = git_views();
        let mut fs = confined.borrow_mut();
        for (path, flags) in [
            ("/var/proj/.git/config", 1),
            ("/var/proj/.git/config", 0x201),
            ("/var/proj/.git/hooks/pre-commit", 0x41),
            ("/var/proj/.git/info/attributes", 0x41),
            ("/var/proj/.git/modules/lib/a/config", 1),
            ("/var/proj/.git/modules/lib/a/hooks/pre-commit", 0x41),
            ("/var/proj/.git/worktrees/w/gitdir", 1),
            ("/var/proj/.git/worktrees/w/config.worktree", 0x41),
            ("/var/proj/src/sub/.git/hooks", 0x41),
        ] {
            assert_eq!(fs.open("/", path, flags, 0o755).map(|_| ()), Err(EROFS), "open {path} {flags:#x}");
        }
        let config = fs.lookup("/", "/var/proj/.git/config", true).unwrap();
        assert_eq!(fs.write(config, 0, b"[core]\n\thooksPath = ../other\n"), Err(EROFS));
        assert_eq!(fs.mkdir("/", "/var/proj/.git/hooks/sub", 0o755), Err(EROFS));
        // Spellings a case-insensitive host folder (APFS) treats as hooks and info.
        for alias in ["/var/proj/.git/Hooks", "/var/proj/.git/hoo\u{212a}s", "/var/proj/.git/hook\u{17f}", "/var/proj/.git/INFO"] {
            assert_eq!(fs.mkdir("/", alias, 0o755), Err(EROFS), "{alias}");
        }
        assert_eq!(fs.symlink("/", "../../other/hook", "/var/proj/.git/hooks/pre-commit"), Err(EROFS));
        assert_eq!(fs.hardlink("/", "/var/proj/.git/index", "/", "/var/proj/.git/hooks/pre-commit", false), Err(EROFS));
        // Renaming a folder over hooks, moving hooks away, moving or replacing .git: refused.
        assert_eq!(fs.rename("/", "/var/proj/other", "/", "/var/proj/.git/hooks"), Err(EROFS));
        assert_eq!(fs.rename("/", "/var/proj/.git/hooks", "/", "/var/proj/hooks"), Err(EROFS));
        assert_eq!(fs.rename("/", "/var/proj/.git", "/", "/var/proj/old-git"), Err(EROFS));
        assert_eq!(fs.rename("/", "/var/proj/src", "/", "/var/proj/moved"), Err(EROFS)); // Holds src/sub/.git.
        assert_eq!(fs.unlink("/", "/var/proj/.git/config", false), Err(EROFS));
        assert_eq!(fs.unlink("/", "/var/proj/src/sub/.git", true), Err(EROFS));
        // A .git made as a file or link (a gitdir: redirect) is refused; as a directory (git init) it works.
        fs.mkdir("/", "/var/proj/fresh", 0o755).unwrap();
        assert_eq!(fs.symlink("/", "../other", "/var/proj/fresh/.git"), Err(EROFS));
        assert_eq!(fs.open("/", "/var/proj/fresh/.git", 0x41, 0o644).map(|_| ()), Err(EROFS));
        assert_eq!(fs.hardlink("/", "/var/proj/.git/index", "/", "/var/proj/fresh/.git", false), Err(EROFS));
        assert_eq!(fs.rename("/", "/var/proj/other", "/", "/var/proj/fresh/.git"), Err(EROFS));
        fs.mkdir("/", "/var/proj/fresh/.git", 0o755).unwrap();
        // What commits write stays writable: the index, objects, refs, a worktree's HEAD.
        let (index, _) = fs.open("/", "/var/proj/.git/index.lock", 0x41, 0o644).unwrap();
        fs.write(index, 0, b"DIRC").unwrap();
        fs.rename("/", "/var/proj/.git/index.lock", "/", "/var/proj/.git/index").unwrap();
        fs.mkdir("/", "/var/proj/.git/objects/ab", 0o755).unwrap();
        fs.open("/", "/var/proj/.git/objects/ab/cdef", 0x41, 0o444).unwrap();
        fs.open("/", "/var/proj/.git/worktrees/w/HEAD", 0x41, 0o644).unwrap();
        fs.open("/", "/var/proj/.git/COMMIT_EDITMSG", 0x41, 0o644).unwrap();
        assert!(fs.lookup("/", "/var/proj/.git/config", true).is_ok(), "still readable");
    }

    #[test]
    fn non_ascii_names_where_git_reads_its_trusted_files_are_read_only() {
        let (base, confined) = git_views();
        {
            // Made by the host (unconfined): spellings a host volume could open as hooks and info.
            let mut fs = base.borrow_mut();
            for dir in ["/var/proj/.git/hook\u{17f}", "/var/proj/.git/\u{131}nfo", "/var/proj/.git/modules/a"] {
                fs.mkdir("/", dir, 0o755).unwrap();
            }
            fs.open("/", "/var/proj/.git/\u{131}nfo/exclude", 0x41, 0o644).unwrap();
        }
        let mut fs = confined.borrow_mut();
        fs.mkdir("/", "/var/proj/other/x", 0o755).unwrap();
        let (moved, _) = fs.open("/", "/var/proj/other/f", 0x41, 0o644).unwrap();
        fs.write(moved, 0, b"[core]\n").unwrap();
        // `conﬁg` (U+FB01) is `config` on a folding host volume; a nested repo with no config yet too.
        fs.mkdir("/", "/var/proj/sub2", 0o755).unwrap();
        fs.mkdir("/", "/var/proj/sub2/.git", 0o755).unwrap();
        for path in [
            "/var/proj/.git/con\u{fb01}g",
            "/var/proj/src/sub/.git/con\u{fb01}g",
            "/var/proj/sub2/.git/con\u{fb01}g",
            "/var/proj/.git/hook\u{17f}/x",
            "/var/proj/.git/\u{131}nfo/exclude",
            "/var/proj/.git/modules/a/con\u{fb01}g",
            "/var/proj/.git/modules/lib/a/con\u{fb01}g",
            "/var/proj/.git/modules/lib/a/hoo\u{212a}s",
            "/var/proj/.git/worktrees/w/con\u{fb01}g",
            "/var/proj/.git/worktrees/w/gitd\u{131}r",
        ] {
            assert_eq!(fs.open("/", path, 0x41, 0o644).map(|_| ()), Err(EROFS), "create {path}");
            assert_eq!(fs.open("/", path, 0x241, 0o644).map(|_| ()), Err(EROFS), "truncate {path}");
            assert_eq!(fs.rename("/", "/var/proj/other/f", "/", path), Err(EROFS), "mv f {path}");
            if fs.lookup("/", path, false).is_err() {
                // An existing name answers EEXIST first, as `.git/config` does.
                assert_eq!(fs.mkdir("/", path, 0o755), Err(EROFS), "mkdir {path}");
                assert_eq!(fs.symlink("/", "../other", path), Err(EROFS), "ln -s {path}");
            }
            assert!(fs.lookup("/", path, false).is_err() || path.ends_with("exclude"), "{path} not made");
        }
        let exclude = fs.lookup("/", "/var/proj/.git/\u{131}nfo/exclude", true).unwrap();
        assert_eq!(fs.write(exclude, 0, b"x"), Err(EROFS));
        assert_eq!(fs.rename("/", "/var/proj/.git/\u{131}nfo", "/", "/var/proj/old-info"), Err(EROFS), "rename source");
        assert_eq!(fs.rename("/", "/var/proj/other/x", "/", "/var/proj/.git/\u{131}nfo"), Err(EROFS), "replace");
        assert_eq!(fs.unlink("/", "/var/proj/.git/\u{131}nfo/exclude", false), Err(EROFS));
        assert!(fs.lookup("/", "/var/proj/.git/\u{131}nfo/exclude", true).is_ok(), "still readable");
        // Deeper names stay writable: a branch with non-ASCII letters, a worktree's own name.
        fs.mkdir("/", "/var/proj/.git/refs", 0o755).unwrap();
        fs.mkdir("/", "/var/proj/.git/refs/heads", 0o755).unwrap();
        let (branch, _) = fs.open("/", "/var/proj/.git/refs/heads/\u{fc}n\u{ef}", 0x41, 0o644).unwrap();
        fs.write(branch, 0, b"0123abcd\n").unwrap();
        fs.rename("/", "/var/proj/.git/refs/heads/\u{fc}n\u{ef}", "/", "/var/proj/.git/refs/heads/\u{e9}t\u{e9}").unwrap();
        fs.mkdir("/", "/var/proj/.git/worktrees/w\u{fc}", 0o755).unwrap();
        fs.open("/", "/var/proj/.git/worktrees/w\u{fc}/HEAD", 0x41, 0o644).unwrap();
        fs.open("/", "/var/proj/.git/COMMIT_EDITMSG", 0x241, 0o644).unwrap();
        let (index, _) = fs.open("/", "/var/proj/.git/index", 0x201, 0o644).unwrap();
        fs.write(index, 0, b"DIRC").unwrap();
    }

    /// Unicode 17 full case folding (CaseFolding.txt, status C and F) maps exactly these
    /// non-ASCII characters to ASCII only; with canonical decomposition first, no more. None
    /// of them folds to a piece of `.git` (no `g`, `i`, `t` or `.`), so no non-ASCII name is
    /// `.git` on a folding host volume, and `git_rule` needs no non-ASCII `.git` case.
    const FOLDS_TO_ASCII: [(char, &str); 11] = [
        ('\u{df}', "ss"),
        ('\u{17f}', "s"),
        ('\u{1e9e}', "ss"),
        ('\u{212a}', "k"),
        ('\u{fb00}', "ff"),
        ('\u{fb01}', "fi"),
        ('\u{fb02}', "fl"),
        ('\u{fb03}', "ffi"),
        ('\u{fb04}', "ffl"),
        ('\u{fb05}', "st"),
        ('\u{fb06}', "st"),
    ];

    #[test]
    fn no_non_ascii_name_folds_to_dot_git() {
        for (c, folded) in FOLDS_TO_ASCII {
            assert!(!".git".contains(folded), "{c:?} folds into .git");
        }
        // Every non-ASCII character Rust lowercases to ASCII is in the table.
        for c in (0x80..=0x10ffff).filter_map(char::from_u32) {
            let lower = c.to_lowercase().to_string();
            if lower.is_ascii() {
                assert!(FOLDS_TO_ASCII.iter().any(|(known, _)| *known == c), "{c:?} lowercases to {lower:?}");
            }
        }
        // fold() covers the ligatures, so its comment holds for `conﬁg`.
        assert_eq!(fold("CON\u{fb01}G"), "config");
        assert_eq!(fold("\u{fb00}\u{fb03}\u{fb04}\u{fb02}\u{fb05}\u{fb06}"), "ffffifflflstst");
        for look_alike in [".g\u{130}t", ".g\u{131}t", ".gi\u{307}t", "\u{ff0e}git", ".\u{1d420}it"] {
            assert_eq!(git_rule(&[look_alike, "config"]), None, "{look_alike}");
            assert_eq!(git_rule(&["a", look_alike]), None, "{look_alike}");
        }
        // Inside a git directory, non-ASCII where a trusted name could sit is protected.
        assert_eq!(git_rule(&[".git", "con\u{fb01}g"]), Some(Git::Inside));
        assert_eq!(git_rule(&[".git", "\u{131}nfo", "exclude"]), Some(Git::Inside));
        assert_eq!(git_rule(&[".git", "modules", "a", "b\u{e9}", "x"]), Some(Git::Inside));
        assert_eq!(git_rule(&[".git", "worktrees", "w", "conf\u{12d}g"]), Some(Git::Inside));
        assert_eq!(git_rule(&[".git", "worktrees", "w\u{fc}", "HEAD"]), None);
        assert_eq!(git_rule(&[".git", "refs", "heads", "\u{fc}n\u{ef}"]), None);
        assert_eq!(git_rule(&["n\u{e4}me", "\u{e9}t\u{e9}"]), None, "outside .git: unchanged");
    }

    /// `stage` (config, hooks/post-checkout), `wt` (commondir, gitdir, config.worktree),
    /// `mods/foo/hooks`, a harmless `objs/pack` and an empty `empty`, all outside any `.git`.
    fn plant(fs: &mut Rootfs) {
        for dir in ["/var/proj/stage", "/var/proj/stage/hooks", "/var/proj/wt", "/var/proj/mods", "/var/proj/mods/foo"] {
            fs.mkdir("/", dir, 0o755).unwrap();
        }
        for dir in ["/var/proj/mods/foo/hooks", "/var/proj/objs", "/var/proj/objs/pack", "/var/proj/empty", "/var/proj/head"] {
            fs.mkdir("/", dir, 0o755).unwrap();
        }
        for path in [
            "/var/proj/stage/config",
            "/var/proj/stage/hooks/post-checkout",
            "/var/proj/wt/commondir",
            "/var/proj/wt/gitdir",
            "/var/proj/wt/config.worktree",
            "/var/proj/objs/pack/p.pack",
            "/var/proj/head/HEAD",
        ] {
            let (id, _) = fs.open("/", path, 0x41, 0o644).unwrap();
            fs.write(id, 0, b"planted").unwrap();
        }
    }

    #[test]
    fn a_rename_cant_plant_protected_git_entries() {
        let (base, confined) = git_views();
        let mut fs = confined.borrow_mut();
        plant(&mut fs);
        for (from, to) in [
            ("/var/proj/stage", "/var/proj/.git/modules/foo"),     // config + hooks/ of a submodule
            ("/var/proj/stage", "/var/proj/.git/modules/lib/b"),   // nested submodule name
            ("/var/proj/mods", "/var/proj/.git/modules/lib/m"),    // m/foo/hooks
            ("/var/proj/wt", "/var/proj/.git/worktrees/w2"),       // commondir, gitdir, config.worktree
            ("/var/proj/stage", "/var/proj/.git/worktrees/w3"),    // a worktree's config + hooks
            ("/var/proj/mods", "/var/proj/src/sub/.git/modules"),  // becomes a nested repo's modules
            ("/var/proj/stage", "/var/proj/.git/modules/lib/a/b"), // below an existing submodule
        ] {
            assert_eq!(fs.rename("/", from, "/", to), Err(EROFS), "mv {from} {to}");
            assert_eq!(fs.rename_no_replace(from, to), Err(EROFS), "mv -n {from} {to}");
            assert!(fs.lookup("/", from, false).is_ok(), "{from} stays");
            assert!(fs.lookup("/", to, false).is_err(), "{to} not made");
        }
        // A worktrees folder made whole: moving `wts` (holding w/gitdir) to .git/worktrees.
        fs.mkdir("/", "/var/proj/fresh", 0o755).unwrap();
        fs.mkdir("/", "/var/proj/fresh/.git", 0o755).unwrap();
        fs.mkdir("/", "/var/proj/wts", 0o755).unwrap();
        fs.rename("/", "/var/proj/wt", "/", "/var/proj/wts/w").unwrap();
        assert_eq!(fs.rename("/", "/var/proj/wts", "/", "/var/proj/fresh/.git/worktrees"), Err(EROFS));
        fs.rename("/", "/var/proj/mods", "/", "/var/proj/mods2").unwrap(); // harmless renames elsewhere still work
        assert_eq!(fs.rename("/", "/var/proj/mods2", "/", "/var/proj/fresh/.git/modules"), Err(EROFS));
        // Harmless trees still move into .git: no protected name in what they hold.
        fs.rename("/", "/var/proj/empty", "/", "/var/proj/.git/modules/empty").unwrap();
        fs.rename("/", "/var/proj/objs", "/", "/var/proj/.git/modules/lib/objects").unwrap();
        fs.rename("/", "/var/proj/head", "/", "/var/proj/.git/worktrees/w4").unwrap();
        assert!(fs.lookup("/", "/var/proj/.git/modules/lib/objects/pack/p.pack", true).is_ok());
        assert!(fs.lookup("/", "/var/proj/.git/worktrees/w4/HEAD", true).is_ok());
        drop(fs);
        let fs = base.borrow();
        assert!(fs.lookup("/", "/var/proj/.git/modules/foo", true).is_err());
        assert!(fs.lookup("/", "/var/proj/.git/worktrees/w2", true).is_err());
        assert!(fs.lookup("/", "/var/proj/fresh/.git/worktrees", true).is_err());
    }

    #[test]
    fn renames_into_git_are_unchanged_without_protect_git() {
        // Confined without protect_git, and unconfined: the same renames work.
        let base = SharedRootfs::new(Rootfs::fixture());
        for dir in ["/var", "/var/proj", "/var/proj/.git", "/var/proj/.git/modules", "/var/proj/.git/worktrees"] {
            base.borrow_mut().mkdir("/", dir, 0o755).unwrap();
        }
        let view = base.with_mounts(&[]).unwrap();
        view.borrow_mut().confine_namespace(Confinement::new(&paths(&["/var/proj"]), &[], &[]).unwrap()).unwrap();
        {
            let mut fs = view.borrow_mut();
            plant(&mut fs);
            fs.rename("/", "/var/proj/stage", "/", "/var/proj/.git/modules/foo").unwrap();
            fs.rename("/", "/var/proj/wt", "/", "/var/proj/.git/worktrees/w2").unwrap();
        }
        let mut fs = base.borrow_mut();
        assert!(fs.lookup("/", "/var/proj/.git/modules/foo/hooks/post-checkout", true).is_ok());
        fs.rename("/", "/var/proj/mods", "/", "/var/proj/.git/modules/mods").unwrap();
        fs.rename("/", "/var/proj/.git/worktrees/w2", "/", "/var/proj/w2").unwrap();
    }

    /// `objects/info/alternates` and `http-alternates` point a host git at another object store
    /// (any folder on the host): `objects/info/**` is read-only, in the repository's own git
    /// directory, a submodule's and a worktree's. Loose objects and packs stay writable.
    #[test]
    fn git_objects_info_is_read_only_and_the_rest_of_objects_writable() {
        let (base, confined) = git_views();
        {
            let mut fs = base.borrow_mut();
            // Made by the host (unconfined), as `git init` and a clone make them.
            for dir in [
                "/var/proj/.git/objects/info",
                "/var/proj/.git/objects/INFO",
                "/var/proj/.git/objects/\u{131}nfo",
                "/var/proj/src/sub/.git/objects",
                "/var/proj/src/sub/.git/objects/info",
                "/var/proj/.git/modules/lib/a/objects",
                "/var/proj/.git/modules/lib/a/objects/info",
                "/var/proj/.git/worktrees/w/objects",
                "/var/proj/.git/worktrees/w/objects/info",
            ] {
                fs.mkdir("/", dir, 0o755).unwrap();
            }
            fs.open("/", "/var/proj/.git/objects/info/packs", 0x41, 0o644).unwrap();
        }
        let mut fs = confined.borrow_mut();
        fs.mkdir("/", "/var/proj/other/info", 0o755).unwrap();
        let (planted, _) = fs.open("/", "/var/proj/other/info/alternates", 0x41, 0o644).unwrap();
        fs.write(planted, 0, b"/root/elsewhere/objects\n").unwrap();
        for path in [
            "/var/proj/.git/objects/info/alternates",
            "/var/proj/.git/objects/info/http-alternates",
            "/var/proj/.git/objects/INFO/alternates",
            "/var/proj/.git/objects/\u{131}nfo/alternates",
            "/var/proj/src/sub/.git/objects/info/alternates",
            "/var/proj/.git/modules/lib/a/objects/info/alternates",
            "/var/proj/.git/worktrees/w/objects/info/alternates",
        ] {
            assert_eq!(fs.open("/", path, 0x41, 0o644).map(|_| ()), Err(EROFS), "create {path}");
            assert!(fs.lookup("/", path, false).is_err(), "{path} not made");
        }
        fs.mkdir("/", "/var/proj/sub3", 0o755).unwrap();
        fs.mkdir("/", "/var/proj/sub3/.git", 0o755).unwrap();
        fs.mkdir("/", "/var/proj/sub3/.git/objects", 0o755).unwrap();
        assert_eq!(fs.mkdir("/", "/var/proj/sub3/.git/objects/info", 0o755), Err(EROFS));
        assert_eq!(fs.symlink("/", "/root", "/var/proj/sub3/.git/objects/info"), Err(EROFS));
        // Existing info files can't be changed, removed or replaced, nor the folder moved.
        assert_eq!(fs.open("/", "/var/proj/.git/objects/info/packs", 0x201, 0).map(|_| ()), Err(EROFS));
        assert_eq!(fs.unlink("/", "/var/proj/.git/objects/info/packs", false), Err(EROFS));
        assert_eq!(fs.rename("/", "/var/proj/other/info/alternates", "/", "/var/proj/.git/objects/info/packs"), Err(EROFS));
        assert_eq!(fs.rename("/", "/var/proj/.git/objects/info", "/", "/var/proj/old-info"), Err(EROFS));
        assert_eq!(fs.rename("/", "/var/proj/.git/objects", "/", "/var/proj/old-objects"), Err(EROFS), "holds objects/info");
        // A folder holding info/alternates can't become a git directory's objects.
        fs.mkdir("/", "/var/proj/fresh", 0o755).unwrap();
        fs.mkdir("/", "/var/proj/fresh/.git", 0o755).unwrap();
        assert_eq!(fs.rename("/", "/var/proj/other", "/", "/var/proj/fresh/.git/objects"), Err(EROFS));
        assert!(fs.rename("/", "/var/proj/other", "/", "/var/proj/sub3/.git/objects/x").is_ok(), "below objects/<x>: harmless");
        fs.rename("/", "/var/proj/sub3/.git/objects/x", "/", "/var/proj/other").unwrap();
        assert!(fs.lookup("/", "/var/proj/fresh/.git/objects", false).is_err());
        assert!(fs.lookup("/", "/var/proj/.git/objects/info/packs", true).is_ok(), "still readable");
        // Loose objects, packs and their .idx files stay writable: commits still work.
        fs.mkdir("/", "/var/proj/.git/objects/ab", 0o755).unwrap();
        fs.open("/", "/var/proj/.git/objects/ab/cdef", 0x41, 0o444).unwrap();
        fs.mkdir("/", "/var/proj/.git/objects/pack", 0o755).unwrap();
        fs.open("/", "/var/proj/.git/objects/pack/p.idx", 0x41, 0o444).unwrap();
        fs.open("/", "/var/proj/.git/objects/pack/info", 0x41, 0o644).unwrap();
        fs.mkdir("/", "/var/proj/fresh/.git/objects", 0o755).unwrap();
        fs.mkdir("/", "/var/proj/fresh/.git/objects/12", 0o755).unwrap();
        // Outside a git directory, objects/info is an ordinary folder.
        fs.mkdir("/", "/var/proj/objects", 0o755).unwrap();
        fs.mkdir("/", "/var/proj/objects/info", 0o755).unwrap();
        drop(fs);
        let fs = base.borrow();
        assert!(fs.lookup("/", "/var/proj/.git/objects/info/alternates", true).is_err());
    }

    /// A host git follows links inside a git directory (`refs/heads`, `logs`, `objects/xx`) and
    /// writes through them, outside the project. No link can be made, moved or hard-linked
    /// anywhere inside a git directory, nor take the place of `.git` or a folder in it.
    #[test]
    fn links_cant_be_planted_inside_a_git_directory() {
        let (base, confined) = git_views();
        {
            let mut fs = base.borrow_mut();
            for dir in ["/var/proj/.git/refs", "/var/proj/.git/refs/heads", "/var/proj/.git/logs", "/var/proj/.git/worktrees/w/logs"] {
                fs.mkdir("/", dir, 0o755).unwrap();
            }
        }
        let mut fs = confined.borrow_mut();
        for path in [
            "/var/proj/.git/refs/heads/x",
            "/var/proj/.git/logs/HEAD",
            "/var/proj/.git/objects/ab",
            "/var/proj/.git/packed-refs",
            "/var/proj/.git/modules/lib/a/refs",
            "/var/proj/.git/worktrees/w/logs/HEAD",
            "/var/proj/src/sub/.git/refs",
        ] {
            assert_eq!(fs.symlink("/", "/root", path), Err(EROFS), "ln -s {path}");
            assert!(fs.lookup("/", path, false).is_err(), "{path} not made");
        }
        // Links outside git directories still work, and a link can be moved within them.
        fs.symlink("/", "../other", "/var/proj/link").unwrap();
        fs.mkdir("/", "/var/proj/dir", 0o755).unwrap();
        fs.symlink("/", "/root", "/var/proj/dir/inner").unwrap();
        fs.rename("/", "/var/proj/link", "/", "/var/proj/other/link").unwrap();
        // Moving a link in, or a folder holding one, is refused at every depth.
        for (from, to) in [
            ("/var/proj/other/link", "/var/proj/.git/refs/heads/main"),
            ("/var/proj/other/link", "/var/proj/.git/logs/refs"),
            ("/var/proj/dir", "/var/proj/.git/refs/heads/feature"),
            ("/var/proj/dir", "/var/proj/.git/modules/lib/a/logs"),
            ("/var/proj/dir", "/var/proj/src/sub/.git/logs"),
        ] {
            assert_eq!(fs.rename("/", from, "/", to), Err(EROFS), "mv {from} {to}");
            assert_eq!(fs.rename_no_replace(from, to), Err(EROFS), "mv -n {from} {to}");
            assert!(fs.lookup("/", to, false).is_err(), "{to} not made");
        }
        // A folder inside .git moved away can't come back as a link.
        fs.rename("/", "/var/proj/.git/logs", "/", "/var/proj/old-logs").unwrap();
        assert_eq!(fs.symlink("/", "/root", "/var/proj/.git/logs"), Err(EROFS));
        assert_eq!(fs.rename("/", "/var/proj/other/link", "/", "/var/proj/.git/logs"), Err(EROFS));
        fs.rename("/", "/var/proj/old-logs", "/", "/var/proj/.git/logs").unwrap();
        // Nor can .git itself be a link.
        fs.mkdir("/", "/var/proj/fresh", 0o755).unwrap();
        assert_eq!(fs.rename("/", "/var/proj/other/link", "/", "/var/proj/fresh/.git"), Err(EROFS));
        // A hard link of a link lands a link: refused. Of a file: as before.
        assert_eq!(fs.hardlink("/", "/var/proj/other/link", "/", "/var/proj/.git/refs/heads/h", false), Err(EROFS));
        fs.hardlink("/", "/var/proj/other/link", "/", "/var/proj/other/link2", false).unwrap();
        let (file, _) = fs.open("/", "/var/proj/other/f", 0x41, 0o644).unwrap();
        fs.write(file, 0, b"x").unwrap();
        fs.hardlink("/", "/var/proj/other/f", "/", "/var/proj/.git/refs/heads/f", false).unwrap();
        drop(fs);
        // Without protect_git, links in .git are made as before.
        let view = base.with_mounts(&[]).unwrap();
        view.borrow_mut().confine_namespace(Confinement::new(&paths(&["/var/proj"]), &[], &[]).unwrap()).unwrap();
        view.borrow_mut().symlink("/", "/root", "/var/proj/.git/refs/heads/free").unwrap();
    }

    #[test]
    fn git_rules_only_apply_when_asked_and_never_unconfined() {
        assert_eq!(git_rule(&[".git", "hooks", "x"]), Some(Git::Inside));
        assert_eq!(git_rule(&["a", ".git"]), Some(Git::Name));
        assert_eq!(git_rule(&[".git", "objects", "info", "packs"]), Some(Git::Inside));
        assert_eq!(git_rule(&[".git", "objects", "pack", "info"]), None);
        assert_eq!(git_rule(&["git", "hooks"]), None);
        assert_eq!(git_rule(&[".github", "hooks"]), None);
        let base = SharedRootfs::new(Rootfs::fixture());
        base.borrow_mut().mkdir("/", "/tmp/.git", 0o755).unwrap();
        base.borrow_mut().open("/", "/tmp/.git/config", 0x41, 0o644).unwrap();
        let view = base.with_mounts(&[]).unwrap();
        view.borrow_mut().confine_namespace(Confinement::new(&paths(&["/tmp"]), &[], &[]).unwrap()).unwrap();
        assert!(view.borrow_mut().open("/", "/tmp/.git/config", 1, 0).is_ok(), "no protect_git: writable");
        assert!(base.borrow_mut().open("/", "/tmp/.git/hooks", 0x41, 0o755).is_ok(), "unconfined: unchanged");
    }
}
