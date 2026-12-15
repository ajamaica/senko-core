//! A run on a build machine (`SE_RUN_REMOTE`): the command the person approved, in the project's
//! mirror, on a terminal, with its output streamed back unchanged.
//!
//! In order, on one connection:
//! 1. The request is checked (`RunRequest::check`) and the sync is decided (`sync::prepare`)
//!    before anything connects.
//! 2. Connect as every build-machine action does (host key first, then the seed).
//! 3. Sync the project to its mirror (`sync::send`); the sync's report gives the mirror's real
//!    path on the machine.
//! 4. Open a session channel, ask for a terminal (`pty-req`, `xterm-256color`, the host's size)
//!    and `exec` exactly `remote_command(mirror, command)`: `exec "$SHELL" -lc 'cd <mirror> &&
//!    <command>'`. The engine adds only the `cd`; the command is the person's, byte for byte.
//!    Nothing else is asked of the machine: no environment variable, no agent, X11 or port
//!    forwarding.
//! 5. Until the channel closes: what the machine prints goes to `output` as it is (terminal
//!    data from an untrusted machine, for the host's terminal view; nothing here reads it),
//!    typed bytes and size changes from `RunInput` go to the machine, and the exit status or
//!    signal is kept for the result. A run has no silence limit (a build may print nothing for
//!    minutes); keepalives find a machine that went away, and a connection that drops before
//!    the command's end is `network`, with the output so far already handed on.
//! 6. Stop (the job's stop flag): `^C` on the terminal and an `INT` signal request, up to
//!    `STOP_GRACE_MS` for the command to end, then a `KILL` signal request, a short wait for
//!    the machine's word, and the channel is closed. The result is then whatever the machine
//!    reported (`{"exit":130}`, `{"exit":null,"signal":"INT"}`, ...), or `{"exit":null}` when
//!    it said nothing before the close.

use super::Machine;
use super::client::{self, Session, network};
use super::known_hosts::KnownHosts;
use super::sync::{self, Mirror, mirror_path};
use crate::git::Credentials;
use crate::progress::{CancelToken, Progress};
use crate::workspace::{Code, Error};
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf, Sig, client::Msg};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::{self, error::TrySendError};
use tokio::time::{Instant, timeout, timeout_at};

/// How long a stopped command has, after `^C` and `INT`, before `KILL`.
pub const STOP_GRACE_MS: u64 = 3_000;
/// Longest command the person can run (the line sent is at most 64 KiB, quoting included).
pub const MAX_RUN_COMMAND_BYTES: usize = 32 << 10;
/// Most bytes one `RunInput::send` takes.
pub const MAX_RUN_INPUT_BYTES: usize = 64 << 10;
/// The terminal's size limits.
pub const MAX_RUN_COLS: u16 = 500;
pub const MAX_RUN_ROWS: u16 = 300;
/// The terminal type asked for.
pub const RUN_TERM: &str = "xterm-256color";
/// Typed input and size changes waiting for the machine; past it, `limit`.
const CONTROL_QUEUE: usize = 64;
/// After `KILL`, how long the machine has to say how the command ended.
const KILL_WAIT_MS: u64 = 500;
/// Longest wait for one stop step (`^C`, a signal request, the close) to go out.
const STEP_WAIT_MS: u64 = 250;
const CANCEL_POLL: Duration = Duration::from_millis(50);
const MAX_SIGNAL_NAME_BYTES: usize = 16;

fn bad(message: &str) -> Error {
    Error::refused(Code::BadRequest, message)
}

/// `s` as one shell word of single-quoted runs: `'` written as `'\''` and `\` as `'\\'`, so no
/// run holds a `'` or a `\`. POSIX shells read a `\` inside single quotes as itself, but fish
/// reads `\\` and `\'` there as escapes; outside the quotes every one of them (and csh) reads
/// `\'` as `'` and `\\` as `\`, so the word means the same bytes to all of them. The one quoter
/// for build-machine command lines (language servers use it too, `lsp::remote`).
pub(crate) fn quoted(s: &str) -> String {
    let mut word = String::with_capacity(s.len() + 2);
    word.push('\'');
    for c in s.chars() {
        match c {
            '\'' => word.push_str(r"'\''"),
            '\\' => word.push_str(r"'\\'"),
            c => word.push(c),
        }
    }
    word.push('\'');
    word
}

/// Bytes counted for the machine's home folder when a mirror path is home-relative.
const HOME_ALLOWANCE: usize = 256;

fn check_command(command: &str) -> Result<(), Error> {
    if command.trim().is_empty() || command.len() > MAX_RUN_COMMAND_BYTES || command.contains('\0')
    {
        return Err(bad("a command is 1 byte to 32 KiB, not blank, without NUL"));
    }
    Ok(())
}

fn check_size(cols: u16, rows: u16) -> Result<(), Error> {
    if !(1..=MAX_RUN_COLS).contains(&cols) || !(1..=MAX_RUN_ROWS).contains(&rows) {
        return Err(bad("the terminal is 1 to 500 columns and 1 to 300 rows"));
    }
    Ok(())
}

/// The line the machine's login shell runs for `command` in `mirror`:
/// `exec "$SHELL" -lc 'cd <mirror> && <command>'`, the mirror one single-quoted word inside the
/// script and the whole script one word of single-quoted runs, every `'` written `'\''` and every
/// `\` written `'\\'` (`quoted`). POSIX shells, fish and csh read it back as exactly
/// `cd <mirror>` and the command as given, whatever either holds.
/// `badRequest` for a mirror that is not absolute or holds a control character (NUL, a line
/// break, a tab, ESC, DEL, C1), which no single line can carry safely, and for a command that is
/// blank, over `MAX_RUN_COMMAND_BYTES` or has a NUL. The command may hold anything else (line
/// breaks included): it is the person's, as they were shown it.
pub fn remote_command(mirror: &str, command: &str) -> Result<String, Error> {
    if !mirror.starts_with('/') || mirror.chars().any(char::is_control) {
        return Err(bad(
            "the mirror's path cannot be written safely on the command line",
        ));
    }
    check_command(command)?;
    Ok(login_line(&format!("cd {} && {command}", quoted(mirror))))
}

/// `exec "$SHELL" -lc <script>`: the machine's login shell (sh, zsh, bash, fish) runs `script`,
/// quoted with `quoted` (the fish rule holds at this outermost level). `remote_command` and the
/// language servers' line (`lsp::remote`) are built with it.
pub(crate) fn login_line(script: &str) -> String {
    format!("exec \"$SHELL\" -lc {}", quoted(script))
}

/// `SE_RUN_REMOTE`'s request. No environment, no options: what runs is `command`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RunRequest {
    pub machine: Machine,
    /// The project and its mirror, as `SE_SYNC` takes them.
    pub mirror: Mirror,
    /// Exactly the text the person was shown and approved.
    pub command: String,
    pub cols: u16,
    pub rows: u16,
}

impl RunRequest {
    /// `badRequest` (or `badRemote`) for anything `run_machine` would refuse, without
    /// connecting.
    pub fn check(&self) -> Result<(), Error> {
        self.machine.check()?;
        self.mirror.check()?;
        let mirror = mirror_path(&self.machine.work_folder, &self.mirror.name)?;
        check_command(&self.command)?;
        // The line the machine gets must fit its command-line cap once quoted (quotes grow
        // four-fold, twice): checked here rather than after the sync. A home-relative mirror
        // is counted with room for a long home folder.
        let mirror = match mirror.strip_prefix("~/") {
            Some(rest) => format!("/{}/{rest}", "h".repeat(HOME_ALLOWANCE)),
            None => mirror,
        };
        if remote_command(&mirror, &self.command)?.len() > super::client::MAX_COMMAND_BYTES {
            return Err(bad(
                "the command is too long for the build machine once quoted: shorten it",
            ));
        }
        check_size(self.cols, self.rows)
    }
}

/// How the command ended, as the machine said: its exit status, or the signal that ended it
/// (`INT`, `KILL`, `TERM`, ...; `OTHER` for a name that is not plain). `{"exit":null}` when the
/// machine said neither (a stop that closed the channel first).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RunResult {
    pub exit: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal: Option<String>,
}

#[derive(Debug)]
enum Control {
    Input(Vec<u8>),
    Resize(u16, u16),
}

/// The host's side of a running command: typed bytes and size changes (`SE_JOB_INPUT`,
/// `SE_JOB_RESIZE`). Never blocks. What is sent before the command starts is dropped (the
/// newest size is kept for the terminal); after its end, it goes nowhere.
#[derive(Debug, Clone)]
pub struct RunInput {
    tx: mpsc::Sender<Control>,
}

/// The run's side of `RunInput`.
pub struct RunControls {
    rx: mpsc::Receiver<Control>,
}

/// A connected pair: the host keeps the input, the run takes the controls.
pub fn run_controls() -> (RunInput, RunControls) {
    let (tx, rx) = mpsc::channel(CONTROL_QUEUE);
    (RunInput { tx }, RunControls { rx })
}

impl RunInput {
    /// Typed bytes, passed to the terminal as they are. `badRequest` over
    /// `MAX_RUN_INPUT_BYTES`; `limit` while the command is not taking what was typed.
    pub fn send(&self, data: &[u8]) -> Result<(), Error> {
        if data.len() > MAX_RUN_INPUT_BYTES {
            return Err(bad("at most 64 KiB of input at a time"));
        }
        if data.is_empty() {
            return Ok(());
        }
        self.put(Control::Input(data.to_vec()))
    }

    /// The terminal's new size (1 to 500 columns, 1 to 300 rows, else `badRequest`).
    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), Error> {
        check_size(cols, rows)?;
        self.put(Control::Resize(cols, rows))
    }

    fn put(&self, control: Control) -> Result<(), Error> {
        match self.tx.try_send(control) {
            Ok(()) | Err(TrySendError::Closed(_)) => Ok(()),
            Err(TrySendError::Full(_)) => Err(Error::Limit(
                "the command is not taking what was typed yet".into(),
            )),
        }
    }
}

/// Runs `request.command` on the machine after syncing the project at `root` to its mirror
/// (see the module). Blocking: makes its own runtime and ends it before returning. Failures:
/// those of `RunRequest::check` (nothing connects), of the connection (`hostKeyUnknown`,
/// `hostKeyChanged`, `auth`, `network`), of the sync (`notMirror`, `busy`, `conflict`, ...),
/// `cancelled` when stopped before the command started, `invalid` when the machine refused to
/// run it, `network` when the connection dropped before the command ended.
#[allow(clippy::too_many_arguments)]
pub fn run_machine(
    root: &Path,
    request: &RunRequest,
    creds: &dyn Credentials,
    state_dir: &Path,
    controls: RunControls,
    output: &dyn Fn(&[u8]),
    progress: &dyn Fn(Progress),
    cancel: &CancelToken,
) -> Result<RunResult, Error> {
    request.check()?;
    let prepared = sync::prepare(root, &request.mirror, &request.machine, state_dir, cancel)?;
    let hosts = KnownHosts::open(state_dir)?;
    let runtime = client::runtime()?;
    let result = runtime.block_on(async {
        let session = client::connect(&request.machine, creds, &hosts, cancel).await?;
        let result = async {
            let report = sync::send(prepared, &session, progress, cancel).await?;
            let line = remote_command(&report.mirror, &request.command)?;
            let size = (request.cols, request.rows);
            run_on(&session, &line, size, controls, output, progress, cancel).await
        }
        .await;
        session.close().await;
        result
    });
    // A name lookup still blocked in the system resolver is left to finish on its own.
    runtime.shutdown_background();
    result
}

/// `SE_SSH_RUN`'s request: a command in the machine's work folder, with no project and no sync.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct FolderRunRequest {
    pub machine: Machine,
    /// Exactly the text the person was shown and approved.
    pub command: String,
    pub cols: u16,
    pub rows: u16,
}

impl FolderRunRequest {
    /// `badRequest` for anything `run_in_work_folder` would refuse, without connecting.
    pub fn check(&self) -> Result<(), Error> {
        self.machine.check()?;
        check_command(&self.command)?;
        // As `RunRequest::check`: a home-relative folder is counted with room for a long home.
        let folder = match self.machine.work_folder.strip_prefix("~/") {
            Some(rest) => format!("/{}/{rest}", "h".repeat(HOME_ALLOWANCE)),
            None => self.machine.work_folder.clone(),
        };
        if work_folder_command(&folder, &self.command)?.len() > super::client::MAX_COMMAND_BYTES {
            return Err(bad(
                "the command is too long for the build machine once quoted: shorten it",
            ));
        }
        check_size(self.cols, self.rows)
    }
}

/// The line the machine's login shell runs for `command` in the work folder `folder` (absolute):
/// `exec "$SHELL" -lc 'mkdir -p <folder> && cd <folder> && <command>'`, quoted as
/// `remote_command` quotes. The engine adds only the `mkdir -p` and the `cd` (a machine no
/// project was sent to yet has no work folder); the command is the person's, byte for byte.
pub fn work_folder_command(folder: &str, command: &str) -> Result<String, Error> {
    if !folder.starts_with('/') || folder.chars().any(char::is_control) {
        return Err(bad(
            "the work folder's path cannot be written safely on the command line",
        ));
    }
    check_command(command)?;
    let folder = quoted(folder);
    Ok(login_line(&format!(
        "mkdir -p {folder} && cd {folder} && {command}"
    )))
}

/// Runs `request.command` in the machine's work folder (`SE_SSH_RUN`): what `run_machine` does
/// without a project, so nothing is synced. Connects (host key first, then the seed), resolves
/// the work folder on the machine, then runs and stops exactly as `run_machine` does. Blocking.
/// Failures: those of `FolderRunRequest::check` (nothing connects), of the connection, and of
/// the run (`cancelled`, `invalid`, `network`).
pub fn run_in_work_folder(
    request: &FolderRunRequest,
    creds: &dyn Credentials,
    state_dir: &Path,
    controls: RunControls,
    output: &dyn Fn(&[u8]),
    progress: &dyn Fn(Progress),
    cancel: &CancelToken,
) -> Result<RunResult, Error> {
    request.check()?;
    let hosts = KnownHosts::open(state_dir)?;
    let runtime = client::runtime()?;
    let result = runtime.block_on(async {
        let session = client::connect(&request.machine, creds, &hosts, cancel).await?;
        let result = async {
            let folder = session
                .absolute(&request.machine.work_folder, cancel)
                .await?;
            let line = work_folder_command(&folder, &request.command)?;
            let size = (request.cols, request.rows);
            run_on(&session, &line, size, controls, output, progress, cancel).await
        }
        .await;
        session.close().await;
        result
    });
    runtime.shutdown_background();
    result
}

/// What the machine said about the command's end so far.
#[derive(Default)]
struct End {
    exit: Option<u32>,
    signal: Option<String>,
}

impl End {
    fn known(&self) -> bool {
        self.exit.is_some() || self.signal.is_some()
    }

    fn take(&mut self, message: ChannelMsg, output: &dyn Fn(&[u8])) {
        match message {
            ChannelMsg::Data { data } => output(&data),
            // On a terminal both streams are one; without one the machine may still send both.
            ChannelMsg::ExtendedData { data, .. } => output(&data),
            ChannelMsg::ExitStatus { exit_status } => self.exit = Some(exit_status),
            ChannelMsg::ExitSignal { signal_name, .. } => {
                self.signal = Some(signal_name_of(&signal_name))
            }
            _ => {}
        }
    }

    fn result(self) -> RunResult {
        RunResult {
            exit: self.exit,
            signal: self.signal,
        }
    }
}

fn signal_name_of(signal: &Sig) -> String {
    let name = match signal {
        Sig::ABRT => "ABRT",
        Sig::ALRM => "ALRM",
        Sig::FPE => "FPE",
        Sig::HUP => "HUP",
        Sig::ILL => "ILL",
        Sig::INT => "INT",
        Sig::KILL => "KILL",
        Sig::PIPE => "PIPE",
        Sig::QUIT => "QUIT",
        Sig::SEGV => "SEGV",
        Sig::TERM => "TERM",
        Sig::USR1 => "USR1",
        Sig::Custom(name) => {
            let name = name.strip_prefix("SIG").unwrap_or(name);
            let plain = !name.is_empty()
                && name.len() <= MAX_SIGNAL_NAME_BYTES
                && name
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
            return if plain { name.into() } else { "OTHER".into() };
        }
    };
    name.into()
}

/// Typed bytes and size changes, to the machine, one after the other, until the run ends.
async fn forward(mut controls: RunControls, write: Arc<ChannelWriteHalf<Msg>>) {
    while let Some(control) = controls.rx.recv().await {
        let sent = match control {
            Control::Input(bytes) => write.data(&bytes[..]).await,
            Control::Resize(cols, rows) => {
                write.window_change(cols.into(), rows.into(), 0, 0).await
            }
        };
        if sent.is_err() {
            return;
        }
    }
}

async fn run_on(
    session: &Session,
    line: &str,
    size: (u16, u16),
    mut controls: RunControls,
    output: &dyn Fn(&[u8]),
    progress: &dyn Fn(Progress),
    cancel: &CancelToken,
) -> Result<RunResult, Error> {
    // Typed before the command started: dropped. The newest size is the terminal's.
    let (mut cols, mut rows) = size;
    while let Ok(control) = controls.rx.try_recv() {
        if let Control::Resize(c, r) = control {
            (cols, rows) = (c, r);
        }
    }
    let channel = session
        .open_terminal_exec(line, RUN_TERM, cols.into(), rows.into(), cancel)
        .await?;
    progress(Progress {
        phase: "running".into(),
        done: 0,
        total: 0,
    });
    let (mut read, write) = channel.split();
    let write = Arc::new(write);
    let writer = tokio::spawn(forward(controls, write.clone()));
    let mut end = End::default();
    let mut tick = tokio::time::interval(CANCEL_POLL);
    let outcome = loop {
        tokio::select! {
            message = read.wait() => match message {
                // The connection went before the machine said how the command ended.
                None if !end.known() => break Err(network()),
                None | Some(ChannelMsg::Close) => break Ok(()),
                Some(ChannelMsg::Failure) => {
                    break Err(Error::refused(
                        Code::Invalid,
                        "the build machine refused to run the command",
                    ));
                }
                Some(message) => end.take(message, output),
            },
            _ = tick.tick() => if cancel.is_cancelled() {
                stop(&mut read, &write, &mut end, output).await;
                break Ok(());
            },
        }
    };
    writer.abort();
    let _ = timeout(Duration::from_millis(STEP_WAIT_MS), write.close()).await;
    outcome.map(|()| end.result())
}

/// `^C` and `INT`, the grace, then `KILL` and a short wait for the machine's word.
async fn stop(
    read: &mut ChannelReadHalf,
    write: &ChannelWriteHalf<Msg>,
    end: &mut End,
    output: &dyn Fn(&[u8]),
) {
    let grace = Instant::now() + Duration::from_millis(STOP_GRACE_MS);
    let step = Duration::from_millis(STEP_WAIT_MS);
    let _ = timeout(step, write.data(&[0x03u8][..])).await;
    let _ = timeout(step, write.signal(Sig::INT)).await;
    if ended_by(read, end, output, grace).await {
        return;
    }
    let _ = timeout(step, write.signal(Sig::KILL)).await;
    ended_by(
        read,
        end,
        output,
        Instant::now() + Duration::from_millis(KILL_WAIT_MS),
    )
    .await;
}

/// Reads the channel until it closes (`true`) or `deadline` passes (`false`).
async fn ended_by(
    read: &mut ChannelReadHalf,
    end: &mut End,
    output: &dyn Fn(&[u8]),
    deadline: Instant,
) -> bool {
    loop {
        match timeout_at(deadline, read.wait()).await {
            Err(_) => return false,
            Ok(None) | Ok(Some(ChannelMsg::Close)) => return true,
            Ok(Some(message)) => end.take(message, output),
        }
    }
}
