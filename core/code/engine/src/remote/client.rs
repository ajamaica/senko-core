//! The SSH connection to a build machine. In order, with nothing skipped:
//! 1. TCP to the machine, then the SSH version exchange and key exchange, all within
//!    `CONNECT_TIMEOUT_MS`, while at most `MAX_HANDSHAKE_BYTES` are read from it.
//! 2. The host key is checked against the pin (`KnownHosts::check`) inside the key exchange
//!    (`Handler::check_server_key`). Unknown or changed: the connection ends there, with the
//!    fingerprints, before any authentication request and before the device key is even made.
//! 3. Only then is the seed asked of the credential provider; the key signs one `publickey`
//!    request and is dropped. No other method is ever tried (no password, no keyboard-interactive).
//! 4. Each later step (a channel, a command's output) gets `STALL_TIMEOUT_MS` of silence at
//!    most; keepalives every `KEEPALIVE_SECS` find a machine that went away.
//!
//! Everything is async on a current-thread `tokio` runtime that the caller makes per job
//! (`runtime()`) and drives with `block_on`; russh's session task runs only while the caller is
//! inside `block_on`. Every wait also watches the job's stop flag (`CancelToken`), every 50 ms.

use super::{Machine, key, known_hosts::KnownHosts};
use crate::git::Credentials;
use crate::progress::CancelToken;
use crate::workspace::{Code, Error};
use russh::ChannelMsg;
use russh::client::{self, Handle, Msg};
use russh::keys::{PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use serde::Serialize;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// From the first TCP packet to a checked host key.
pub const CONNECT_TIMEOUT_MS: u64 = 15_000;
/// A keepalive after this much silence from the machine; three unanswered end the connection.
pub const KEEPALIVE_SECS: u64 = 15;
/// Longest silence in any later step: authentication, opening a channel, a command's output.
pub const STALL_TIMEOUT_MS: u64 = 30_000;
/// Most bytes read from the machine before authentication succeeds (version line, key
/// exchange, authentication answers take a few KiB).
pub const MAX_HANDSHAKE_BYTES: u64 = 256 << 10;
/// Most output kept from each command of the connection test.
pub const MAX_TEST_OUTPUT_BYTES: usize = 4096;
/// Longest command `exec` sends.
pub(crate) const MAX_COMMAND_BYTES: usize = 64 << 10;
/// Longest `uname` line kept.
const MAX_UNAME_BYTES: usize = 512;
const CANCEL_POLL: Duration = Duration::from_millis(50);

/// The two limits on waiting (tests shorten them; the app uses the defaults).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    pub connect: Duration,
    pub stall: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Timeouts {
            connect: Duration::from_millis(CONNECT_TIMEOUT_MS),
            stall: Duration::from_millis(STALL_TIMEOUT_MS),
        }
    }
}

/// The runtime one job runs its SSH work on: current-thread, with IO and timers. Drive it with
/// `block_on` from the job's own thread.
pub fn runtime() -> Result<tokio::runtime::Runtime, Error> {
    tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .map_err(|_| Error::Io("the SSH runtime could not start".into()))
}

pub(crate) fn network() -> Error {
    Error::refused(
        Code::Network,
        "the build machine could not be reached, or the connection failed",
    )
}

fn cancelled() -> Error {
    Error::refused(Code::Cancelled, "cancelled")
}

fn not_accepted() -> Error {
    Error::refused(
        Code::Auth,
        "the build machine did not accept this device's key",
    )
}

/// `work`, unless `limit` passes first (`network`) or the stop flag is set (`cancelled`).
pub(crate) async fn within<T>(
    work: impl Future<Output = Result<T, Error>>,
    limit: Duration,
    cancel: &CancelToken,
) -> Result<T, Error> {
    if cancel.is_cancelled() {
        return Err(cancelled());
    }
    let deadline = tokio::time::sleep(limit);
    let mut tick = tokio::time::interval(CANCEL_POLL);
    tokio::pin!(work, deadline);
    loop {
        tokio::select! {
            done = &mut work => return done,
            _ = &mut deadline => return Err(network()),
            _ = tick.tick() => if cancel.is_cancelled() { return Err(cancelled()) },
        }
    }
}

/// What the machine may still send before authentication: counted down by `Capped`, lifted
/// once authentication succeeds.
#[derive(Default)]
struct Budget {
    read: AtomicU64,
    lifted: AtomicBool,
}

/// The TCP stream with the handshake's read budget on it.
struct Capped<S> {
    inner: S,
    budget: Arc<Budget>,
}

impl<S: AsyncRead + Unpin> AsyncRead for Capped<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let polled = Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = polled {
            let n = (buf.filled().len() - before) as u64;
            let total = self.budget.read.fetch_add(n, Ordering::SeqCst) + n;
            if total > MAX_HANDSHAKE_BYTES && !self.budget.lifted.load(Ordering::SeqCst) {
                // The bytes past the budget are never handed on.
                buf.set_filled(before);
                return Poll::Ready(Err(io::Error::other("the handshake is too large")));
            }
        }
        polled
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Capped<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// russh's side of the connection: it checks the host key against the pin and records why it
/// refused one, so the caller reports `hostKeyUnknown`/`hostKeyChanged` rather than `network`.
pub struct Client {
    host: String,
    port: u16,
    hosts: KnownHosts,
    verdict: Arc<Mutex<Option<Error>>>,
}

impl client::Handler for Client {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        // A host certificate is pinned by the key it certifies; its CA is not trusted.
        let key = match server_key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
            PublicKeyOrCertificate::Certificate(cert) => PublicKey::from(cert.public_key().clone()),
        };
        match self.hosts.check(&self.host, self.port, &key) {
            Ok(()) => Ok(true),
            Err(refusal) => {
                *self.verdict.lock().unwrap_or_else(|e| e.into_inner()) = Some(refusal);
                Ok(false)
            }
        }
    }
}

/// An authenticated connection to a build machine. Dropping it ends the connection.
pub struct Session {
    handle: Handle<Client>,
    timeouts: Timeouts,
}

/// One command's output: the first `max_output` bytes of each stream, and its exit status
/// (`None` when it ended by a signal or the machine sent none).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Exec {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit: Option<u32>,
    /// Some output was past `max_output` and dropped.
    pub truncated: bool,
}

/// `SE_SSH_TEST`'s answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TestResult {
    /// The machine's `uname -a` line (control characters dropped, at most 512 bytes).
    pub uname: String,
    /// The work folder as an absolute path on the machine (`~/` resolved with its `$HOME`).
    pub work_folder: String,
}

/// `connect_with` with the default timeouts.
pub async fn connect(
    machine: &Machine,
    creds: &dyn Credentials,
    hosts: &KnownHosts,
    cancel: &CancelToken,
) -> Result<Session, Error> {
    connect_with(machine, creds, hosts, cancel, Timeouts::default()).await
}

/// Connects to `machine`, checks its host key against `hosts` and authenticates with the
/// device key. Failures: `badRequest` (the machine), `hostKeyUnknown`/`hostKeyChanged` (with
/// their details; nothing was sent past the key exchange and the seed was not asked for),
/// `auth` (no seed, or the key was not accepted), `network` (unreachable, timed out, too much
/// or malformed data), `cancelled`.
pub async fn connect_with(
    machine: &Machine,
    creds: &dyn Credentials,
    hosts: &KnownHosts,
    cancel: &CancelToken,
    timeouts: Timeouts,
) -> Result<Session, Error> {
    machine.check()?;
    let host = machine.host_name()?;
    connect_user(
        &host,
        machine.port,
        &machine.user,
        creds,
        hosts,
        cancel,
        timeouts,
    )
    .await
}

/// `connect_with` for a host, port and user already checked (`host` normalized by
/// `host_name`): the build machines' connection, and git over SSH's (`git_transport`).
pub(crate) async fn connect_user(
    host: &str,
    port: u16,
    user: &str,
    creds: &dyn Credentials,
    hosts: &KnownHosts,
    cancel: &CancelToken,
    timeouts: Timeouts,
) -> Result<Session, Error> {
    let host = host.to_string();
    let verdict = Arc::new(Mutex::new(None));
    let budget = Arc::new(Budget::default());
    let config = Arc::new(client::Config {
        keepalive_interval: Some(Duration::from_secs(KEEPALIVE_SECS)),
        keepalive_max: 3,
        nodelay: true,
        ..Default::default()
    });
    let handler = Client {
        host: host.clone(),
        port,
        hosts: hosts.clone(),
        verdict: verdict.clone(),
    };
    let handshake = async {
        let stream = match host.parse::<std::net::IpAddr>() {
            Ok(ip) => tokio::net::TcpStream::connect((ip, port)).await,
            Err(_) => tokio::net::TcpStream::connect((host.as_str(), port)).await,
        }
        .map_err(|_| network())?;
        let stream = Capped {
            inner: stream,
            budget: budget.clone(),
        };
        client::connect_stream(config, stream, handler)
            .await
            .map_err(|_| {
                verdict
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
                    .unwrap_or_else(network)
            })
    };
    let mut handle = within(handshake, timeouts.connect, cancel).await?;
    // The host key passed: only now is the device key made, for this one request.
    let key = PrivateKeyWithHashAlg::new(Arc::new(key::device_key(creds)?), None);
    let user = user.to_string();
    let auth = within(
        async {
            handle
                .authenticate_publickey(user, key)
                .await
                .map_err(|_| network())
        },
        timeouts.stall,
        cancel,
    )
    .await?;
    if !auth.success() {
        return Err(not_accepted());
    }
    budget.lifted.store(true, Ordering::SeqCst);
    Ok(Session { handle, timeouts })
}

impl Session {
    /// The longest silence any later step waits for.
    pub(crate) fn stall(&self) -> Duration {
        self.timeouts.stall
    }

    /// Opens a session channel and starts `command` on it (the machine's login shell runs it).
    /// For callers that stream: read with `Channel::wait`, write with `Channel::data`, or turn
    /// it into a byte stream with `Channel::into_stream`. `badRequest` for a command with a NUL
    /// byte or over 64 KiB; `invalid` when the machine refuses to run it.
    pub async fn open_exec(
        &self,
        command: &str,
        cancel: &CancelToken,
    ) -> Result<russh::Channel<Msg>, Error> {
        if command.is_empty() || command.len() > MAX_COMMAND_BYTES || command.contains('\0') {
            return Err(Error::refused(
                Code::BadRequest,
                "a command is 1 byte to 64 KiB, without NUL",
            ));
        }
        let channel = within(
            async {
                self.handle
                    .channel_open_session()
                    .await
                    .map_err(|_| network())
            },
            self.timeouts.stall,
            cancel,
        )
        .await?;
        within(
            async { channel.exec(true, command).await.map_err(|_| network()) },
            self.timeouts.stall,
            cancel,
        )
        .await?;
        Ok(channel)
    }

    /// Opens a session channel, asks for a terminal (`pty-req`: `term`, `cols` x `rows`, no
    /// mode changes, no reply wanted: a machine that refuses runs the command without one) and
    /// starts `command` on it (`exec`, reply wanted: a refusal comes as `ChannelMsg::Failure`).
    /// Nothing else is asked for: no environment, no agent, no X11, no forwarding. The same
    /// checks on `command` as `open_exec`.
    pub(crate) async fn open_terminal_exec(
        &self,
        command: &str,
        term: &str,
        cols: u32,
        rows: u32,
        cancel: &CancelToken,
    ) -> Result<russh::Channel<Msg>, Error> {
        if command.is_empty() || command.len() > MAX_COMMAND_BYTES || command.contains('\0') {
            return Err(Error::refused(
                Code::BadRequest,
                "a command is 1 byte to 64 KiB, without NUL",
            ));
        }
        let channel = within(
            async {
                self.handle
                    .channel_open_session()
                    .await
                    .map_err(|_| network())
            },
            self.timeouts.stall,
            cancel,
        )
        .await?;
        within(
            async {
                channel
                    .request_pty(false, term, cols, rows, 0, 0, &[])
                    .await
                    .map_err(|_| network())
            },
            self.timeouts.stall,
            cancel,
        )
        .await?;
        // Up to here nothing was sent that starts the command: a stop is `cancelled`. From
        // here the machine may have the command, so a stop is never "nothing ran".
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
        crate::hooks::at("run-exec");
        within(
            async { channel.exec(true, command).await.map_err(|_| network()) },
            self.timeouts.stall,
            cancel,
        )
        .await
        .map_err(|e| {
            if e.code() == Code::Cancelled {
                Error::refused(
                    Code::Network,
                    "stopped while the command was starting: it may be running on the build machine",
                )
            } else {
                e
            }
        })?;
        Ok(channel)
    }

    /// Opens a session channel with the `sftp` subsystem on it (mirror sync, `sync.rs`): no
    /// command and no shell runs. `invalid` when the machine has no SFTP.
    pub(crate) async fn open_sftp(
        &self,
        cancel: &CancelToken,
    ) -> Result<russh::Channel<Msg>, Error> {
        let mut channel = within(
            async {
                self.handle
                    .channel_open_session()
                    .await
                    .map_err(|_| network())
            },
            self.timeouts.stall,
            cancel,
        )
        .await?;
        within(
            async {
                channel
                    .request_subsystem(true, "sftp")
                    .await
                    .map_err(|_| network())
            },
            self.timeouts.stall,
            cancel,
        )
        .await?;
        loop {
            let message = within(
                async { Ok(channel.wait().await) },
                self.timeouts.stall,
                cancel,
            )
            .await?;
            match message {
                Some(ChannelMsg::Success) => return Ok(channel),
                Some(ChannelMsg::Failure) => {
                    return Err(Error::refused(
                        Code::Invalid,
                        "the build machine does not offer SFTP",
                    ));
                }
                None | Some(ChannelMsg::Close) | Some(ChannelMsg::Eof) => return Err(network()),
                Some(_) => {}
            }
        }
    }

    /// Runs `command` to its end and keeps the first `max_output` bytes of its output and of
    /// its error output (the rest is read and dropped). `network` when the machine is silent
    /// for the stall timeout.
    pub async fn exec(
        &self,
        command: &str,
        max_output: usize,
        cancel: &CancelToken,
    ) -> Result<Exec, Error> {
        let mut channel = self.open_exec(command, cancel).await?;
        let mut exec = Exec::default();
        loop {
            let message = within(
                async { Ok(channel.wait().await) },
                self.timeouts.stall,
                cancel,
            )
            .await?;
            match message {
                None | Some(ChannelMsg::Close) => break,
                Some(ChannelMsg::Data { data }) => {
                    keep(&mut exec.stdout, &data, max_output, &mut exec.truncated)
                }
                Some(ChannelMsg::ExtendedData { data, ext: 1 }) => {
                    keep(&mut exec.stderr, &data, max_output, &mut exec.truncated)
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => exec.exit = Some(exit_status),
                Some(ChannelMsg::Failure) => {
                    return Err(Error::refused(
                        Code::Invalid,
                        "the build machine refused to run the command",
                    ));
                }
                Some(_) => {}
            }
        }
        let _ = channel.close().await;
        Ok(exec)
    }

    /// Ends the connection politely (at most a second).
    pub async fn close(self) {
        let _ = tokio::time::timeout(
            Duration::from_secs(1),
            self.handle
                .disconnect(russh::Disconnect::ByApplication, "", "en"),
        )
        .await;
    }

    /// The connection is gone (the machine went away, or it was closed).
    pub(crate) fn is_closed(&self) -> bool {
        self.handle.is_closed()
    }

    /// `folder` (a work folder or a mirror path: absolute, or `~/…`) as an absolute path on the
    /// machine, `~/` resolved with its `$HOME`, empty and `.` parts dropped. Lexical: no link is
    /// followed. `invalid` when the machine reports no usable home folder.
    pub(crate) async fn absolute(
        &self,
        folder: &str,
        cancel: &CancelToken,
    ) -> Result<String, Error> {
        match folder.strip_prefix("~/") {
            Some(rest) => {
                let home = self
                    .exec("printf '%s' \"$HOME\"", MAX_TEST_OUTPUT_BYTES, cancel)
                    .await?;
                let home = String::from_utf8(home.stdout)
                    .ok()
                    .filter(|h| {
                        h.starts_with('/') && h.len() <= 1024 && !h.contains(char::is_control)
                    })
                    .ok_or_else(|| {
                        Error::refused(
                            Code::Invalid,
                            "the build machine reported no usable home folder",
                        )
                    })?;
                Ok(joined(&home, rest))
            }
            None => Ok(joined("/", folder)),
        }
    }

    /// The connection test: `uname -a`, and the machine's `$HOME` for a `~/` work folder.
    async fn test(&self, machine: &Machine, cancel: &CancelToken) -> Result<TestResult, Error> {
        let refused =
            |what: &str| Error::refused(Code::Invalid, format!("the build machine {what}"));
        let uname = self.exec("uname -a", MAX_TEST_OUTPUT_BYTES, cancel).await?;
        if uname.exit != Some(0) {
            return Err(refused("could not run uname"));
        }
        let uname = shown_line(&uname.stdout);
        let work_folder = self.absolute(&machine.work_folder, cancel).await?;
        Ok(TestResult { uname, work_folder })
    }
}

fn keep(into: &mut Vec<u8>, data: &[u8], max: usize, truncated: &mut bool) {
    let room = max.saturating_sub(into.len());
    if data.len() > room {
        *truncated = true;
    }
    into.extend_from_slice(&data[..data.len().min(room)]);
}

/// The first line, trimmed, control characters dropped, at most `MAX_UNAME_BYTES`.
fn shown_line(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let line = text.lines().next().unwrap_or("").trim();
    let mut shown = String::new();
    for c in line.chars().filter(|c| !c.is_control()) {
        if shown.len() + c.len_utf8() > MAX_UNAME_BYTES {
            break;
        }
        shown.push(c);
    }
    shown
}

/// `base` and `rest` as one absolute path: no empty or `.` parts, no final slash.
fn joined(base: &str, rest: &str) -> String {
    let parts: Vec<&str> = base
        .split('/')
        .chain(rest.split('/'))
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    format!("/{}", parts.join("/"))
}

/// The connection test (`SE_SSH_TEST`), blocking: connect with the pins in `state_dir`, run
/// `uname -a`, resolve the work folder. Makes its own runtime and ends it before returning.
pub fn test_machine(
    machine: &Machine,
    creds: &dyn Credentials,
    state_dir: &std::path::Path,
    cancel: &CancelToken,
) -> Result<TestResult, Error> {
    machine.check()?;
    let hosts = KnownHosts::open(state_dir)?;
    let runtime = runtime()?;
    let result = runtime.block_on(async {
        let session = connect(machine, creds, &hosts, cancel).await?;
        let result = session.test(machine, cancel).await;
        session.close().await;
        result
    });
    // A name lookup still blocked in the system resolver is left to finish on its own.
    runtime.shutdown_background();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt as _;

    /// A machine that sends more than `MAX_HANDSHAKE_BYTES` before authentication is cut off
    /// at the first read past it; once authentication succeeded, reads are not counted against it.
    #[test]
    fn handshake_reads_are_capped() {
        let data = vec![7u8; MAX_HANDSHAKE_BYTES as usize * 2];
        runtime().unwrap().block_on(async {
            let mut capped = Capped {
                inner: &data[..],
                budget: Arc::new(Budget::default()),
            };
            let mut read = Vec::new();
            let refused = capped.read_to_end(&mut read).await;
            assert!(refused.is_err());
            assert!((read.len() as u64) <= MAX_HANDSHAKE_BYTES);

            let budget = Arc::new(Budget::default());
            budget.lifted.store(true, Ordering::SeqCst);
            let mut capped = Capped {
                inner: &data[..],
                budget,
            };
            let mut read = Vec::new();
            capped.read_to_end(&mut read).await.unwrap();
            assert_eq!(read.len(), data.len());
        });
    }

    #[test]
    fn work_folders_and_uname_lines() {
        assert_eq!(
            joined("/home/me/", "senko-builds/"),
            "/home/me/senko-builds"
        );
        assert_eq!(joined("/", "/srv//./b/"), "/srv/b");
        assert_eq!(joined("/", "/"), "/");
        assert_eq!(
            shown_line(b"Darwin x 25.0\x1b[31m\nsecond"),
            "Darwin x 25.0[31m"
        );
        assert_eq!(shown_line("a\u{7}b\n".as_bytes()), "ab");
        assert_eq!(shown_line(&[b'x'; 600]).len(), MAX_UNAME_BYTES);
    }
}
