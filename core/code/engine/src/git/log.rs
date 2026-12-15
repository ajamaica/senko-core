//! History (`git log`) and the repository's remotes.

use super::{CommitInfo, Git, MAX_LOG_LIMIT, RemoteInfo, bad_request, branch::resolve};
use crate::workspace::{Error, guard};
use git2::Sort;
use serde::Serialize;

/// How a remote's URL reaches its server. JSON: lowercase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RemoteKind {
    Https,
    Ssh,
    File,
    Other,
}

impl Git {
    /// Commits reachable from `reference` (default HEAD), newest first: `skip` of them left
    /// out, then at most `limit` (1 to `MAX_LOG_LIMIT`). Before the first commit: none.
    pub fn log(
        &self,
        reference: Option<&str>,
        skip: usize,
        limit: usize,
    ) -> Result<Vec<CommitInfo>, Error> {
        guard(|| {
            let r = self.open()?;
            if limit == 0 || limit > MAX_LOG_LIMIT {
                return Err(bad_request(format!("limit must be 1 to {MAX_LOG_LIMIT}")));
            }
            let repo = &r.repo;
            let start = match reference {
                Some(reference) => resolve(&r, reference)?.0.id(),
                None => match repo.head() {
                    Ok(head) => head.peel_to_commit().map_err(|e| r.err(e))?.id(),
                    Err(e) if e.code() == git2::ErrorCode::UnbornBranch => return Ok(Vec::new()),
                    Err(e) => return Err(r.err(e)),
                },
            };
            let mut walk = repo.revwalk().map_err(|e| r.err(e))?;
            walk.set_sorting(Sort::TOPOLOGICAL | Sort::TIME)
                .map_err(|e| r.err(e))?;
            walk.push(start).map_err(|e| r.err(e))?;
            let mut out = Vec::new();
            for oid in walk.skip(skip).take(limit) {
                let oid = oid.map_err(|e| r.err(e))?;
                let commit = repo.find_commit(oid).map_err(|e| r.err(e))?;
                let author = commit.author();
                out.push(CommitInfo {
                    oid: oid.to_string(),
                    summary: super::shown_bytes(commit.summary_bytes().unwrap_or_default()),
                    author: format!(
                        "{} <{}>",
                        super::shown_bytes(author.name_bytes()),
                        super::shown_bytes(author.email_bytes())
                    ),
                    time: author.when().seconds(),
                    parents: commit.parent_ids().map(|p| p.to_string()).collect(),
                });
            }
            Ok(out)
        })
    }

    /// The remotes in the repository's configuration, by name, with their URLs cleaned
    /// (`clean_url`). `pushurl` is never read.
    pub fn remotes(&self) -> Result<Vec<RemoteInfo>, Error> {
        guard(|| {
            let r = self.open()?;
            let names = r.repo.remotes().map_err(|e| r.err(e))?;
            let mut out = Vec::new();
            for name in names.iter().filter_map(|n| n.ok().flatten()) {
                let Ok(remote) = r.repo.find_remote(name) else {
                    continue;
                };
                let url = String::from_utf8_lossy(remote.url_bytes()).into_owned();
                let (url, host, kind) = clean_url(&url);
                out.push(RemoteInfo {
                    name: name.to_string(),
                    url,
                    host,
                    kind,
                    source: "repoConfig",
                });
            }
            out.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(out)
        })
    }
}

/// A remote URL to show: without a password (or, for `https`, any user name), a query or a
/// fragment; with its host lowercased. Also the host and the kind of URL. One that doesn't parse
/// cleanly (a port that isn't digits, an `@` left in an scp-like path) is not shown: empty, `Other`.
pub fn clean_url(url: &str) -> (String, String, RemoteKind) {
    let url = url.trim();
    if let Some((scheme, rest)) = url.split_once("://") {
        let scheme = scheme.to_ascii_lowercase();
        let kind = match scheme.as_str() {
            "https" => RemoteKind::Https,
            "ssh" | "git+ssh" | "ssh+git" => RemoteKind::Ssh,
            "file" => RemoteKind::File,
            _ => RemoteKind::Other,
        };
        if kind == RemoteKind::File {
            return (format!("file://{rest}"), String::new(), kind);
        }
        let rest = rest.split(['?', '#']).next().unwrap_or_default();
        let (authority, path) = match rest.find('/') {
            Some(at) => (&rest[..at], &rest[at..]),
            None => (rest, ""),
        };
        let (user, host_port) = match authority.rsplit_once('@') {
            Some((user, host)) => (Some(user), host),
            None => (None, authority),
        };
        let host_port = host_port.to_ascii_lowercase();
        // A port that isn't digits means the address doesn't parse cleanly (a password with a `/` in it reads as
        // one): nothing of it is shown.
        if !port_is_clean(&host_port) {
            return (String::new(), String::new(), RemoteKind::Other);
        }
        let host = host_of(&host_port);
        // An ssh user name stays (it picks the account); a password never does.
        let user = match (kind, user) {
            (RemoteKind::Ssh, Some(user)) => {
                let name = user.split(':').next().unwrap_or_default();
                (!name.is_empty()).then(|| format!("{name}@"))
            }
            _ => None,
        };
        let cleaned = format!("{scheme}://{}{host_port}{path}", user.unwrap_or_default());
        return (cleaned, host, kind);
    }
    // scp-like `user@host:path`: ssh. A local path otherwise.
    if let Some((authority, path)) = url.split_once(':')
        && !authority.contains('/')
        && !authority.is_empty()
    {
        let (user, host) = match authority.rsplit_once('@') {
            Some((user, host)) => (Some(user), host),
            None => (None, authority),
        };
        let host = host.to_ascii_lowercase();
        let user = user
            .map(|u| u.split(':').next().unwrap_or_default())
            .filter(|u| !u.is_empty())
            .map(|u| format!("{u}@"))
            .unwrap_or_default();
        let path = path.split(['?', '#']).next().unwrap_or_default();
        // `user:secret@host:path` splits at its first colon: an `@` left in the path means it didn't parse cleanly.
        if path.contains('@') {
            return (String::new(), String::new(), RemoteKind::Other);
        }
        return (format!("{user}{host}:{path}"), host, RemoteKind::Ssh);
    }
    if url.starts_with('/') {
        return (url.to_string(), String::new(), RemoteKind::File);
    }
    (String::new(), String::new(), RemoteKind::Other)
}

/// `host`, `host:port` or `[v6]:port` with the port, when there is one, all digits.
fn port_is_clean(host_port: &str) -> bool {
    let port = if let Some(rest) = host_port.strip_prefix('[') {
        match rest.split_once(']') {
            Some((_, "")) => return true,
            Some((_, after)) => match after.strip_prefix(':') {
                Some(port) => port,
                None => return false,
            },
            None => return false,
        }
    } else {
        match host_port.rsplit_once(':') {
            Some((_, port)) => port,
            None => return true,
        }
    };
    !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())
}

/// `host` of `host:port` or `[v6]:port`.
fn host_of(host_port: &str) -> String {
    if let Some(rest) = host_port.strip_prefix('[') {
        return rest.split(']').next().unwrap_or_default().to_string();
    }
    host_port.split(':').next().unwrap_or_default().to_string()
}
