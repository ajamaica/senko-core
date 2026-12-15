//! Confinement: every path the engine touches is resolved here and must stay inside the root.

use crate::workspace::{Code, Error};
use std::path::{Component, Path, PathBuf};

fn invalid(msg: &str) -> Error {
    Error::refused(Code::BadPath, msg)
}

fn escapes() -> Error {
    Error::refused(Code::Escapes, "path escapes the project")
}

/// Resolve `rel` under the canonical `root`. Absolute paths and `..` are refused; symlinks are
/// followed and the result must still start with `root`. The final component may not exist yet
/// (the deepest existing ancestor is checked instead), but a dangling symlink is refused.
pub(crate) fn resolve(root: &Path, rel: &str) -> Result<PathBuf, Error> {
    if rel.is_empty() || rel.contains('\0') {
        return Err(invalid("empty or malformed path"));
    }
    let rel_path = Path::new(rel);
    if rel_path.is_absolute() || rel_path.has_root() {
        return Err(invalid("path must be relative to the project"));
    }
    let mut parts: Vec<&std::ffi::OsStr> = Vec::new();
    for c in rel_path.components() {
        match c {
            Component::Normal(p) => parts.push(p),
            Component::CurDir => {}
            _ => return Err(escapes()),
        }
    }
    if parts.is_empty() {
        return Err(invalid("empty path"));
    }
    let mut existing = root.to_path_buf();
    for p in &parts {
        existing.push(p);
    }
    let mut tail: Vec<&std::ffi::OsStr> = Vec::new();
    let mut depth = parts.len();
    let canonical = loop {
        match existing.canonicalize() {
            Ok(c) => break c,
            Err(_) => {
                if existing.symlink_metadata().is_ok() {
                    return Err(invalid("path cannot be resolved"));
                }
                if depth == 0 {
                    return Err(invalid("path cannot be resolved"));
                }
                depth -= 1;
                tail.push(parts[depth]);
                existing.pop();
            }
        }
    };
    if !canonical.starts_with(root) {
        return Err(escapes());
    }
    let mut out = canonical;
    for p in tail.iter().rev() {
        out.push(p);
    }
    Ok(out)
}

/// Resolve `rel` for acting on the entry itself (create, rename, delete): the parent folder is
/// resolved and confined like `resolve`, and the last component is joined without following it,
/// so a symlink is renamed or deleted, never its target. The project root itself is refused.
pub(crate) fn resolve_entry(root: &Path, rel: &str) -> Result<PathBuf, Error> {
    if rel.contains('\0') {
        return Err(invalid("malformed path"));
    }
    let rel_path = Path::new(rel);
    let Some(Component::Normal(name)) = rel_path.components().next_back() else {
        return Err(invalid("path must name a file or folder in the project"));
    };
    let parent = rel_path.parent().unwrap_or(Path::new(""));
    let dir = if parent.components().all(|c| c == Component::CurDir) {
        root.to_path_buf()
    } else {
        let parent = parent.to_str().ok_or_else(|| invalid("malformed path"))?;
        resolve(root, parent)?
    };
    Ok(dir.join(name))
}

/// `abs` relative to `root` with `/` separators (`""` for the root), or `None` outside it.
pub(crate) fn rel_of(root: &Path, abs: &Path) -> Option<String> {
    let rel = abs.strip_prefix(root).ok()?;
    Some(rel.to_string_lossy().replace('\\', "/"))
}
