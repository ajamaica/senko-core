//! Git over SSH: libgit2's smart protocol carried on an exec channel of the engine's own russh
//! connection (`client`), never an `ssh` program, an agent, a config file or a key on disk.
//!
//! The remote URL is the host's (`ssh://user@host[:port]/path` or `user@host:path`), checked
//! here: the user and host by the build machines' rules, the path refused when it holds a
//! quote, `!`, `%`, a control character or starts with `-` (it goes on the machine's command
//! line as `git-upload-pack '<path>'`, single-quoted, and a leading `-` would be an option).
//!
//! How the blocking libgit2 calls drive the async client: the engine's operation (fetch, push,
//! clone) connects first, on its own thread, with a current-thread runtime made for it
//! (`Link::open`): host key checked against the pins, then the seed asked of the provider, then
//! public-key authentication. Only an authenticated `Link` is lent to libgit2, through a
//! thread-local set for the length of the operation (`Link::lend`); the transport factory
//! (`ssh_transport`, registered by the bridge for `ssh://`, which libgit2 also uses for
//! scp-like URLs) takes it from there, so a URL libgit2 reaches any other way gets no transport
//! and connects nowhere. libgit2 calls the subtransport and its stream on that same thread;
//! each read and write is one `block_on` on the runtime, bounded by the stall timeout and
//! watching the stop flag, which also drives russh's session task (keepalives, window
//! changes). A failure inside the stream is kept on the `Link` and reported instead of
//! libgit2's own text. The connection is closed and the runtime ended when the operation ends.

use super::client::{self, Session, Timeouts, connect_user, network, within};
use super::{KnownHosts, check_user, host_name};
use crate::git::Credentials;
use crate::progress::CancelToken;
use crate::workspace::{Code, Error};
use git2::transport::{Service, SmartSubtransport, SmartSubtransportStream, Transport};
use std::cell::RefCell;
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

/// The URL scheme the bridge registers `ssh_transport` for.
pub const SSH_SCHEME: &str = "ssh";
/// Longest repository path in an SSH remote.
pub const MAX_SSH_PATH_BYTES: usize = 1024;
const DEFAULT_PORT: u16 = 22;

/// An SSH remote, checked: who to connect as, where, and the path as it goes on the command
/// line (between single quotes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SshTarget {
    pub(crate) user: String,
    /// Lowercase, no final dot, IPv6 without brackets (`host_name`).
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) path: String,
}

fn bad_remote() -> Error {
    Error::refused(
        Code::BadRemote,
        "only ssh://user@host[:port]/path or user@host:path SSH remotes with a plain path are used",
    )
}

/// `None` when `url` is not an SSH remote at all (another scheme, or a path); otherwise the
/// checked target or `badRemote`. SSH forms: `ssh://user@host[:port]/path` (a path starting
/// `/~` is home-relative, as git reads it) and git's scp-like `user@host:path` (a `:` before
/// any `/`; `user@[v6]:path`). A user name is always needed: none is taken from anywhere else.
pub(crate) fn ssh_remote(url: &str) -> Option<Result<SshTarget, Error>> {
    if let Some(rest) = url.strip_prefix("ssh://") {
        return Some(ssh_form(rest));
    }
    if url.contains("://") {
        return None;
    }
    let colon = match url.find("@[") {
        Some(at) => {
            let close = at + url[at..].find(']')?;
            (url.as_bytes().get(close + 1) == Some(&b':')).then_some(close + 1)?
        }
        None => url.find(':')?,
    };
    if url[..colon].contains('/') {
        // A local path with a colon later on: not SSH (and refused as a remote elsewhere).
        return None;
    }
    let (authority, path) = (&url[..colon], &url[colon + 1..]);
    Some(target(authority, None, path))
}

fn ssh_form(rest: &str) -> Result<SshTarget, Error> {
    let slash = rest.find('/').ok_or_else(bad_remote)?;
    let (authority, path) = rest.split_at(slash);
    // `ssh://host/~/repo` is `~/repo` on the machine, as git sends it.
    let path = if path.starts_with("/~") {
        &path[1..]
    } else {
        path
    };
    let (user_host, port) = split_port(authority)?;
    target(user_host, port, path)
}

/// `user@host[:port]` → `user@host` and the port; an IPv6 host needs its brackets.
fn split_port(authority: &str) -> Result<(&str, Option<u16>), Error> {
    let host = &authority[authority.rfind('@').map_or(0, |at| at + 1)..];
    let port = if host.starts_with('[') {
        let close = host.find(']').ok_or_else(bad_remote)?;
        match &host[close + 1..] {
            "" => None,
            rest => Some(rest.strip_prefix(':').ok_or_else(bad_remote)?),
        }
    } else {
        match host.split(':').count() {
            1 => None,
            2 => host.split_once(':').map(|(_, port)| port),
            _ => return Err(bad_remote()),
        }
    };
    let Some(port) = port else {
        return Ok((authority, None));
    };
    let number: u16 =
        (!port.is_empty() && port.len() <= 5 && port.bytes().all(|b| b.is_ascii_digit()))
            .then(|| port.parse().ok())
            .flatten()
            .filter(|&p| p > 0)
            .ok_or_else(bad_remote)?;
    Ok((&authority[..authority.len() - port.len() - 1], Some(number)))
}

/// `user@host` (exactly one `@`), the port (22 when none) and the path, each checked.
fn target(authority: &str, port: Option<u16>, path: &str) -> Result<SshTarget, Error> {
    let (user, host) = authority.split_once('@').ok_or_else(bad_remote)?;
    if host.contains('@') {
        return Err(bad_remote());
    }
    check_user(user).map_err(|_| bad_remote())?;
    let host = host_name(host).map_err(|_| bad_remote())?;
    check_path(path)?;
    Ok(SshTarget {
        user: user.to_string(),
        host,
        port: port.unwrap_or(DEFAULT_PORT),
        path: path.to_string(),
    })
}

/// The path goes between single quotes on the machine's command line: no quote (it would end
/// them), no `!` (history expansion in csh-family login shells, even inside quotes), no `%`
/// (never decoded, so shown = run), no control character or space, no backslash, and no
/// leading `-` (an option to `git-upload-pack`; nor `~-`, a user name like an option). Not
/// empty, not only `/` and `~`.
fn check_path(path: &str) -> Result<(), Error> {
    let refused = path.is_empty()
        || path.len() > MAX_SSH_PATH_BYTES
        || path.starts_with('-')
        || path.starts_with("~-")
        || path
            .trim_start_matches(['/', '~'])
            .trim_matches('/')
            .is_empty()
        || path.chars().any(|c| {
            c.is_control() || c.is_whitespace() || matches!(c, '\'' | '!' | '%' | '\\' | '\0')
        });
    if refused { Err(bad_remote()) } else { Ok(()) }
}

/// The command a service runs on the machine.
pub(crate) fn command(push: bool, path: &str) -> String {
    let program = if push {
        "git-receive-pack"
    } else {
        "git-upload-pack"
    };
    format!("{program} '{path}'")
}

/// One authenticated connection for one git operation, lent to libgit2 while it runs.
pub(crate) struct Link {
    /// The URL libgit2 was given; the transport serves only that one.
    url: String,
    target: SshTarget,
    /// `git-receive-pack` (a push) or `git-upload-pack` (fetch, clone).
    push: bool,
    cancel: CancelToken,
    /// What went wrong inside the stream, reported instead of libgit2's text.
    failure: Mutex<Option<Error>>,
    session: Session,
    runtime: tokio::runtime::Runtime,
}

thread_local! {
    static LENT: RefCell<Option<Arc<Link>>> = const { RefCell::new(None) };
}

/// While alive, libgit2 on this thread may use the link; dropping it takes it back.
pub(crate) struct Lent;

impl Drop for Lent {
    fn drop(&mut self) {
        LENT.with(|lent| lent.borrow_mut().take());
    }
}

impl Link {
    /// Connects to `target` with the pins in `state` (`notConfigured` without one): the host
    /// key is checked before anything else is sent (`hostKeyUnknown`/`hostKeyChanged`, with
    /// their details, and the seed is never asked), then the device key authenticates
    /// (`auth`). `network`, `cancelled`, `io` (the pins cannot be read) otherwise.
    pub(crate) fn open(
        url: &str,
        target: &SshTarget,
        push: bool,
        credentials: &dyn Credentials,
        state: Option<&Path>,
        cancel: &CancelToken,
    ) -> Result<Arc<Link>, Error> {
        let state = state.ok_or_else(|| {
            Error::refused(
                Code::NotConfigured,
                "SSH remotes need SE_CONFIGURE's stateDir, where host keys are pinned",
            )
        })?;
        let hosts = KnownHosts::open(state)?;
        let runtime = client::runtime()?;
        let connected = runtime.block_on(connect_user(
            &target.host,
            target.port,
            &target.user,
            credentials,
            &hosts,
            cancel,
            Timeouts::default(),
        ));
        match connected {
            Ok(session) => Ok(Arc::new(Link {
                url: url.to_string(),
                target: target.clone(),
                push,
                cancel: cancel.clone(),
                failure: Mutex::new(None),
                session,
                runtime,
            })),
            Err(e) => {
                // A name lookup still blocked in the system resolver is left to finish alone.
                runtime.shutdown_background();
                Err(e)
            }
        }
    }

    /// Lends the link to libgit2 on this thread until the guard is dropped.
    pub(crate) fn lend(self: &Arc<Self>) -> Lent {
        LENT.with(|lent| *lent.borrow_mut() = Some(self.clone()));
        Lent
    }

    /// The first failure inside the stream, if any (taken).
    pub(crate) fn failure(&self) -> Option<Error> {
        self.failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    fn record(&self, e: Error) {
        let mut failure = self.failure.lock().unwrap_or_else(PoisonError::into_inner);
        if failure.is_none() {
            *failure = Some(e);
        }
    }

    /// Ends the connection (politely, a second at most) and the runtime. Call once libgit2 is
    /// done with it (the remote dropped and the guard gone); otherwise it ends when the last
    /// holder lets go.
    pub(crate) fn close(link: Arc<Link>) {
        if let Ok(link) = Arc::try_unwrap(link) {
            let Link {
                session, runtime, ..
            } = link;
            runtime.block_on(session.close());
            runtime.shutdown_background();
        }
    }
}

/// libgit2's transport for `ssh://` (and scp-like) URLs, which the bridge registers. It serves
/// only the link the engine's own operation lent on this thread, for exactly the URL it
/// checked; anything else gets an error and connects nowhere.
pub fn ssh_transport(remote: &git2::Remote<'_>) -> Result<Transport, git2::Error> {
    let link = LENT
        .with(|lent| lent.borrow().clone())
        .ok_or_else(|| git2::Error::from_str("SSH remotes are reached only by the engine"))?;
    if remote.url().ok() != Some(link.url.as_str()) {
        return Err(git2::Error::from_str(
            "not the SSH remote the engine checked",
        ));
    }
    Transport::smart(remote, false, Subtransport { link })
}

struct Subtransport {
    link: Arc<Link>,
}

impl SmartSubtransport for Subtransport {
    fn action(
        &self,
        url: &str,
        action: Service,
    ) -> Result<Box<dyn SmartSubtransportStream>, git2::Error> {
        let link = &self.link;
        let push = matches!(action, Service::ReceivePackLs | Service::ReceivePack);
        if url != link.url || push != link.push {
            return Err(git2::Error::from_str(
                "not the SSH service the engine started",
            ));
        }
        let command = command(push, &link.target.path);
        let channel = link
            .runtime
            .block_on(link.session.open_exec(&command, &link.cancel))
            .map_err(|e| {
                link.record(e);
                git2::Error::from_str("the SSH channel could not be opened")
            })?;
        Ok(Box::new(Stream {
            link: link.clone(),
            stream: Some(channel.into_stream()),
            read_any: false,
        }))
    }

    fn close(&self) -> Result<(), git2::Error> {
        Ok(())
    }
}

/// The command's stdin and stdout. Its stderr (the machine's own messages) is dropped.
struct Stream {
    link: Arc<Link>,
    /// Always there until the stream is dropped (see `Drop`).
    stream: Option<russh::ChannelStream<russh::client::Msg>>,
    /// Whether the command sent anything yet: a command that ends without a byte found no
    /// repository it would serve.
    read_any: bool,
}

impl Drop for Stream {
    fn drop(&mut self) {
        // The channel closes itself on drop with a task on the runtime: inside it, so the
        // close goes out the next time the runtime runs (at the latest when the link closes).
        let _inside = self.link.runtime.enter();
        self.stream.take();
    }
}

fn broken() -> io::Error {
    io::Error::other("the SSH connection failed")
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Stream {
            link,
            stream,
            read_any,
        } = self;
        let stream = stream.as_mut().ok_or_else(broken)?;
        let read = link.runtime.block_on(within(
            async { stream.read(buf).await.map_err(|_| network()) },
            link.session.stall(),
            &link.cancel,
        ));
        match read {
            Ok(0) if !*read_any && !buf.is_empty() => {
                link.record(Error::refused(
                    Code::NotFound,
                    "no repository at that path on the remote, or the remote refused it",
                ));
                Ok(0)
            }
            Ok(n) => {
                *read_any |= n > 0;
                Ok(n)
            }
            Err(e) => {
                link.record(e);
                Err(broken())
            }
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let Stream { link, stream, .. } = self;
        let stream = stream.as_mut().ok_or_else(broken)?;
        let written = link.runtime.block_on(within(
            async {
                stream.write_all(buf).await.map_err(|_| network())?;
                stream.flush().await.map_err(|_| network())
            },
            link.session.stall(),
            &link.cancel,
        ));
        match written {
            Ok(()) => Ok(buf.len()),
            Err(e) => {
                link.record(e);
                Err(broken())
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(url: &str) -> SshTarget {
        ssh_remote(url)
            .unwrap_or_else(|| panic!("{url}: not SSH"))
            .unwrap_or_else(|e| panic!("{url}: {e}"))
    }

    #[test]
    fn ssh_urls_and_their_commands() {
        let t = parsed("git@github.com:o/r.git");
        assert_eq!(
            (t.user.as_str(), t.host.as_str(), t.port),
            ("git", "github.com", 22)
        );
        assert_eq!(command(false, &t.path), "git-upload-pack 'o/r.git'");
        let t = parsed("ssh://git@GitHub.com.:2222/o/r.git");
        assert_eq!((t.host.as_str(), t.port), ("github.com", 2222));
        assert_eq!(command(true, &t.path), "git-receive-pack '/o/r.git'");
        assert_eq!(parsed("ssh://git@h/~/r.git").path, "~/r.git");
        assert_eq!(parsed("ssh://git@h/~me/r.git").path, "~me/r.git");
        let t = parsed("git@[::1]:r.git");
        assert_eq!((t.host.as_str(), t.path.as_str()), ("::1", "r.git"));
        let t = parsed("ssh://git@[fe80::1]:2200/r.git");
        assert_eq!((t.host.as_str(), t.port), ("fe80::1", 2200));
        for not_ssh in [
            "https://github.com/o/r.git",
            "file:///x",
            "/a/b:c",
            "plain",
            "",
        ] {
            assert!(ssh_remote(not_ssh).is_none(), "{not_ssh}");
        }
        for bad in [
            "git@h:-x",
            "git@h:~-x",
            "ssh://git@h/~-x",
            "git@h:a'b",
            "git@h:a!b",
            "git@h:a%20b",
            "git@h:",
            "git@h:/",
            "git@h:~/",
            "h:r.git",
            "ssh://h/r.git",
            "ssh://-l@h/r.git",
            "ssh://a@b@h/r.git",
            "ssh://git@h:22",
            "ssh://git@fe80::1:22/r.git",
            "ssh://git@h:/r.git",
            "ssh://git@h:123456/r.git",
        ] {
            assert_eq!(
                ssh_remote(bad).map(|r| r.map_err(|e| e.code())),
                Some(Err(Code::BadRemote)),
                "{bad}"
            );
        }
    }
}
