//! Run suggestions (`SE_RUN_SUGGEST`): commands the Run tab offers as chips, read from the
//! project's build files. Suggestions are plain data. Nothing here executes, sources or
//! evaluates anything: files are only read, never run, and a script's body never appears.
//!
//! The project folder is hostile (an agent's shell can write anything in it), so:
//! - every read goes through the working folder's no-follow reads (`git::worktree`: folders
//!   opened one by one with `O_NOFOLLOW`, the file opened `O_NOFOLLOW | O_NONBLOCK` and checked
//!   to be the regular file that was listed); a link anywhere, a pipe or a device is skipped;
//! - a file is read only up to `MAX_BUILD_FILE_BYTES`; a larger one gives no suggestion;
//! - the walk looks at most `MAX_DEPTH` folders deep and at `MAX_FOLDERS` folders, skips hidden
//!   and vendored folders (`node_modules`, `build`, `target`, `Pods`, ...), and never enters a
//!   folder whose name is not a plain word, so a path in a command is always one;
//! - every name that goes into a command (a folder, an Xcode project or scheme, an npm script)
//!   must be plain ASCII of a short allowlist of characters (no quote, `$`, backtick, `;`,
//!   `&`, `|`, backslash, glob, control, bidi or invisible character, no leading `-`), else the
//!   suggestion is skipped; Make targets come from a fixed list only;
//! - at most `MAX_SUGGESTIONS` in all.
//!
//! The host shows a suggestion before anyone taps it and the person may edit it; it is still
//! text from a project file, and runs only through the person's own Run.

use crate::git::worktree::{Found, Worktree};
use crate::workspace::Error;
use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, openat, statat};
use serde::Serialize;
use std::collections::VecDeque;
use std::io::Read;
use std::os::fd::OwnedFd;
use std::path::Path;

/// Most suggestions in one answer.
pub const MAX_SUGGESTIONS: usize = 16;
/// Largest build file read (`package.json`, `Makefile`).
pub const MAX_BUILD_FILE_BYTES: u64 = 1 << 20;
/// Folders below the root the walk looks into (`src/android/gradlew` is 2 deep).
const MAX_DEPTH: usize = 3;
/// Folders the walk looks at in all.
const MAX_FOLDERS: usize = 512;
/// Entries read from one folder.
const MAX_ENTRIES: usize = 4096;
/// Longest name that goes into a command.
const MAX_NAME_BYTES: usize = 64;
/// Shared schemes suggested per Xcode project.
const MAX_SCHEMES: usize = 4;
/// Folders never walked into: dependencies and build output.
const SKIPPED_FOLDERS: &[&str] = &[
    "node_modules",
    "build",
    "target",
    "Pods",
    "DerivedData",
    "vendor",
    "dist",
    "out",
];
/// The Make targets suggested, in this order, when the Makefile has them.
const MAKE_TARGETS: &[&str] = &["test", "check", "lint", "build"];
/// Where the person names their simulator (the suggestion needs an edit).
const SIMULATOR: &str = "<simulator>";

/// Where a suggestion runs: in the device's own runtime, or on a build machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Target {
    Device,
    Machine,
}

/// What a suggestion is, for the host's own (translated) label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    /// `xcodebuild test` of a shared scheme; `name` is the scheme.
    XcodeTest,
    /// A Gradle wrapper's `test`; `name` is its folder (`.` for the root).
    GradleTest,
    /// `cargo test` for a root `Cargo.toml`; `name` is `cargo`.
    CargoTest,
    /// `npm run <script>`; `name` is the script.
    NpmScript,
    /// `make <target>`; `name` is the target.
    MakeTarget,
}

/// One suggestion. `title` and `name` are short labels made of the same plain words as the
/// command (never prose): hosts build their translated label from `kind` and `name`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Suggestion {
    pub title: String,
    pub command: String,
    pub target: Target,
    /// The command has a placeholder the person must fill in first (`<simulator>`).
    pub needs_edit: bool,
    pub kind: Kind,
    pub name: String,
}

/// A folder or file name that may stand in a command unquoted: 1 to 64 of `A-Z a-z 0-9 . _ + -`,
/// not starting with `-` or `.`.
fn plain_word(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_BYTES
        && !name.starts_with(['-', '.'])
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
}

/// An Xcode project or scheme name: a plain word, or plain words with single spaces between
/// them (then quoted in the command).
fn plain_title(name: &str) -> bool {
    name.len() <= MAX_NAME_BYTES && !name.is_empty() && name.split(' ').all(plain_word)
}

/// An npm script name: 1 to 64 of `A-Z a-z 0-9 : . _ -`, not starting with `-` or `.`.
fn plain_script(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_BYTES
        && !name.starts_with(['-', '.'])
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'.' | b'_' | b'-'))
}

/// A path made of plain words, single-quoted when it has a space (it never has a quote).
fn shell_word(path: &str) -> String {
    if path.contains(' ') {
        format!("'{path}'")
    } else {
        path.to_string()
    }
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

/// The project folder, read without following links.
struct Tree {
    root: OwnedFd,
    files: Worktree,
}

fn dir_flags() -> OFlags {
    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

impl Tree {
    fn open(root: &Path) -> Result<Tree, Error> {
        let fd = openat(
            rustix::fs::CWD,
            root,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|e| Error::Io(format!("suggestions: {e}")))?;
        Ok(Tree {
            root: fd,
            files: Worktree::open(root)?,
        })
    }

    /// The folder at `rel` (`""`: the root), every part opened without following a link.
    fn folder(&self, rel: &str) -> Option<OwnedFd> {
        let mut at = rustix::io::dup(&self.root).ok()?;
        for part in rel.split('/').filter(|p| !p.is_empty()) {
            at = openat(&at, part, dir_flags(), Mode::empty()).ok()?;
        }
        Some(at)
    }

    /// The names in the folder at `rel` and what each is (links are links), sorted; at most
    /// `MAX_ENTRIES`, names that are not UTF-8 left out.
    fn entries(&self, rel: &str) -> Vec<(String, FileType)> {
        let Some(dir) = self.folder(rel) else {
            return Vec::new();
        };
        let Ok(mut listing) = Dir::read_from(&dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        while let Some(Ok(entry)) = listing.read() {
            if out.len() >= MAX_ENTRIES {
                break;
            }
            let Ok(name) = entry.file_name().to_str() else {
                continue;
            };
            if name == "." || name == ".." {
                continue;
            }
            if let Ok(stat) = statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW) {
                out.push((name.to_string(), FileType::from_raw_mode(stat.st_mode as _)));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// The regular file at `rel`, at most `MAX_BUILD_FILE_BYTES`; `None` for anything else (a
    /// link on the way or at the end, a pipe, a folder, a larger file, an error).
    fn read(&self, rel: &str) -> Option<Vec<u8>> {
        let Ok(Found::File(file, stat)) = self.files.read_now(rel) else {
            return None;
        };
        if stat.st_size as u64 > MAX_BUILD_FILE_BYTES {
            return None;
        }
        let mut bytes = Vec::new();
        file.take(MAX_BUILD_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        (bytes.len() as u64 <= MAX_BUILD_FILE_BYTES).then_some(bytes)
    }

    fn is_file(&self, rel: &str) -> bool {
        matches!(self.files.read_now(rel), Ok(Found::File(..)))
    }
}

/// The suggestions for the project at `root` (its canonical root), in this order: Xcode
/// shared schemes, Gradle wrappers (folders walked breadth first, sorted), `cargo test`, npm
/// scripts, Make targets. `[]` when there is nothing to suggest. Fails only when the root
/// cannot be opened (`io`).
pub fn suggest(root: &Path) -> Result<Vec<Suggestion>, Error> {
    let tree = Tree::open(root)?;
    let mut xcode = Vec::new();
    let mut gradle = Vec::new();
    let mut queue = VecDeque::from([(String::new(), 0usize)]);
    let mut visited = 0;
    while let Some((rel, depth)) = queue.pop_front() {
        visited += 1;
        if visited > MAX_FOLDERS {
            break;
        }
        for (name, kind) in tree.entries(&rel) {
            match kind {
                FileType::RegularFile if name == "gradlew" => gradle.push(gradle_test(&rel)),
                FileType::Directory => {
                    if let Some(stem) = name.strip_suffix(".xcodeproj") {
                        if plain_title(stem) {
                            xcode.extend(xcode_tests(&tree, &join(&rel, &name)));
                        }
                    } else if depth < MAX_DEPTH
                        && plain_word(&name)
                        && !SKIPPED_FOLDERS.contains(&name.as_str())
                        && !name.ends_with(".xcworkspace")
                    {
                        queue.push_back((join(&rel, &name), depth + 1));
                    }
                }
                _ => {}
            }
        }
    }
    let mut all = xcode;
    all.extend(gradle);
    if tree.is_file("Cargo.toml") {
        all.push(Suggestion {
            title: "cargo test".into(),
            command: "cargo test".into(),
            target: Target::Device,
            needs_edit: false,
            kind: Kind::CargoTest,
            name: "cargo".into(),
        });
    }
    all.extend(npm_scripts(&tree));
    all.extend(make_targets(&tree));
    all.truncate(MAX_SUGGESTIONS);
    Ok(all)
}

fn gradle_test(folder: &str) -> Suggestion {
    let command = if folder.is_empty() {
        "./gradlew test".to_string()
    } else {
        format!("./{folder}/gradlew -p {folder} test")
    };
    Suggestion {
        title: command.clone(),
        command,
        target: Target::Machine,
        needs_edit: false,
        kind: Kind::GradleTest,
        name: if folder.is_empty() {
            ".".into()
        } else {
            folder.into()
        },
    }
}

/// `xcodebuild test` for each shared scheme of the project at `project` (its
/// `xcshareddata/xcschemes/*.xcscheme`, the scheme being the file's name).
fn xcode_tests(tree: &Tree, project: &str) -> Vec<Suggestion> {
    let schemes = join(project, "xcshareddata/xcschemes");
    tree.entries(&schemes)
        .into_iter()
        .filter(|(_, kind)| *kind == FileType::RegularFile)
        .filter_map(|(name, _)| name.strip_suffix(".xcscheme").map(str::to_string))
        .filter(|scheme| plain_title(scheme))
        .take(MAX_SCHEMES)
        .map(|scheme| Suggestion {
            title: format!("xcodebuild test -scheme {}", shell_word(&scheme)),
            command: format!(
                "xcodebuild test -project {} -scheme {} -destination 'platform=iOS Simulator,name={SIMULATOR}'",
                shell_word(project),
                shell_word(&scheme)
            ),
            target: Target::Machine,
            needs_edit: true,
            kind: Kind::XcodeTest,
            name: scheme,
        })
        .collect()
}

/// `npm run <script>` for each script of the root `package.json` with a plain name.
fn npm_scripts(tree: &Tree) -> Vec<Suggestion> {
    let Some(bytes) = tree.read("package.json") else {
        return Vec::new();
    };
    let Ok(manifest) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Vec::new();
    };
    let Some(scripts) = manifest.get("scripts").and_then(|s| s.as_object()) else {
        return Vec::new();
    };
    scripts
        .iter()
        .filter(|(name, body)| body.is_string() && plain_script(name))
        .take(MAX_SUGGESTIONS)
        .map(|(name, _)| {
            let command = format!("npm run {name}");
            Suggestion {
                title: command.clone(),
                command,
                target: Target::Device,
                needs_edit: false,
                kind: Kind::NpmScript,
                name: name.clone(),
            }
        })
        .collect()
}

/// `make <target>` for each of `MAKE_TARGETS` the root `Makefile` defines: a line that starts
/// with the target and `:` (not `:=`, an assignment).
fn make_targets(tree: &Tree) -> Vec<Suggestion> {
    let Some(bytes) = tree.read("Makefile") else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let defined = |target: &str| {
        text.lines().any(|line| {
            line.strip_prefix(target)
                .and_then(|rest| rest.strip_prefix(':'))
                .is_some_and(|rest| !rest.starts_with('='))
        })
    };
    MAKE_TARGETS
        .iter()
        .filter(|target| defined(target))
        .map(|target| {
            let command = format!("make {target}");
            Suggestion {
                title: command.clone(),
                command,
                target: Target::Device,
                needs_edit: false,
                kind: Kind::MakeTarget,
                name: (*target).into(),
            }
        })
        .collect()
}
