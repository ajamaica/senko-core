//! SSH servers for the remote tests, all on 127.0.0.1 and in the test's own process:
//! - `SshServer`: a `russh` server with a host key made from a seed (switchable while it runs, so a
//!   test can "reinstall" the machine), one authorized Ed25519 key (or only `password`), and
//!   `exec` that runs `/bin/sh -c <command>` in a temporary home (`SHELL` is `/bin/sh`) with stdin,
//!   stdout, stderr and the exit status carried over the channel; `signal` requests reach it. It records every authentication attempt, channel and
//!   command it sees, so a test can prove what the client did not do.
//!   With `serve_git(root)` it is a git host instead: only `git-upload-pack '<path>'` and
//!   `git-receive-pack '<path>'` run (the machine's `git upload-pack`/`git receive-pack`, no
//!   shell), on `<root>/<path>` (a leading `/` or `~/` dropped, so a URL's absolute path names a
//!   repository under the test's own folder); any other command is refused.
//!   It also serves the `sftp` subsystem (`russh-sftp`'s server half) on the real file system,
//!   as OpenSSH's `sftp-server` does: relative paths from the home folder, `open` and `stat`
//!   following links, `lstat`, `remove` and `readdir` not, `rename` refusing an existing target
//!   and `posix-rename@openssh.com` replacing it. Every SFTP request is recorded (`sftp_ops`), and
//!   `drop_after(n)` cuts each later connection once its SFTP channel has carried `n` bytes from
//!   the client (a machine that goes away mid-sync).
//!   A `pty-req` before `exec` runs the command on a real pseudo-terminal (its own session, the
//!   terminal as its controlling one, so a `^C` written to it interrupts it as on a machine);
//!   `signal` requests reach the command's process group, `window-change` resizes the terminal,
//!   and an exit by a signal is reported as `exit-signal`. `cut()` drops every connection's TCP
//!   socket at once (a machine that goes away mid-run). Requests a client should never make
//!   (`env`, agent forwarding, X11, port forwarding) are recorded, so a test can prove it made none.
//! - `SilentListener`: accepts connections and never says anything.
//! - `GarbageServer`: answers every connection with bytes that are not SSH, then holds it open.
//!
//! Nothing here talks to anything but the loopback interface. Tests only.
#![allow(dead_code, unsafe_code)]

use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::{PrivateKey, PublicKey};
use russh::server::{Auth, Handler, Msg, Session};
use russh::{Channel, ChannelId, MethodKind, MethodSet, Pty, Sig};
use russh_sftp::protocol::{
    Attrs, Data, File as SftpFile, FileAttributes, Handle, Name, OpenFlags, Packet, SftpHandle,
    SftpString, Status, StatusCode, Version,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

/// The private key a 32-byte seed makes (host keys and the client's device key in tests).
pub fn key_from_seed(seed: &[u8; 32]) -> PrivateKey {
    PrivateKey::from(Ed25519Keypair::from_seed(seed))
}

/// What the server saw, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    AuthNone(String),
    AuthPassword(String),
    AuthOffered(String),
    AuthPublicKey(String),
    ChannelOpen,
    Exec(String),
    Subsystem(String),
    /// One SFTP request: its name and paths (`open <path> <flags>`, `posix-rename <a> <b>`, ...).
    Sftp(String),
    /// `pty-req`: the terminal type, columns and rows.
    Pty(String, u32, u32),
    /// `window-change`: columns and rows.
    WindowChange(u32, u32),
    /// `signal`: its name (`INT`, `KILL`, ...).
    Signal(String),
    /// A request no client of ours should make: `env <name>`, `agent`, `x11`, `shell`,
    /// `tcpip-forward`, `direct-tcpip`, `streamlocal`.
    Unwanted(String),
}

#[derive(Clone)]
pub struct Options {
    /// The host key's seed.
    pub host_seed: [u8; 32],
    /// The client keys `auth_publickey` accepts (any user name).
    pub authorized: Vec<PublicKey>,
    /// Offer only `password` (which accepts nothing).
    pub password_only: bool,
}

struct Shared {
    host_seed: Mutex<[u8; 32]>,
    events: Mutex<Vec<Event>>,
    options: Options,
    home: PathBuf,
    /// `serve_git`'s root: only git's two pack commands run, on repositories under it.
    git_root: Mutex<Option<PathBuf>>,
    /// The git commands are accepted and then never answer (a stalled machine).
    git_stall: AtomicBool,
    /// Each later connection is cut once its SFTP channel carried this many bytes.
    drop_after: Mutex<Option<u64>>,
    /// A second handle on every connection's socket, so `cut` can end them.
    sockets: Mutex<Vec<std::net::TcpStream>>,
    /// `SYMLINK` read as OpenSSH's `sftp-server` reads it (true: the first path is the target,
    /// the second the link) or as the draft says (false: the first is the link).
    symlink_openssh_order: AtomicBool,
    /// This many next connections are closed at once, before a byte (a machine away briefly).
    refuse: AtomicUsize,
    /// `realpath` answers a relative path (an SFTP server the client can't use).
    garble_realpath: AtomicBool,
}

pub struct SshServer {
    pub port: u16,
    shared: Arc<Shared>,
    _home: tempfile::TempDir,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl SshServer {
    pub fn start(options: Options) -> SshServer {
        let home = tempfile::TempDir::new().unwrap();
        let shared = Arc::new(Shared {
            host_seed: Mutex::new(options.host_seed),
            events: Mutex::new(Vec::new()),
            options,
            home: home.path().canonicalize().unwrap(),
            git_root: Mutex::new(None),
            git_stall: AtomicBool::new(false),
            drop_after: Mutex::new(None),
            sockets: Mutex::new(Vec::new()),
            symlink_openssh_order: AtomicBool::new(true),
            refuse: AtomicUsize::new(0),
            garble_realpath: AtomicBool::new(false),
        });
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let state = shared.clone();
        let thread = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                tokio::pin!(stopped);
                loop {
                    tokio::select! {
                        _ = &mut stopped => break,
                        accepted = listener.accept() => {
                            let Ok((socket, _)) = accepted else { continue };
                            if state
                                .refuse
                                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                                .is_ok()
                            {
                                drop(socket);
                                continue;
                            }
                            let Ok(socket) = socket.into_std() else { continue };
                            if let Ok(kept) = socket.try_clone() {
                                state.sockets.lock().unwrap().push(kept);
                            }
                            let own = socket.try_clone().ok();
                            let Ok(socket) = tokio::net::TcpStream::from_std(socket) else { continue };
                            let config = Arc::new(state.config());
                            let handler = ServerHandler {
                                shared: state.clone(),
                                stdin: HashMap::new(),
                                channels: HashMap::new(),
                                sftp: HashMap::new(),
                                drop_after: *state.drop_after.lock().unwrap(),
                                own,
                                ptys: HashMap::new(),
                                running: HashMap::new(),
                                pids: HashMap::new(),
                            };
                            tokio::spawn(async move {
                                if let Ok(session) = russh::server::run_stream(config, socket, handler).await {
                                    let _ = session.await;
                                }
                            });
                        }
                    }
                }
            });
            runtime.shutdown_timeout(Duration::from_millis(200));
        });
        SshServer {
            port,
            shared,
            _home: home,
            stop: Some(stop),
            thread: Some(thread),
        }
    }

    /// From now on `realpath` answers a relative path.
    pub fn garble_realpath(&self, garble: bool) {
        self.shared.garble_realpath.store(garble, Ordering::SeqCst);
    }

    /// The next `n` connections are closed as soon as they are accepted.
    pub fn refuse_next(&self, n: usize) {
        self.shared.refuse.store(n, Ordering::SeqCst);
    }

    /// New connections get the host key of `seed` from now on.
    pub fn set_host_seed(&self, seed: [u8; 32]) {
        *self.shared.host_seed.lock().unwrap() = seed;
    }

    /// The fingerprint of the host key new connections get.
    pub fn fingerprint(&self) -> String {
        let seed = *self.shared.host_seed.lock().unwrap();
        key_from_seed(&seed)
            .public_key()
            .fingerprint(russh::keys::HashAlg::Sha256)
            .to_string()
    }

    pub fn events(&self) -> Vec<Event> {
        self.shared.events.lock().unwrap().clone()
    }

    pub fn clear_events(&self) {
        self.shared.events.lock().unwrap().clear();
    }

    /// Any authentication attempt of any kind.
    pub fn saw_auth(&self) -> bool {
        self.events().iter().any(|e| {
            matches!(
                e,
                Event::AuthNone(_)
                    | Event::AuthPassword(_)
                    | Event::AuthOffered(_)
                    | Event::AuthPublicKey(_)
            )
        })
    }

    /// The commands run, in order.
    pub fn commands(&self) -> Vec<String> {
        self.events()
            .into_iter()
            .filter_map(|e| match e {
                Event::Exec(c) => Some(c),
                _ => None,
            })
            .collect()
    }

    /// From now on only `git-upload-pack '<path>'` and `git-receive-pack '<path>'` run, on
    /// `<root>/<path>`.
    pub fn serve_git(&self, root: &Path) {
        *self.shared.git_root.lock().unwrap() = Some(root.to_path_buf());
    }

    /// The git commands are accepted, and then nothing is ever sent on their channel.
    pub fn stall_git(&self, stall: bool) {
        self.shared.git_stall.store(stall, Ordering::SeqCst);
    }

    /// From the next connection on, the connection is cut once its SFTP channel carried `bytes`
    /// bytes from the client (`None`: never).
    /// How `SYMLINK`'s two paths are read: OpenSSH's order (the default: first the target,
    /// then the link) or the draft's (first the link, then the target).
    pub fn symlink_openssh_order(&self, openssh: bool) {
        self.shared
            .symlink_openssh_order
            .store(openssh, Ordering::SeqCst);
    }

    pub fn drop_after(&self, bytes: Option<u64>) {
        *self.shared.drop_after.lock().unwrap() = bytes;
    }

    /// Ends every connection now at the TCP level (both directions shut down, no SSH
    /// disconnect, no channel close), as when a machine goes away.
    pub fn cut(&self) {
        for socket in self.shared.sockets.lock().unwrap().drain(..) {
            let _ = socket.shutdown(std::net::Shutdown::Both);
        }
    }

    /// The SFTP requests seen, in order.
    pub fn sftp_ops(&self) -> Vec<String> {
        self.events()
            .into_iter()
            .filter_map(|e| match e {
                Event::Sftp(op) => Some(op),
                _ => None,
            })
            .collect()
    }

    /// The home folder commands run in (`$HOME`).
    pub fn home(&self) -> &Path {
        &self.shared.home
    }
}

impl Drop for SshServer {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Shared {
    fn config(&self) -> russh::server::Config {
        let seed = *self.host_seed.lock().unwrap();
        let methods = if self.options.password_only {
            MethodSet::from(&[MethodKind::Password][..])
        } else {
            MethodSet::from(&[MethodKind::PublicKey][..])
        };
        russh::server::Config {
            keys: vec![key_from_seed(&seed)],
            methods,
            auth_rejection_time: Duration::from_millis(10),
            auth_rejection_time_initial: Some(Duration::from_millis(0)),
            inactivity_timeout: Some(Duration::from_secs(60)),
            ..Default::default()
        }
    }

    fn record(&self, event: Event) {
        self.events.lock().unwrap().push(event);
    }
}

struct ServerHandler {
    shared: Arc<Shared>,
    stdin: HashMap<ChannelId, mpsc::UnboundedSender<Vec<u8>>>,
    /// Session channels not yet given a command or subsystem.
    channels: HashMap<ChannelId, Channel<Msg>>,
    /// SFTP channels and the bytes each carried from the client.
    sftp: HashMap<ChannelId, u64>,
    drop_after: Option<u64>,
    /// This connection's socket, shut down by `drop_after` (the kept copies for `cut` would
    /// otherwise hold it open).
    own: Option<std::net::TcpStream>,
    /// Channels that asked for a terminal: its columns and rows.
    ptys: HashMap<ChannelId, (u32, u32)>,
    /// Commands running on a terminal: their process group and the terminal.
    running: HashMap<ChannelId, (i32, Arc<std::fs::File>)>,
    /// Commands running without a terminal: their process (`signal` reaches it).
    pids: HashMap<ChannelId, i32>,
}

impl Handler for ServerHandler {
    type Error = russh::Error;

    async fn auth_none(&mut self, user: &str) -> Result<Auth, Self::Error> {
        self.shared.record(Event::AuthNone(user.into()));
        Ok(Auth::reject())
    }

    async fn auth_password(&mut self, user: &str, _password: &str) -> Result<Auth, Self::Error> {
        self.shared.record(Event::AuthPassword(user.into()));
        Ok(Auth::reject())
    }

    async fn auth_publickey_offered(
        &mut self,
        user: &str,
        _offer: russh::server::PublicKeyOffer<'_>,
    ) -> Result<Auth, Self::Error> {
        self.shared.record(Event::AuthOffered(user.into()));
        Ok(Auth::Accept)
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: russh::server::VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        self.shared.record(Event::AuthPublicKey(user.into()));
        let known = self
            .shared
            .options
            .authorized
            .iter()
            .any(|k| k.key_data() == key.public_key.key_data());
        Ok(if known && !self.shared.options.password_only {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.shared.record(Event::ChannelOpen);
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.shared.record(Event::Subsystem(name.into()));
        match self.channels.remove(&channel) {
            Some(stream) if name == "sftp" => {
                self.sftp.insert(channel, 0);
                session.channel_success(channel)?;
                let fs = SftpFs {
                    shared: self.shared.clone(),
                    handles: HashMap::new(),
                    next: 1,
                };
                russh_sftp::server::run(stream.into_stream(), fs).await;
            }
            _ => session.channel_failure(channel)?,
        }
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let command = String::from_utf8_lossy(data).into_owned();
        self.shared.record(Event::Exec(command.clone()));
        // Its data goes to `data` below; a kept channel nobody reads would hold it up.
        self.channels.remove(&channel);
        let home = self.shared.home.clone();
        let git_root = self.shared.git_root.lock().unwrap().clone();
        if git_root.is_none()
            && let Some((cols, rows)) = self.ptys.remove(&channel)
        {
            return self.exec_on_terminal(channel, &command, cols, rows, session);
        }
        let mut process = match &git_root {
            None => {
                let mut sh = tokio::process::Command::new("/bin/sh");
                sh.arg("-c").arg(&command);
                sh
            }
            Some(root) => match git_command(root, &command) {
                Some(git) => git,
                None => {
                    session.channel_failure(channel)?;
                    return Ok(());
                }
            },
        };
        if git_root.is_some() && self.shared.git_stall.load(Ordering::SeqCst) {
            // Accepted, and then silence: no process, no data, no end.
            session.channel_success(channel)?;
            return Ok(());
        }
        let spawned = process
            .current_dir(&home)
            .env_clear()
            .env("HOME", &home)
            .env("SHELL", "/bin/sh")
            .env(
                "PATH",
                "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/usr/local/bin",
            )
            .env("LC_ALL", "C")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(_) => {
                session.channel_failure(channel)?;
                return Ok(());
            }
        };
        session.channel_success(channel)?;
        if let Some(pid) = child.id() {
            self.pids.insert(channel, pid as i32);
        }
        let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
        self.stdin.insert(channel, tx);
        let mut stdin = child.stdin.take().unwrap();
        tokio::spawn(async move {
            while let Some(bytes) = rx.recv().await {
                if stdin.write_all(&bytes).await.is_err() {
                    break;
                }
            }
            drop(stdin);
        });
        let handle = session.handle();
        let mut stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        tokio::spawn(async move {
            let out_handle = handle.clone();
            let out = tokio::spawn(async move {
                let mut buf = vec![0u8; 32 << 10];
                while let Ok(n) = stdout.read(&mut buf).await {
                    if n == 0 || out_handle.data(channel, buf[..n].to_vec()).await.is_err() {
                        break;
                    }
                }
            });
            let err_handle = handle.clone();
            let err = tokio::spawn(async move {
                let mut buf = vec![0u8; 32 << 10];
                while let Ok(n) = stderr.read(&mut buf).await {
                    if n == 0
                        || err_handle
                            .extended_data(channel, 1, buf[..n].to_vec())
                            .await
                            .is_err()
                    {
                        break;
                    }
                }
            });
            let _ = out.await;
            let _ = err.await;
            let status = child
                .wait()
                .await
                .ok()
                .and_then(|s| s.code())
                .unwrap_or(255);
            let _ = handle.exit_status_request(channel, status as u32).await;
            let _ = handle.eof(channel).await;
            let _ = handle.close(channel).await;
        });
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        if let Some(tx) = self.stdin.get(&channel) {
            let _ = tx.send(data.to_vec());
        }
        if let Some(carried) = self.sftp.get_mut(&channel) {
            *carried += data.len() as u64;
            if self.drop_after.is_some_and(|limit| *carried > limit) {
                // The machine goes away: the connection ends here, mid-request.
                if let Some(own) = &self.own {
                    let _ = own.shutdown(std::net::Shutdown::Both);
                }
                return Err(russh::Error::Disconnect);
            }
        }
        Ok(())
    }

    async fn channel_eof(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.stdin.remove(&channel);
        if self.sftp.contains_key(&channel) {
            session.close(channel)?;
        }
        Ok(())
    }

    async fn channel_close(
        &mut self,
        channel: ChannelId,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        // The command's stdin ends with the channel, so a git command waiting on it stops.
        self.stdin.remove(&channel);
        self.channels.remove(&channel);
        self.ptys.remove(&channel);
        self.running.remove(&channel);
        self.pids.remove(&channel);
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        term: &str,
        col_width: u32,
        row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.shared
            .record(Event::Pty(term.into(), col_width, row_height));
        self.ptys.insert(channel, (col_width, row_height));
        session.channel_success(channel)?;
        Ok(())
    }

    async fn window_change_request(
        &mut self,
        channel: ChannelId,
        col_width: u32,
        row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.shared
            .record(Event::WindowChange(col_width, row_height));
        if let Some((_, terminal)) = self.running.get(&channel) {
            let _ = rustix::termios::tcsetwinsize(&**terminal, winsize(col_width, row_height));
        }
        Ok(())
    }

    async fn signal(
        &mut self,
        channel: ChannelId,
        signal: Sig,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        use rustix::process::Signal;
        let (name, sent) = match signal {
            Sig::INT => ("INT", Some(Signal::INT)),
            Sig::KILL => ("KILL", Some(Signal::KILL)),
            Sig::TERM => ("TERM", Some(Signal::TERM)),
            Sig::HUP => ("HUP", Some(Signal::HUP)),
            Sig::QUIT => ("QUIT", Some(Signal::QUIT)),
            _ => ("OTHER", None),
        };
        self.shared.record(Event::Signal(name.into()));
        if let (Some((group, _)), Some(sent)) = (self.running.get(&channel), sent)
            && let Some(group) = rustix::process::Pid::from_raw(*group)
        {
            let _ = rustix::process::kill_process_group(group, sent);
        }
        // Without a terminal the command is not a group of its own: the signal reaches its
        // process, as OpenSSH's `sshd` sends it to the session's child.
        if let (Some(pid), Some(sent)) = (self.pids.get(&channel), sent)
            && let Some(pid) = rustix::process::Pid::from_raw(*pid)
        {
            let _ = rustix::process::kill_process(pid, sent);
        }
        Ok(())
    }

    async fn env_request(
        &mut self,
        _channel: ChannelId,
        variable_name: &str,
        _variable_value: &str,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.shared
            .record(Event::Unwanted(format!("env {variable_name}")));
        Ok(())
    }

    async fn agent_request(
        &mut self,
        _channel: ChannelId,
        _session: &mut Session,
    ) -> Result<bool, Self::Error> {
        self.shared.record(Event::Unwanted("agent".into()));
        Ok(false)
    }

    async fn x11_request(
        &mut self,
        _channel: ChannelId,
        _single_connection: bool,
        _x11_auth_protocol: &str,
        _x11_auth_cookie: &str,
        _x11_screen_number: u32,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.shared.record(Event::Unwanted("x11".into()));
        Ok(())
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.shared.record(Event::Unwanted("shell".into()));
        session.channel_failure(channel)?;
        Ok(())
    }

    async fn tcpip_forward(
        &mut self,
        _address: &str,
        _port: &mut u32,
        _session: &mut Session,
    ) -> Result<bool, Self::Error> {
        self.shared.record(Event::Unwanted("tcpip-forward".into()));
        Ok(false)
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        _channel: Channel<Msg>,
        _host_to_connect: &str,
        _port_to_connect: u32,
        _originator_address: &str,
        _originator_port: u32,
        _reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        // Never accepted: the reply is dropped, which refuses the channel.
        self.shared.record(Event::Unwanted("direct-tcpip".into()));
        Ok(())
    }

    async fn streamlocal_forward(
        &mut self,
        _socket_path: &str,
        _session: &mut Session,
    ) -> Result<bool, Self::Error> {
        self.shared.record(Event::Unwanted("streamlocal".into()));
        Ok(false)
    }
}

fn winsize(cols: u32, rows: u32) -> rustix::termios::Winsize {
    rustix::termios::Winsize {
        ws_col: cols.min(u16::MAX as u32) as u16,
        ws_row: rows.min(u16::MAX as u32) as u16,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

/// Kills a command's whole process group when the task that waits for it goes (the server
/// stopping, or the command ending: then there is nothing left to kill).
struct GroupGuard(i32);

impl Drop for GroupGuard {
    fn drop(&mut self) {
        if let Some(group) = rustix::process::Pid::from_raw(self.0) {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
    }
}

impl ServerHandler {
    /// `exec` after a `pty-req`: `/bin/sh -c <command>` in a new session whose controlling
    /// terminal is a fresh pseudo-terminal of `cols` x `rows`. What the client sends is typed on
    /// the terminal; everything the command writes comes back as channel data, then
    /// `exit-status` or `exit-signal`, EOF and close.
    fn exec_on_terminal(
        &mut self,
        channel: ChannelId,
        command: &str,
        cols: u32,
        rows: u32,
        session: &mut Session,
    ) -> Result<(), russh::Error> {
        use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
        use std::io::{Read, Write};
        use std::os::unix::process::ExitStatusExt;
        let opened = (|| -> std::io::Result<(std::fs::File, std::fs::File)> {
            let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
            grantpt(&master)?;
            unlockpt(&master)?;
            let name = ptsname(&master, Vec::new())?;
            let terminal = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(std::ffi::OsStr::new(&*name.to_string_lossy()))?;
            rustix::termios::tcsetwinsize(&terminal, winsize(cols, rows))?;
            Ok((std::fs::File::from(master), terminal))
        })();
        let Ok((master, terminal)) = opened else {
            session.channel_failure(channel)?;
            return Ok(());
        };
        let home = self.shared.home.clone();
        let mut sh = tokio::process::Command::new("/bin/sh");
        sh.arg("-c")
            .arg(command)
            .current_dir(&home)
            .env_clear()
            .env("HOME", &home)
            .env("SHELL", "/bin/sh")
            .env("TERM", "xterm-256color")
            .env(
                "PATH",
                "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/usr/local/bin",
            )
            .env("LC_ALL", "C")
            .kill_on_drop(true);
        let stdio = || terminal.try_clone().map(std::process::Stdio::from);
        let (Ok(i), Ok(o), Ok(e)) = (stdio(), stdio(), stdio()) else {
            session.channel_failure(channel)?;
            return Ok(());
        };
        sh.stdin(i).stdout(o).stderr(e);
        // SAFETY: between fork and exec only async-signal-safe system calls are made (setsid,
        // ioctl), on the child's own standard input.
        unsafe {
            sh.pre_exec(|| {
                rustix::process::setsid()?;
                rustix::process::ioctl_tiocsctty(std::os::fd::BorrowedFd::borrow_raw(0))?;
                Ok(())
            });
        }
        let spawned = sh.spawn();
        // The terminal's own copies close here, so the master sees the end once the command's go.
        drop(sh);
        drop(terminal);
        let mut child = match spawned {
            Ok(child) => child,
            Err(_) => {
                session.channel_failure(channel)?;
                return Ok(());
            }
        };
        let group = child.id().unwrap_or(0) as i32;
        let master = Arc::new(master);
        self.running.insert(channel, (group, master.clone()));
        session.channel_success(channel)?;
        // Typed bytes go to the terminal.
        let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
        self.stdin.insert(channel, tx);
        let writer = master.clone();
        std::thread::spawn(move || {
            while let Some(bytes) = rx.blocking_recv() {
                if (&*writer).write_all(&bytes).is_err() {
                    break;
                }
            }
        });
        // What the command writes comes back, until the terminal has no writer left.
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let reader = master.clone();
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 32 << 10];
            loop {
                match (&*reader).read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if out_tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        let handle = session.handle();
        tokio::spawn(async move {
            let _guard = GroupGuard(group);
            let pump = async {
                while let Some(bytes) = out_rx.recv().await {
                    if handle.data(channel, bytes).await.is_err() {
                        break;
                    }
                }
            };
            let (_, status) = tokio::join!(pump, child.wait());
            match status.ok() {
                Some(status) if status.signal().is_some() => {
                    let signal = match status.signal() {
                        Some(2) => Sig::INT,
                        Some(9) => Sig::KILL,
                        Some(15) => Sig::TERM,
                        Some(1) => Sig::HUP,
                        Some(n) => Sig::Custom(format!("SIG{n}")),
                        None => unreachable!(),
                    };
                    let _ = handle
                        .exit_signal_request(channel, signal, false, String::new(), String::new())
                        .await;
                }
                Some(status) => {
                    let _ = handle
                        .exit_status_request(channel, status.code().unwrap_or(255) as u32)
                        .await;
                }
                None => {}
            }
            let _ = handle.eof(channel).await;
            let _ = handle.close(channel).await;
        });
        Ok(())
    }
}

/// `git-upload-pack '<path>'` or `git-receive-pack '<path>'` (nothing else, the path without a
/// quote) as the machine's git on `<root>/<path>`, a leading `/` or `~/` dropped.
fn git_command(root: &Path, command: &str) -> Option<tokio::process::Command> {
    let (service, rest) = if let Some(rest) = command.strip_prefix("git-upload-pack '") {
        ("upload-pack", rest)
    } else if let Some(rest) = command.strip_prefix("git-receive-pack '") {
        ("receive-pack", rest)
    } else {
        return None;
    };
    let path = rest.strip_suffix('\'')?;
    if path.contains('\'') || path.is_empty() {
        return None;
    }
    let path = path
        .strip_prefix("~/")
        .or_else(|| path.strip_prefix('/'))
        .unwrap_or(path);
    let mut git = tokio::process::Command::new("/usr/bin/git");
    git.arg(service).arg(root.join(path));
    Some(git)
}

enum Opened {
    File(std::fs::File),
    /// A folder's entries, handed out at the first `readdir`.
    Folder(Option<Vec<SftpFile>>),
}

/// The SFTP subsystem on the real file system, the way OpenSSH's `sftp-server` behaves.
struct SftpFs {
    shared: Arc<Shared>,
    handles: HashMap<u32, Opened>,
    next: u32,
}

fn status_of(e: std::io::Error) -> StatusCode {
    match e.kind() {
        std::io::ErrorKind::NotFound => StatusCode::NoSuchFile,
        std::io::ErrorKind::PermissionDenied => StatusCode::PermissionDenied,
        _ => StatusCode::Failure,
    }
}

fn ok(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: "Ok".into(),
        language_tag: "en-US".into(),
    }
}

fn shown(path: &SftpString) -> String {
    path.to_string_lossy().into_owned()
}

fn handle_id(handle: &SftpHandle) -> Option<u32> {
    std::str::from_utf8(handle.as_bytes()).ok()?.parse().ok()
}

/// One `string` of an extended request's data: a big-endian length, then the bytes.
fn take_string(data: &mut &[u8]) -> Option<Vec<u8>> {
    let len = u32::from_be_bytes(data.get(..4)?.try_into().ok()?) as usize;
    let bytes = data.get(4..4 + len)?.to_vec();
    *data = &data[4 + len..];
    Some(bytes)
}

impl SftpFs {
    /// A path as `sftp-server` reads it: absolute as given, relative from the home folder.
    fn path(&self, path: &[u8]) -> PathBuf {
        use std::os::unix::ffi::OsStrExt;
        let path = Path::new(std::ffi::OsStr::from_bytes(path));
        if path.as_os_str().is_empty() {
            self.shared.home.clone()
        } else {
            self.shared.home.join(path)
        }
    }

    fn record(&self, op: String) {
        self.shared.record(Event::Sftp(op));
    }

    fn keep(&mut self, opened: Opened) -> SftpHandle {
        let id = self.next;
        self.next += 1;
        self.handles.insert(id, opened);
        id.to_string().into()
    }

    fn set_attrs(
        path: &Path,
        file: Option<&std::fs::File>,
        attrs: &FileAttributes,
    ) -> Result<(), StatusCode> {
        use std::os::unix::fs::PermissionsExt;
        if let Some(mode) = attrs.permissions {
            let permissions = std::fs::Permissions::from_mode(mode & 0o7777);
            match file {
                Some(file) => file.set_permissions(permissions),
                None => std::fs::set_permissions(path, permissions),
            }
            .map_err(status_of)?;
        }
        if let Some(mtime) = attrs.mtime {
            let when = std::time::UNIX_EPOCH + Duration::from_secs(mtime.into());
            let times = std::fs::FileTimes::new()
                .set_modified(when)
                .set_accessed(when);
            match file {
                Some(file) => file.set_times(times),
                None => std::fs::File::open(path).and_then(|f| f.set_times(times)),
            }
            .map_err(status_of)?;
        }
        Ok(())
    }
}

impl russh_sftp::server::Handler for SftpFs {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(
        &mut self,
        _version: u32,
        _extensions: HashMap<String, String>,
    ) -> Result<Version, Self::Error> {
        let mut version = Version::new();
        version
            .extensions
            .insert("posix-rename@openssh.com".into(), "1".into());
        Ok(version)
    }

    async fn open(
        &mut self,
        id: u32,
        filename: SftpString,
        pflags: OpenFlags,
        attrs: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        use std::os::unix::fs::OpenOptionsExt;
        self.record(format!("open {} {}", shown(&filename), pflags.bits()));
        let path = self.path(filename.as_bytes());
        let mut options = std::fs::OpenOptions::new();
        options
            .read(pflags.contains(OpenFlags::READ))
            .write(pflags.contains(OpenFlags::WRITE))
            .append(pflags.contains(OpenFlags::APPEND))
            .truncate(pflags.contains(OpenFlags::TRUNCATE))
            .mode(attrs.permissions.unwrap_or(0o666) & 0o7777);
        if pflags.contains(OpenFlags::CREATE) && pflags.contains(OpenFlags::EXCLUDE) {
            options.create_new(true);
        } else if pflags.contains(OpenFlags::CREATE) {
            options.create(true);
        }
        let file = options.open(&path).map_err(status_of)?;
        Ok(Handle {
            id,
            handle: self.keep(Opened::File(file)),
        })
    }

    async fn close(&mut self, id: u32, handle: SftpHandle) -> Result<Status, Self::Error> {
        let key = handle_id(&handle).ok_or(StatusCode::Failure)?;
        self.handles.remove(&key).ok_or(StatusCode::Failure)?;
        Ok(ok(id))
    }

    async fn read(
        &mut self,
        id: u32,
        handle: SftpHandle,
        offset: u64,
        len: u32,
    ) -> Result<Data, Self::Error> {
        use std::os::unix::fs::FileExt;
        let key = handle_id(&handle).ok_or(StatusCode::Failure)?;
        let Some(Opened::File(file)) = self.handles.get(&key) else {
            return Err(StatusCode::Failure);
        };
        let mut data = vec![0u8; len.min(256 << 10) as usize];
        let n = file.read_at(&mut data, offset).map_err(status_of)?;
        if n == 0 {
            return Err(StatusCode::Eof);
        }
        data.truncate(n);
        Ok(Data { id, data })
    }

    async fn write(
        &mut self,
        id: u32,
        handle: SftpHandle,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, Self::Error> {
        use std::os::unix::fs::FileExt;
        let key = handle_id(&handle).ok_or(StatusCode::Failure)?;
        let Some(Opened::File(file)) = self.handles.get(&key) else {
            return Err(StatusCode::Failure);
        };
        file.write_all_at(&data, offset).map_err(status_of)?;
        Ok(ok(id))
    }

    async fn lstat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
        self.record(format!("lstat {}", shown(&path)));
        let metadata = std::fs::symlink_metadata(self.path(path.as_bytes())).map_err(status_of)?;
        Ok(Attrs {
            id,
            attrs: FileAttributes::from(&metadata),
        })
    }

    async fn stat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
        self.record(format!("stat {}", shown(&path)));
        let metadata = std::fs::metadata(self.path(path.as_bytes())).map_err(status_of)?;
        Ok(Attrs {
            id,
            attrs: FileAttributes::from(&metadata),
        })
    }

    async fn fstat(&mut self, id: u32, handle: SftpHandle) -> Result<Attrs, Self::Error> {
        let key = handle_id(&handle).ok_or(StatusCode::Failure)?;
        let Some(Opened::File(file)) = self.handles.get(&key) else {
            return Err(StatusCode::Failure);
        };
        let metadata = file.metadata().map_err(status_of)?;
        Ok(Attrs {
            id,
            attrs: FileAttributes::from(&metadata),
        })
    }

    async fn setstat(
        &mut self,
        id: u32,
        path: SftpString,
        attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        self.record(format!("setstat {}", shown(&path)));
        Self::set_attrs(&self.path(path.as_bytes()), None, &attrs)?;
        Ok(ok(id))
    }

    async fn fsetstat(
        &mut self,
        id: u32,
        handle: SftpHandle,
        attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        let key = handle_id(&handle).ok_or(StatusCode::Failure)?;
        let Some(Opened::File(file)) = self.handles.get(&key) else {
            return Err(StatusCode::Failure);
        };
        Self::set_attrs(Path::new(""), Some(file), &attrs)?;
        Ok(ok(id))
    }

    async fn opendir(&mut self, id: u32, path: SftpString) -> Result<Handle, Self::Error> {
        self.record(format!("opendir {}", shown(&path)));
        let mut files = Vec::new();
        for entry in std::fs::read_dir(self.path(path.as_bytes())).map_err(status_of)? {
            use std::os::unix::ffi::OsStrExt;
            let entry = entry.map_err(status_of)?;
            let metadata = std::fs::symlink_metadata(entry.path()).map_err(status_of)?;
            files.push(SftpFile::new(
                entry.file_name().as_bytes().to_vec(),
                FileAttributes::from(&metadata),
            ));
        }
        Ok(Handle {
            id,
            handle: self.keep(Opened::Folder(Some(files))),
        })
    }

    async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Result<Name, Self::Error> {
        let key = handle_id(&handle).ok_or(StatusCode::Failure)?;
        let Some(Opened::Folder(files)) = self.handles.get_mut(&key) else {
            return Err(StatusCode::Failure);
        };
        match files.take() {
            Some(files) if !files.is_empty() => Ok(Name { id, files }),
            _ => Err(StatusCode::Eof),
        }
    }

    async fn remove(&mut self, id: u32, filename: SftpString) -> Result<Status, Self::Error> {
        self.record(format!("remove {}", shown(&filename)));
        // unlink(2): a link itself goes, never what it points at.
        std::fs::remove_file(self.path(filename.as_bytes())).map_err(status_of)?;
        Ok(ok(id))
    }

    async fn mkdir(
        &mut self,
        id: u32,
        path: SftpString,
        _attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        self.record(format!("mkdir {}", shown(&path)));
        std::fs::create_dir(self.path(path.as_bytes())).map_err(status_of)?;
        Ok(ok(id))
    }

    async fn rmdir(&mut self, id: u32, path: SftpString) -> Result<Status, Self::Error> {
        self.record(format!("rmdir {}", shown(&path)));
        std::fs::remove_dir(self.path(path.as_bytes())).map_err(status_of)?;
        Ok(ok(id))
    }

    async fn realpath(&mut self, id: u32, path: SftpString) -> Result<Name, Self::Error> {
        use std::os::unix::ffi::OsStrExt;
        self.record(format!("realpath {}", shown(&path)));
        if self.shared.garble_realpath.load(Ordering::SeqCst) {
            return Ok(Name {
                id,
                files: vec![SftpFile::dummy(b"not/absolute".to_vec())],
            });
        }
        let real = self
            .path(path.as_bytes())
            .canonicalize()
            .map_err(status_of)?;
        Ok(Name {
            id,
            files: vec![SftpFile::dummy(real.as_os_str().as_bytes().to_vec())],
        })
    }

    async fn rename(
        &mut self,
        id: u32,
        oldpath: SftpString,
        newpath: SftpString,
    ) -> Result<Status, Self::Error> {
        self.record(format!("rename {} {}", shown(&oldpath), shown(&newpath)));
        let to = self.path(newpath.as_bytes());
        if std::fs::symlink_metadata(&to).is_ok() {
            return Err(StatusCode::Failure);
        }
        std::fs::rename(self.path(oldpath.as_bytes()), to).map_err(status_of)?;
        Ok(ok(id))
    }

    async fn symlink(
        &mut self,
        id: u32,
        linkpath: SftpString,
        targetpath: SftpString,
    ) -> Result<Status, Self::Error> {
        use std::os::unix::ffi::OsStrExt;
        // The packet's first path is `linkpath`, its second `targetpath` (the draft's names).
        self.record(format!(
            "symlink {} {}",
            shown(&linkpath),
            shown(&targetpath)
        ));
        let (target, link) = if self.shared.symlink_openssh_order.load(Ordering::SeqCst) {
            (linkpath, targetpath)
        } else {
            (targetpath, linkpath)
        };
        std::os::unix::fs::symlink(
            std::ffi::OsStr::from_bytes(target.as_bytes()),
            self.path(link.as_bytes()),
        )
        .map_err(status_of)?;
        Ok(ok(id))
    }

    async fn readlink(&mut self, id: u32, path: SftpString) -> Result<Name, Self::Error> {
        use std::os::unix::ffi::OsStrExt;
        self.record(format!("readlink {}", shown(&path)));
        let target = std::fs::read_link(self.path(path.as_bytes())).map_err(status_of)?;
        Ok(Name {
            id,
            files: vec![SftpFile::dummy(target.as_os_str().as_bytes().to_vec())],
        })
    }

    async fn extended(
        &mut self,
        id: u32,
        request: String,
        data: Vec<u8>,
    ) -> Result<Packet, Self::Error> {
        if request != "posix-rename@openssh.com" {
            return Err(StatusCode::OpUnsupported);
        }
        let mut rest = &data[..];
        let from = take_string(&mut rest).ok_or(StatusCode::BadMessage)?;
        let to = take_string(&mut rest).ok_or(StatusCode::BadMessage)?;
        self.record(format!(
            "posix-rename {} {}",
            String::from_utf8_lossy(&from),
            String::from_utf8_lossy(&to)
        ));
        std::fs::rename(self.path(&from), self.path(&to)).map_err(status_of)?;
        Ok(Packet::status(id, StatusCode::Ok, "Ok", "en-US"))
    }
}

/// Accepts connections and never sends a byte.
pub struct SilentListener {
    pub port: u16,
    _thread: std::thread::JoinHandle<()>,
}

impl SilentListener {
    pub fn start() -> SilentListener {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let thread = std::thread::spawn(move || {
            let mut held = Vec::new();
            for socket in listener.incoming().flatten() {
                held.push(socket);
            }
        });
        SilentListener {
            port,
            _thread: thread,
        }
    }
}

/// Answers each connection with `bytes` bytes that are not SSH (no line ending in the first
/// part, then binary noise), then keeps it open without a word more.
pub struct GarbageServer {
    pub port: u16,
    _thread: std::thread::JoinHandle<()>,
}

impl GarbageServer {
    pub fn start(bytes: usize) -> GarbageServer {
        use std::io::Write as _;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let thread = std::thread::spawn(move || {
            let mut held = Vec::new();
            for mut socket in listener.incoming().flatten() {
                let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
                let noise: Vec<u8> = (0..bytes)
                    .map(|_| {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        (x >> 24) as u8
                    })
                    .collect();
                let _ = socket.write_all(&noise);
                held.push(socket);
            }
        });
        GarbageServer {
            port,
            _thread: thread,
        }
    }
}
