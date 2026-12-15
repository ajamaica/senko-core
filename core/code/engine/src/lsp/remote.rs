//! A language server on the person's build machine (Task 2b): the start card's plan, the
//! tapped start, the SSH channel as the hub's `Transport`, "Sync and restart", and the peek.
//!
//! **Only the person's tap starts a server.** Nothing here starts one on its own: `plan`
//! connects and looks things up but syncs and runs nothing; `start` runs exactly the plan it is
//! handed (the card the person tapped) and refuses `stale` when it no longer matches what would
//! run; the only other start is the hub's crash relaunch of that same line, inside the same
//! project open, up to `RESTART_LIMIT`. Senko's tools must never reach `start`, `plan`,
//! `sync_and_restart` or `peek`.
//!
//! **What runs.** The catalogue's candidates only (`ServerConfig::remote`), tried in order: the
//! first whose program `command -v` (run by the machine's login shell, from `/`) names as a
//! clean absolute path outside the work folder and the mirror, by name and by real path (SFTP
//! `realpath`, so a link from a clean folder into the project is refused too). That path and
//! the row's fixed words make the argv. The line (`server_line`): the login shell runs its
//! profile from the home folder with no `cd`, then hands off to a plain `/bin/sh -c`, which
//! changes into the mirror and runs the program under `/usr/bin/env` with exactly the checked
//! `PATH`. Every level is quoted with Phase 4's `quoted` (fish-safe at the outermost level, the
//! only one the login shell parses):
//!
//! ```text
//! exec "$SHELL" -lc 'exec /bin/sh -c '\''cd '\'''\\''\'''\''/Users/me/builds/My-App'\'''\\''\'''\'' && exec /usr/bin/env PATH='\'''\\''\'''\''/opt/homebrew/bin:/usr/bin:/bin'\'''\\''\'''\'' '\'''\\''\'''\''/opt/homebrew/bin/pyright-langserver'\'''\\''\'''\'' '\'''\\''\'''\''--stdio'\'''\\''\'''\'''\'''
//! ```
//!
//! No part of it comes from project files, server output or model output. The whole line is
//! the plan's `command` (at most `MAX_COMMAND_BYTES`, else `limit`: never cut).
//!
//! **The server's environment.** What the person's login profile sets (`JAVA_HOME`, `GOROOT`,
//! `DEVELOPER_DIR`, Homebrew, rustup), and shims on the login `PATH` (asdf, mise, pyenv, rbenv,
//! the rustup proxies), are there. What only a per-folder shell hook sets is NOT: direnv's
//! `.envrc`, `mise activate`'s per-folder `PATH`, a zsh `chpwd` or fish `PWD` handler. No `cd`
//! happens in the login shell, so no such hook runs in the project, and `sh -c` reads no
//! startup files. Servers that relied on them (pyright without a hook-made virtual
//! environment) give poorer results unless the project's own config names it.
//!
//! **`PATH`.** The server runs in the mirror, and its own lookups (`#!/usr/bin/env node`,
//! `cargo`, `swift`, `go`, `java`) search `PATH` from there. So the plan, the start and every
//! relaunch read the login shell's `PATH` (`printf '%s' "$PATH"` the same way) and refuse it
//! (`badPath`, `detail.pathEntry`: `empty`, `relative`, `project`, `unreadable`) when any entry
//! is empty, not a plain absolute folder (`.`, `bin`, `~/x`, `..`), or lies in the work folder
//! or the mirror by name or real path; after the sync every entry and the program are resolved
//! again (the sync may have made a folder an entry leads to). The server gets exactly that
//! `PATH` (`env PATH=`). It is part of the plan (`search_path`), so a change between the card
//! and the tap, or before a relaunch, is `stale`.
//!
//! What this does not close: the project's own files still decide what the server then runs on
//! the machine (toolchain files, plugins, wrappers, build definitions; shims reading version
//! files): the card says so; this module cannot narrow it. Real paths are compared ignoring
//! ASCII case, without Unicode normalization; a link swapped between the check and the run is
//! not caught.
//!
//! **Start, in order** (`start`): the plan's machine and server against the request (`stale`,
//! nothing connects); the sync's turn (`busy` waits, up to `BUSY_WAIT_MS`); connect (host key
//! first: `hostKeyUnknown`/`hostKeyChanged`, nothing pinned, ever); everything looked up again
//! (`survey`) and the whole plan compared (`badPath`, `noServer`, `stale`: nothing synced,
//! nothing runs); Phase 4's mirror sync; the program and `PATH` against the mirror's real path;
//! `exec` of the plan's line; then the hub's client.
//! The mirror is synced only here and at the person's "Sync and restart": never on save or
//! edit, never on a relaunch.
//!
//! **One connection, one thread per running server.** The thread owns its runtime, its
//! session and the channel; it is never an `SE_JOB_*` job. The hub's `Transport` side only
//! queues and signals (never blocks, never takes another lock): typing never waits on the
//! network. Input to the server is queued up to `MAX_OUTBOX_BYTES` (past it the client stops);
//! output is read only as fast as the hub takes it (`feed`, in `MAX_FEED_BYTES` pieces), so the
//! SSH window holds a fast server back; stderr goes to the hub's bounded log tail. The thread
//! holds the hub weakly: closing the project (the hub dropped) closes the transport.
//!
//! **Ending.** A channel that closes or a connection that drops is an exit (`LspHub::exited`);
//! the relaunch reconnects if needed (host key against the pins as they were at the tap),
//! looks everything up again and runs the identical line. A reconnect that fails for the
//! network is another exit (the hub's backoff, up to its limit; past it the client stops with
//! `MachineUnreachable("network")`); any other failure stops the client at once
//! (`MachineUnreachable` with the failure's code: `hostKeyChanged`, `auth`, `badPath`,
//! `noServer`, `stale` when the plan changed). The person's
//! stop, the restart limit or closing the project: queued frames go out, then EOF; a process
//! still there 2 s later gets `TERM`, then `KILL`, and the channel and connection close. The
//! caller never waits for any of it.
//!
//! Nothing here logs. Errors carry no command, path or machine output.

use super::config::{self, ServerConfig};
use super::{
    ClientId, Host, Launch, Link, LspHub, MAX_FEED_BYTES, MAX_OUTBOX_BYTES, PathMap, StopReason,
    Stream, Transport,
};
use crate::git::Credentials;
use crate::progress::{CancelToken, Progress};
use crate::remote::{
    KnownHosts, MAX_COMMAND_BYTES, Machine, Mirror, Prepared, Session, connect, host_name,
    login_line, mirror_path, prepare_sync, quoted, real_paths, remote_command, runtime, send_sync,
};
use crate::workspace::{Code, Error};
use russh::client::Msg;
use russh::{Channel, ChannelMsg, ChannelReadHalf, ChannelWriteHalf, Sig};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};
use tokio::sync::Notify;
use tokio::time::timeout;

/// Largest file a peek shows (one byte more is read, to know).
pub const MAX_PEEK_BYTES: usize = 1 << 20;
/// Longest program path a lookup may name.
pub const MAX_PROGRAM_BYTES: usize = 1024;
/// How long a start waits for a sync of the same project to that machine (a Run's) to end.
pub const BUSY_WAIT_MS: u64 = 60_000;
/// After the person's stop (or a close), how long the process has to end on its own.
pub const END_GRACE_MS: u64 = 2_000;
/// After `TERM`, how long before `KILL`; after `KILL`, how long before the channel closes.
const TERM_WAIT_MS: u64 = 500;
const KILL_WAIT_MS: u64 = 250;
/// Longest wait for one closing step (EOF, a signal request, the close) to go out.
const STEP_WAIT_MS: u64 = 250;
const BUSY_POLL_MS: u64 = 250;
/// Most bytes a `command -v` answer may have.
const LOOKUP_OUTPUT_BYTES: usize = 4096;
/// Longest path a peek reads.
const MAX_PEEK_PATH_BYTES: usize = 4096;
/// Most bytes of the machine's `PATH` read, and most entries in it.
const MAX_SEARCH_PATH_BYTES: usize = 16 << 10;
const MAX_SEARCH_PATH_ENTRIES: usize = 256;

/// What the host asks a plan or a start for: the catalogue row, the machine and the project's
/// mirror, as `SE_SYNC` and `SE_RUN_REMOTE` take them.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ServerTarget {
    /// The catalogue row's id (`pyright`).
    pub server: String,
    pub machine: Machine,
    pub mirror: Mirror,
}

impl ServerTarget {
    /// The row, after the machine and mirror pass their checks (`badRequest`).
    fn check(&self) -> Result<&'static ServerConfig, Error> {
        self.machine.check()?;
        self.mirror.check()?;
        config::config(&self.server)
            .ok_or_else(|| Error::refused(Code::BadRequest, "no such language server"))
    }
}

/// The start card: everything the person is shown, and the only thing `start` runs. Hand it
/// back to `start` unchanged; any field that no longer matches is `stale`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ServerPlan {
    /// The catalogue row's id.
    pub server: String,
    /// The server's own product name.
    pub display_name: String,
    pub machine_id: String,
    /// The person's name for the machine.
    pub machine_name: String,
    /// `user@host:port` (IPv6 in brackets).
    pub destination: String,
    /// The mirror's absolute path on the machine (`~/` resolved), the server's folder.
    pub mirror: String,
    /// The program the lookup named: absolute, clean, outside the work folder.
    pub program: String,
    /// What runs: `program` and the row's fixed words.
    pub argv: Vec<String>,
    /// The exact line the machine's login shell is given.
    pub command: String,
    /// The machine's `PATH`, as the login shell gives it to the server: every entry a plain
    /// absolute folder outside the work folder and the mirror (by name and by real path). The
    /// server's own lookups (`env node`, `cargo`, `go`) search it from the mirror.
    pub search_path: String,
}

/// A file on the machine outside the project, for the person to read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Peek {
    /// The file's name only (never its path on the machine).
    pub name: String,
    /// The file's text as the machine sent it (lossy UTF-8): untrusted. Show it as plain text
    /// with invisible characters made visible; never act on it, never save it, never hand it
    /// to Senko.
    pub untrusted_text: String,
}

fn stale() -> Error {
    Error::refused(
        Code::Stale,
        "what would run on the build machine changed since it was shown: check it again",
    )
}

fn not_configured() -> Error {
    Error::refused(
        Code::NotConfigured,
        "the build machine's host keys need SE_CONFIGURE first",
    )
}

fn configured(state_dir: Option<&Path>) -> Result<&Path, Error> {
    state_dir.ok_or_else(not_configured)
}

/// The stable name of an error's code (`hostKeyChanged`), for a stop reason.
fn code_name(error: &Error) -> String {
    serde_json::to_value(error.code())
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_else(|| "invalid".into())
}

/// `user@host:port`, the host as connected to.
fn destination(machine: &Machine) -> Result<String, Error> {
    let host = host_name(&machine.host)?;
    Ok(if host.contains(':') {
        format!("{}@[{host}]:{}", machine.user, machine.port)
    } else {
        format!("{}@{host}:{}", machine.user, machine.port)
    })
}

/// The mirror and the work folder on the machine, absolute (`~/` resolved), lexical.
struct Place {
    mirror: String,
    work_folder: String,
}

async fn place(
    session: &Session,
    target: &ServerTarget,
    cancel: &CancelToken,
) -> Result<Place, Error> {
    let mirror = mirror_path(&target.machine.work_folder, &target.mirror.name)?;
    let mirror = session.absolute(&mirror, cancel).await?;
    // The mirror is the server's root: a folder the path map can't hold (a `\` in it) could
    // never map a result back, so nothing starts in it.
    PathMap::new(PathBuf::from("/"), vec![mirror.clone()]).map_err(|_| {
        Error::refused(
            Code::BadPath,
            "a language server can't use a mirror whose path has a backslash: pick another work folder",
        )
    })?;
    // `mirror_path` is the work folder plus one name.
    let work_folder = match mirror.rsplit_once('/') {
        Some(("", _)) | None => "/".to_string(),
        Some((parent, _)) => parent.to_string(),
    };
    Ok(Place {
        mirror,
        work_folder,
    })
}

/// `path` is `root` or lies under it, compared ignoring ASCII case (case-insensitive disks)
/// and a final `/`. An empty root is `/`: everything is under it.
fn inside(path: &str, root: &str) -> bool {
    let root = root.trim_end_matches('/').to_ascii_lowercase();
    let path = path.trim_end_matches('/').to_ascii_lowercase();
    root.is_empty() || path == root || path.starts_with(&format!("{root}/"))
}

/// A lookup's answer as a program path, or `None`: one line, UTF-8, absolute, no control
/// character, every part a plain name (no empty, `.` or `..` part), at most
/// `MAX_PROGRAM_BYTES`, and not in or under any of `refused` (`inside`).
fn usable_program(stdout: &[u8], refused: &[&str]) -> Option<String> {
    let text = std::str::from_utf8(stdout).ok()?;
    let path = text.strip_suffix('\n').unwrap_or(text);
    if path.len() > MAX_PROGRAM_BYTES
        || !path.starts_with('/')
        || path.chars().any(char::is_control)
        // `env` would read `a=b` as a variable, not the program.
        || path.contains('=')
        || path[1..]
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == "..")
        || refused.iter().any(|root| inside(path, root))
    {
        return None;
    }
    Some(path.to_string())
}

fn unusable_server() -> Error {
    Error::refused(
        Code::NoServer,
        "the language server is not installed on the build machine in a usable place (only inside the project's work folder, or not as a plain absolute path)",
    )
}

/// The first candidate of the row whose program the machine names usably (`usable_program`),
/// as an argv: that path, then the candidate's fixed words. `noServer` when none is.
async fn resolve(
    session: &Session,
    config: &ServerConfig,
    refused: &[&str],
    cancel: &CancelToken,
) -> Result<Vec<String>, Error> {
    let mut unusable = false;
    for candidate in &config.remote.candidates {
        let Some(program) = candidate.first() else {
            continue;
        };
        let line = remote_command("/", &format!("command -v {}", quoted(program)))?;
        let found = session.exec(&line, LOOKUP_OUTPUT_BYTES, cancel).await?;
        if found.exit != Some(0) || found.stdout.is_empty() {
            continue;
        }
        match usable_program(&found.stdout, refused).filter(|_| !found.truncated) {
            Some(path) => {
                let mut argv = vec![path];
                argv.extend(candidate[1..].iter().cloned());
                return Ok(argv);
            }
            None => unusable = true,
        }
    }
    if unusable {
        return Err(unusable_server());
    }
    Err(Error::refused(
        Code::NoServer,
        "the language server is not installed on the build machine",
    ))
}

/// `badPath` for the machine's `PATH`, with `detail.pathEntry` the kind of entry (`empty`,
/// `relative`, `project`, `unreadable`). The message says which kind, never the entry or the
/// `PATH`.
fn path_refused(kind: &str) -> Error {
    let why = match kind {
        "empty" => "an empty entry, which searches the folder the server runs in (the project)",
        "relative" => {
            "an entry that is not a plain absolute folder (., a relative folder, ~ or ..), which can search the project"
        }
        "project" => "an entry inside the work folder or the project's mirror",
        _ => "more than Senko can read safely",
    };
    Error::Detailed {
        code: Code::BadPath,
        message: format!(
            "the build machine's PATH has {why}: fix PATH in your login profile there, then try again"
        ),
        detail: serde_json::json!({ "pathEntry": kind }),
    }
}

/// The login shell's `PATH` (read the way the lookups and the server get it: `$SHELL -lc`
/// from `/`), refused (`path_refused`) when any entry is empty, not a plain absolute folder,
/// or lies in `roots` by name.
async fn search_path(
    session: &Session,
    roots: &[&str],
    cancel: &CancelToken,
) -> Result<String, Error> {
    let line = remote_command("/", "printf '%s' \"$PATH\"")?;
    let read = session.exec(&line, MAX_SEARCH_PATH_BYTES, cancel).await?;
    if read.exit != Some(0) || read.truncated {
        return Err(path_refused("unreadable"));
    }
    let text = String::from_utf8(read.stdout).map_err(|_| path_refused("unreadable"))?;
    let entries: Vec<&str> = text.split(':').collect();
    if entries.len() > MAX_SEARCH_PATH_ENTRIES {
        return Err(path_refused("unreadable"));
    }
    for entry in &entries {
        if entry.is_empty() {
            return Err(path_refused("empty"));
        }
        if entry.chars().any(char::is_control) {
            return Err(path_refused("unreadable"));
        }
        if !entry.starts_with('/') || entry.split('/').any(|p| p == "." || p == "..") {
            return Err(path_refused("relative"));
        }
        if roots.iter().any(|root| inside(entry, root)) {
            return Err(path_refused("project"));
        }
    }
    Ok(text)
}

/// What the machine would run now: the plan as it would be, and the real paths of its program
/// and `PATH` entries (`None` for a missing folder), for the check against the mirror's real
/// path after the first sync.
struct Survey {
    plan: ServerPlan,
    /// The folders nothing may lie in: the work folder and mirror, by name and real path.
    roots: Vec<String>,
}

/// The real paths in `reals` (`[program, entry…]`) against `roots`: an entry under one is
/// `badPath` (`project`), the program (or no real path for it) `noServer`.
fn check_reals(reals: &[Option<String>], roots: &[&str]) -> Result<(), Error> {
    let under = |path: &str| roots.iter().any(|root| inside(path, root));
    if reals.iter().skip(1).flatten().any(|entry| under(entry)) {
        return Err(path_refused("project"));
    }
    match reals.first() {
        Some(Some(program)) if !under(program) => Ok(()),
        _ => Err(unusable_server()),
    }
}

/// Looks everything up (blocking nothing else; read-only): the mirror and work folder, the
/// `PATH`, the program, and over SFTP the real paths of all of them (links followed), so a link
/// from a clean folder into the work folder or the mirror is refused too. `extra` roots: the
/// mirror's real path once known.
async fn survey(
    session: &Session,
    target: &ServerTarget,
    config: &ServerConfig,
    extra: &[&str],
    cancel: &CancelToken,
) -> Result<Survey, Error> {
    let place = place(session, target, cancel).await?;
    let lexical = [place.work_folder.as_str(), place.mirror.as_str()];
    let search = search_path(session, &lexical, cancel).await?;
    let argv = resolve(session, config, &lexical, cancel).await?;
    let mut asked = vec![
        place.work_folder.clone(),
        place.mirror.clone(),
        argv[0].clone(),
    ];
    asked.extend(search.split(':').map(String::from));
    let mut reals = real_paths(session, &asked, cancel).await?;
    let found: Vec<String> = reals.drain(..2).flatten().collect();
    let mut roots: Vec<String> = lexical.iter().map(|r| r.to_string()).collect();
    roots.extend(found);
    roots.extend(extra.iter().map(|r| r.to_string()));
    let refs: Vec<&str> = roots.iter().map(String::as_str).collect();
    check_reals(&reals, &refs)?;
    Ok(Survey {
        plan: plan_of(target, config, &place.mirror, argv, search)?,
        roots,
    })
}

/// The server's line (the ruled shape): the login shell runs its profile from the home folder
/// with no `cd`, then hands off to a plain `/bin/sh -c` (no startup files, no hooks), which
/// changes into the mirror and runs the program under `/usr/bin/env` with exactly the checked
/// `PATH`:
///
/// `exec "$SHELL" -lc <q: exec /bin/sh -c <q: cd <q mirror> && exec /usr/bin/env PATH=<q PATH>
/// <q program> <q args…>>>`
///
/// Every level is Phase 4's `quoted` (`login_line` for the outermost), so each is one word with
/// no `\` inside quotes (fish-safe), and the inner ones are read only by `sh`. `badRequest` for a
/// control character anywhere or a relative mirror; `limit` past `MAX_COMMAND_BYTES` (never
/// cut).
fn server_line(mirror: &str, search_path: &str, argv: &[String]) -> Result<String, Error> {
    if !mirror.starts_with('/')
        || [mirror, search_path]
            .into_iter()
            .chain(argv.iter().map(String::as_str))
            .any(|w| w.chars().any(char::is_control))
    {
        return Err(Error::refused(
            Code::BadRequest,
            "the server's command line can't be written safely",
        ));
    }
    let words: Vec<String> = argv.iter().map(|w| quoted(w)).collect();
    let inner = format!(
        "cd {} && exec /usr/bin/env PATH={} {}",
        quoted(mirror),
        quoted(search_path),
        words.join(" ")
    );
    let line = login_line(&format!("exec /bin/sh -c {}", quoted(&inner)));
    if line.len() > MAX_COMMAND_BYTES {
        return Err(Error::Limit(
            "the language server's command line would be over 64 KiB once quoted: shorten PATH on the build machine".into(),
        ));
    }
    Ok(line)
}

fn plan_of(
    target: &ServerTarget,
    config: &ServerConfig,
    mirror: &str,
    argv: Vec<String>,
    search_path: String,
) -> Result<ServerPlan, Error> {
    Ok(ServerPlan {
        server: config.id.clone(),
        display_name: config.display_name.clone(),
        machine_id: target.machine.id.clone(),
        machine_name: target.machine.name.clone(),
        destination: destination(&target.machine)?,
        mirror: mirror.to_string(),
        program: argv[0].clone(),
        command: server_line(mirror, &search_path, &argv)?,
        argv,
        search_path,
    })
}

/// The plan's parts that need no connection still match the request.
fn same_target(
    plan: &ServerPlan,
    target: &ServerTarget,
    config: &ServerConfig,
) -> Result<bool, Error> {
    Ok(plan.server == config.id
        && plan.display_name == config.display_name
        && plan.machine_id == target.machine.id
        && plan.machine_name == target.machine.name
        && plan.destination == destination(&target.machine)?)
}

/// The start card's plan (blocking; its own connection, closed before it returns). Connects
/// (host key against the pins in `state_dir`; never pins), resolves the mirror's path, reads and
/// checks the login shell's `PATH`, looks the row's programs up with `command -v`, and reads the
/// real paths of the folders and the program (SFTP `realpath`). Writes nothing, syncs nothing,
/// starts nothing. Failures: `badRequest`, `notConfigured` (no `state_dir`), the connection's
/// (`hostKeyUnknown`, `hostKeyChanged`, `auth`, `network`, `cancelled`), `badPath` (the mirror,
/// or `PATH` with `detail.pathEntry`), `noServer` (no candidate usable).
pub fn plan(
    target: &ServerTarget,
    creds: &dyn Credentials,
    state_dir: Option<&Path>,
    cancel: &CancelToken,
) -> Result<ServerPlan, Error> {
    let config = target.check()?;
    let hosts = KnownHosts::open(configured(state_dir)?)?;
    let runtime = runtime()?;
    let result = runtime.block_on(async {
        let session = connect(&target.machine, creds, &hosts, cancel).await?;
        let result = survey(&session, target, config, &[], cancel)
            .await
            .map(|survey| survey.plan);
        session.close().await;
        result
    });
    // A name lookup still blocked in the system resolver is left to finish on its own.
    runtime.shutdown_background();
    result
}

/// The sync's turn, waiting while another sync of this project to that machine (a Run's)
/// holds it, up to `BUSY_WAIT_MS`.
fn prepare_waiting(
    root: &Path,
    target: &ServerTarget,
    state_dir: &Path,
    cancel: &CancelToken,
) -> Result<Prepared, Error> {
    let deadline = Instant::now() + Duration::from_millis(BUSY_WAIT_MS);
    loop {
        match prepare_sync(root, &target.mirror, &target.machine, state_dir, cancel) {
            Err(e)
                if e.code() == Code::Busy
                    && Instant::now() < deadline
                    && !cancel.is_cancelled() =>
            {
                std::thread::sleep(Duration::from_millis(BUSY_POLL_MS))
            }
            other => return other,
        }
    }
}

/// After connecting: what would run (`survey`) against the whole plan (`stale`, nothing
/// synced), the sync, the program and `PATH` against the mirror's real path, then `exec`.
/// Returns the channel and the mirror's real path.
#[allow(clippy::too_many_arguments)]
async fn launch(
    session: &Session,
    target: &ServerTarget,
    config: &ServerConfig,
    plan: &ServerPlan,
    prepared: Prepared,
    progress: &dyn Fn(Progress),
    cancel: &CancelToken,
) -> Result<(Channel<Msg>, String), Error> {
    let survey = survey(session, target, config, &[], cancel).await?;
    if survey.plan != *plan {
        return Err(stale());
    }
    let report = send_sync(prepared, session, progress, cancel).await?;
    // The first sync makes the mirror (and folders in it a PATH entry may lead to through a
    // link): the program and every entry are resolved again, against its real path too.
    let mut asked = vec![plan.program.clone()];
    asked.extend(plan.search_path.split(':').map(String::from));
    let reals = real_paths(session, &asked, cancel).await?;
    let mut roots: Vec<&str> = survey.roots.iter().map(String::as_str).collect();
    roots.push(&report.mirror);
    check_reals(&reals, &roots)?;
    let channel = session.open_exec(&plan.command, cancel).await?;
    Ok((channel, report.mirror))
}

/// Starts the server the person tapped (blocking until it runs; the server then lives on its
/// own thread). `plan` is the card they saw: it runs only if it still matches exactly (else
/// `stale`, and nothing runs). Syncs the project at `root` to its mirror first (Phase 4's
/// sync; another sync of it in progress is waited for). `creds` is the host's provider; the
/// device key is asked of it only after the host key passed, here and on each reconnect.
/// Returns the hub's client (`Host::Machine`).
///
/// Failures: `badRequest`, `notConfigured`, `stale`, `busy` (waited `BUSY_WAIT_MS`), the
/// connection's, the sync's (`notMirror`, `conflict`, `escapes`, ...), `noServer`, `invalid`
/// (the machine refused the command), the hub's `limit`.
#[allow(clippy::too_many_arguments)]
pub fn start(
    hub: &Arc<LspHub>,
    root: &Path,
    target: &ServerTarget,
    plan: &ServerPlan,
    creds: Arc<dyn Credentials>,
    state_dir: Option<&Path>,
    progress: &dyn Fn(Progress),
    cancel: &CancelToken,
) -> Result<ClientId, Error> {
    let config = target.check()?;
    let state_dir = configured(state_dir)?;
    if !same_target(plan, target, config)? {
        return Err(stale());
    }
    let hosts = KnownHosts::open(state_dir)?;
    // Before the sync reads anything: a file changed after this may differ on the machine.
    let copied_at = std::time::SystemTime::now();
    let prepared = prepare_waiting(root, target, state_dir, cancel)?;
    let runtime = runtime()?;
    let started = runtime.block_on(async {
        let session = connect(&target.machine, &*creds, &hosts, cancel).await?;
        match launch(&session, target, config, plan, prepared, progress, cancel).await {
            Ok((channel, real)) => Ok((session, channel, real)),
            Err(e) => {
                session.close().await;
                Err(e)
            }
        }
    });
    let (session, channel, real) = match started {
        Ok(started) => started,
        Err(e) => {
            runtime.shutdown_background();
            return Err(e);
        }
    };
    let shared = Arc::new(Shared::default());
    let mut server = Server {
        shared: shared.clone(),
        hub: Arc::downgrade(hub),
        client: None,
        session: Some(session),
        target: target.clone(),
        config,
        plan: plan.clone(),
        real: real.clone(),
        creds,
        hosts,
    };
    // The roots: the mirror as the line names it, and its real path (the sync's `realpath`).
    let paths = PathMap::new(root.to_path_buf(), vec![plan.mirror.clone(), real])
        .or_else(|_| PathMap::new(root.to_path_buf(), vec![plan.mirror.clone()]));
    let launch = Launch {
        argv: plan.argv.clone(),
        env: Vec::new(),
        cwd: plan.mirror.clone(),
        memory_mib: None,
    };
    let started = paths.and_then(|paths| {
        let spec = config.client_spec(&target.machine.id, paths, launch);
        hub.start(
            spec,
            Link::Transport(Box::new(MachineTransport {
                shared: shared.clone(),
            })),
        )
    });
    match &started {
        Ok(client) => {
            server.client = Some(*client);
            // Its peeks read files on this machine only.
            hub.set_machine(*client, target.machine.clone(), copied_at);
        }
        // The process runs already: the thread ends it (its transport was dropped).
        Err(_) => shared.close(),
    }
    // Set once the thread is done: the channel closed, its process's input ended.
    let finished = Arc::new(super::Finished::default());
    if let Ok(client) = &started {
        hub.set_finished(*client, finished.clone());
    }
    let done = finished.clone();
    let thread = std::thread::Builder::new()
        .name("senko-lsp-machine".into())
        .spawn(move || {
            runtime.block_on(server.serve(channel));
            runtime.shutdown_background();
            done.set();
        });
    if thread.is_err() {
        finished.set();
        // The closure (runtime, session, channel) is gone with the error: the connection
        // dropped, which ends the process's input.
        if let Ok(client) = started {
            let _ = hub.fail(
                client,
                StopReason::MachineUnreachable("the language server's thread".into()),
            );
        }
        return Err(Error::Io(
            "the language server's thread could not start".into(),
        ));
    }
    started
}

/// "Sync and restart" (the person's tap on a running or stopped server): stops `client` (its
/// process ends as on any stop) and starts the plan again, which syncs the mirror first.
/// Returns the new client. The same checks and failures as `start`.
#[allow(clippy::too_many_arguments)]
pub fn sync_and_restart(
    hub: &Arc<LspHub>,
    client: ClientId,
    root: &Path,
    target: &ServerTarget,
    plan: &ServerPlan,
    creds: Arc<dyn Credentials>,
    state_dir: Option<&Path>,
    progress: &dyn Fn(Progress),
    cancel: &CancelToken,
) -> Result<ClientId, Error> {
    // Only a client of this row on this machine; one already forgotten has nothing to stop.
    let host = Host::Machine {
        id: target.machine.id.clone(),
    };
    if let Some((_, server, on, _)) = hub.clients().into_iter().find(|c| c.0 == client)
        && (server != target.server || on != host)
    {
        return Err(Error::refused(
            Code::BadRequest,
            "that language server is another row's or another machine's",
        ));
    }
    let _ = hub.stop(client);
    start(hub, root, target, plan, creds, state_dir, progress, cancel)
}

fn bad_peek() -> Error {
    Error::refused(
        Code::BadPath,
        "only a file outside the project that a language server's result named can be shown",
    )
}

/// Reads a file on the build machine for the PERSON, who tapped a definition or reference
/// result that lies outside the project (a dependency's source). Blocking; its own connection.
///
/// Never give this to Senko's tools, the model, or anything not started by the person's tap.
/// It takes no path: only `token`, which the hub minted for an `External` location in a
/// definition or references answer of `client` (`results.rs`); the machine is the one `client`
/// runs on, and the path is the one that answer named. Any other token is `badRequest`, a client
/// that is not running `noServer`, both before connecting. The file is read with `head -c` (at
/// most `MAX_PEEK_BYTES`, else `limit`), read-only: nothing is written on the machine or the
/// device. `notFile` when it cannot be read as a file, `binary` for a NUL byte; `notConfigured`
/// and the connection's failures as `plan`. The text comes back as `Peek::untrusted_text`, with
/// the file's name only.
pub fn peek(
    hub: &LspHub,
    client: ClientId,
    token: &str,
    creds: &dyn Credentials,
    state_dir: Option<&Path>,
    cancel: &CancelToken,
) -> Result<Peek, Error> {
    let (machine, path) = hub.peek_target(client, token)?;
    if !path.starts_with('/')
        || path.len() > MAX_PEEK_PATH_BYTES
        || path.contains('\0')
        || path.chars().any(char::is_control)
    {
        return Err(bad_peek());
    }
    let machine = &machine;
    machine.check()?;
    let hosts = KnownHosts::open(configured(state_dir)?)?;
    let line = remote_command(
        "/",
        &format!(
            "test -f {path} && head -c {} -- {path}",
            MAX_PEEK_BYTES + 1,
            path = quoted(&path)
        ),
    )?;
    let runtime = runtime()?;
    let read = runtime.block_on(async {
        let session = connect(machine, creds, &hosts, cancel).await?;
        let read = session.exec(&line, MAX_PEEK_BYTES + 1, cancel).await;
        session.close().await;
        read
    });
    runtime.shutdown_background();
    let read = read?;
    if read.exit != Some(0) {
        return Err(Error::refused(
            Code::NotFile,
            "the file could not be read on the build machine",
        ));
    }
    if read.truncated || read.stdout.len() > MAX_PEEK_BYTES {
        return Err(Error::Limit("the file is larger than 1 MiB".into()));
    }
    if read.stdout.contains(&0) {
        return Err(Error::refused(Code::Binary, "the file is binary"));
    }
    Ok(Peek {
        name: path.rsplit('/').next().unwrap_or_default().to_string(),
        untrusted_text: String::from_utf8_lossy(&read.stdout).into_owned(),
    })
}

// ---------------------------------------------------------------------------------------------
// The running server: the hub's transport and the thread that owns the channel.

/// What the hub's side hands the thread.
#[derive(Default)]
struct Queue {
    /// Frames for the server's input, in order.
    frames: VecDeque<Vec<u8>>,
    /// Bytes in `frames` plus the one being written.
    bytes: usize,
    /// The hub's relaunch is due.
    relaunch: bool,
    /// The client stopped (or the hub dropped it): end the process.
    closed: bool,
    /// When the process must be gone by (2 s after the person's stop or the close).
    end_by: Option<Instant>,
}

#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    /// Wakes the thread's main loop (a close, a relaunch, a frame written).
    wake: Notify,
    /// Wakes the writer (a frame queued).
    frames: Notify,
    /// Stops a reconnect in progress when the client closes.
    cancel: CancelToken,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn end_soon(queue: &mut Queue) {
        if queue.end_by.is_none() {
            queue.end_by = Some(Instant::now() + Duration::from_millis(END_GRACE_MS));
        }
    }

    fn close(&self) {
        {
            let mut queue = self.lock();
            queue.closed = true;
            Self::end_soon(&mut queue);
        }
        self.cancel.cancel();
        self.wake.notify_one();
        self.frames.notify_one();
    }
}

/// The hub's side: queues and signals only (called under the hub's lock).
struct MachineTransport {
    shared: Arc<Shared>,
}

impl Transport for MachineTransport {
    fn send(&mut self, frame: Vec<u8>) -> Result<(), Error> {
        {
            let mut queue = self.shared.lock();
            if queue.closed {
                return Ok(());
            }
            if queue.bytes + frame.len() > MAX_OUTBOX_BYTES {
                return Err(Error::Limit(
                    "the build machine is not taking the language server's input".into(),
                ));
            }
            queue.bytes += frame.len();
            queue.frames.push_back(frame);
        }
        self.shared.frames.notify_one();
        Ok(())
    }

    fn close(&mut self) {
        self.shared.close();
    }

    fn stopping(&mut self) {
        Shared::end_soon(&mut self.shared.lock());
        self.shared.wake.notify_one();
    }

    fn relaunch(&mut self, _launch: &Launch) -> Result<(), Error> {
        // The line is the plan's, fixed at the tap: `_launch` is the same argv and folder.
        {
            let mut queue = self.shared.lock();
            // Whatever was queued was for the process that ended.
            queue.frames.clear();
            queue.bytes = 0;
            queue.relaunch = true;
        }
        self.shared.wake.notify_one();
        Ok(())
    }
}

impl Drop for MachineTransport {
    fn drop(&mut self) {
        self.shared.close();
    }
}

/// How a channel's life ended.
enum End {
    /// The process (or the connection) ended: an exit for the hub.
    Exited(Option<i32>),
    /// The grace after a stop or close passed with the process still there.
    Overdue(ChannelReadHalf, Arc<ChannelWriteHalf<Msg>>),
}

enum Control {
    Relaunch,
    Close,
}

struct Server {
    shared: Arc<Shared>,
    hub: Weak<LspHub>,
    /// `None` when the hub refused the client: the thread then only ends the process.
    client: Option<ClientId>,
    session: Option<Session>,
    target: ServerTarget,
    config: &'static ServerConfig,
    plan: ServerPlan,
    /// The mirror's real path (a root the program must not be under).
    real: String,
    creds: Arc<dyn Credentials>,
    /// The pins as they were at the tap: a key re-pinned since does not pass a reconnect.
    hosts: KnownHosts,
}

impl Server {
    async fn serve(mut self, channel: Channel<Msg>) {
        let mut next = Some(channel);
        loop {
            if let Some(current) = next.take() {
                match self.pump(current).await {
                    End::Overdue(read, write) => {
                        end_process(read, &write).await;
                        break;
                    }
                    End::Exited(code) => {
                        if !self.exited(code) {
                            break;
                        }
                    }
                }
            }
            if let Control::Close = self.control().await {
                break;
            }
            match self.relaunch().await {
                Ok(channel) => next = Some(channel),
                Err(error) => {
                    let closed = self.shared.lock().closed;
                    if closed {
                        break;
                    }
                    // The machine away: another exit, so the hub's backoff and limit apply
                    // (the tap covers relaunches up to the limit); past it, the stop says why.
                    if error.code() == Code::Network && self.restarts_left() > 0 {
                        if !self.exited(None) {
                            break;
                        }
                        continue;
                    }
                    // A host key, the lookup, `PATH` or the plan changed, or the limit: stop.
                    if let (Some(hub), Some(client)) = (self.hub.upgrade(), self.client) {
                        let _ = hub.fail(client, StopReason::MachineUnreachable(code_name(&error)));
                    }
                    break;
                }
            }
        }
        if let Some(session) = self.session.take() {
            session.close().await;
        }
    }

    fn restarts_left(&self) -> u32 {
        match (self.hub.upgrade(), self.client) {
            (Some(hub), Some(client)) => hub.restarts_left(client).unwrap_or(0),
            _ => 0,
        }
    }

    /// The process (or connection) ended: tells the hub. `false` when there is no hub or client.
    fn exited(&self, code: Option<i32>) -> bool {
        match (self.hub.upgrade(), self.client) {
            (Some(hub), Some(client)) => {
                let _ = hub.exited(client, code);
                true
            }
            _ => false,
        }
    }

    /// Bytes to the hub, at most `MAX_FEED_BYTES` at a time; `false` when the client is gone.
    fn feed(&self, stream: Stream, bytes: &[u8]) -> bool {
        let (Some(hub), Some(client)) = (self.hub.upgrade(), self.client) else {
            return false;
        };
        for piece in bytes.chunks(MAX_FEED_BYTES) {
            if let Err(e) = hub.feed(client, stream, piece)
                && e.code() == Code::NoServer
            {
                return false;
            }
        }
        true
    }

    /// Runs one channel: its output to the hub, queued frames to it (the writer task), until
    /// it ends or is overdue after a stop or close.
    async fn pump(&mut self, channel: Channel<Msg>) -> End {
        let (mut read, write) = channel.split();
        let write = Arc::new(write);
        let writer = tokio::spawn(write_frames(self.shared.clone(), write.clone()));
        let mut code = None;
        let mut eof_sent = false;
        let end = loop {
            let (closing, flushed, end_by) = {
                let queue = self.shared.lock();
                (queue.closed, queue.bytes == 0, queue.end_by)
            };
            if closing && flushed && !eof_sent {
                // Whatever was queued (the `exit` after `shutdown`) went out: end the input.
                let _ = timeout(Duration::from_millis(STEP_WAIT_MS), write.eof()).await;
                eof_sent = true;
            }
            let overdue = async {
                match end_by {
                    Some(at) => tokio::time::sleep_until(at.into()).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                message = read.wait() => match message {
                    Some(ChannelMsg::Data { data }) => {
                        if !self.feed(Stream::Stdout, &data) {
                            self.shared.close();
                        }
                    }
                    Some(ChannelMsg::ExtendedData { data, ext: 1 }) => {
                        if !self.feed(Stream::Stderr, &data) {
                            self.shared.close();
                        }
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => {
                        code = i32::try_from(exit_status).ok();
                    }
                    None | Some(ChannelMsg::Close) => break End::Exited(code),
                    Some(_) => {}
                },
                _ = self.shared.wake.notified() => {}
                _ = overdue => break End::Overdue(read, write.clone()),
            }
        };
        writer.abort();
        // A frame popped and not yet written when the writer stopped is gone with the channel.
        {
            let mut queue = self.shared.lock();
            queue.bytes = queue.frames.iter().map(Vec::len).sum();
        }
        end
    }

    /// Waits for the hub's word after an exit: a relaunch, or the end.
    async fn control(&self) -> Control {
        loop {
            {
                let mut queue = self.shared.lock();
                if queue.closed {
                    return Control::Close;
                }
                if std::mem::take(&mut queue.relaunch) {
                    return Control::Relaunch;
                }
            }
            self.shared.wake.notified().await;
        }
    }

    /// The hub's relaunch: the connection again if it went (host key against the tap's pins),
    /// everything looked up again (`survey`: mirror, `PATH`, program, real paths) and compared
    /// with the tapped plan (`stale`), then the identical line. Never syncs. The error's code is
    /// the stop reason.
    async fn relaunch(&mut self) -> Result<Channel<Msg>, Error> {
        let cancel = self.shared.cancel.clone();
        if self.session.as_ref().is_none_or(Session::is_closed) {
            self.session = None;
            let session = connect(&self.target.machine, &*self.creds, &self.hosts, &cancel).await?;
            self.session = Some(session);
        }
        let session = self.session.as_ref().expect("connected above");
        let survey = survey(session, &self.target, self.config, &[&self.real], &cancel).await?;
        if survey.plan != self.plan {
            return Err(stale());
        }
        session.open_exec(&self.plan.command, &cancel).await
    }
}

/// Queued frames to the server's input, one after the other (a server that does not read
/// holds this task, never the reader or the hub).
async fn write_frames(shared: Arc<Shared>, write: Arc<ChannelWriteHalf<Msg>>) {
    loop {
        let next = shared.lock().frames.pop_front();
        match next {
            Some(frame) => {
                let sent = write.data(&frame[..]).await.is_ok();
                {
                    let mut queue = shared.lock();
                    queue.bytes = queue.bytes.saturating_sub(frame.len());
                }
                shared.wake.notify_one();
                if !sent {
                    return;
                }
            }
            None => shared.frames.notified().await,
        }
    }
}

/// A process still there after the grace: `TERM`, then `KILL`, then the channel closes.
async fn end_process(mut read: ChannelReadHalf, write: &ChannelWriteHalf<Msg>) {
    let step = Duration::from_millis(STEP_WAIT_MS);
    let _ = timeout(step, write.eof()).await;
    let _ = timeout(step, write.signal(Sig::TERM)).await;
    if !ended_within(&mut read, Duration::from_millis(TERM_WAIT_MS)).await {
        let _ = timeout(step, write.signal(Sig::KILL)).await;
        ended_within(&mut read, Duration::from_millis(KILL_WAIT_MS)).await;
    }
    let _ = timeout(step, write.close()).await;
}

/// Reads (and drops) the channel until it closes (`true`) or `limit` passes.
async fn ended_within(read: &mut ChannelReadHalf, limit: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        match tokio::time::timeout_at(deadline, read.wait()).await {
            Err(_) => return false,
            Ok(None) | Ok(Some(ChannelMsg::Close)) => return true,
            Ok(Some(_)) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_must_be_clean_absolute_and_outside() {
        let refused = ["/home/me/builds", "/home/me/builds/My-App", "/private/m"];
        assert_eq!(
            usable_program(b"/usr/bin/gopls\n", &refused).as_deref(),
            Some("/usr/bin/gopls")
        );
        for bad in [
            &b"gopls\n"[..],
            b"./gopls\n",
            b"\n",
            b"",
            b"/usr/bin/gopls\n/usr/local/bin/gopls\n",
            b"/usr/bin/go\tpls\n",
            b"/usr/bin/go\x1bpls\n",
            b"/usr//bin/gopls\n",
            b"/usr/./bin/gopls\n",
            b"/usr/../bin/gopls\n",
            b"/home/me/builds/x/gopls\n",
            b"/HOME/ME/Builds/My-App/bin/gopls\n",
            b"/private/m/bin/gopls\n",
            b"/home/me/builds\n",
            b"alias gopls='/bin/true'\n",
            b"/usr/bin/\xffgopls\n",
        ] {
            assert_eq!(
                usable_program(bad, &refused),
                None,
                "{:?}",
                String::from_utf8_lossy(bad)
            );
        }
        // A sibling whose name only starts like the work folder is fine.
        assert!(usable_program(b"/home/me/builds2/gopls\n", &refused).is_some());
        assert!(usable_program(&[b'/'; MAX_PROGRAM_BYTES + 2], &[]).is_none());
    }

    /// The transport never blocks and never queues past `MAX_OUTBOX_BYTES`; after a close it
    /// drops what it is handed; a relaunch drops what was for the old process.
    #[test]
    fn transport_queue_is_bounded() {
        let shared = Arc::new(Shared::default());
        let mut transport = MachineTransport {
            shared: shared.clone(),
        };
        let frame = vec![b'x'; 1 << 20];
        let mut sent = 0;
        while transport.send(frame.clone()).is_ok() {
            sent += 1;
            assert!(sent <= MAX_OUTBOX_BYTES >> 20, "unbounded");
        }
        assert_eq!(sent, MAX_OUTBOX_BYTES >> 20);
        assert_eq!(
            transport.send(vec![b'y'; 1]).unwrap_err().code(),
            Code::Limit
        );
        transport.relaunch(&Launch::default()).unwrap();
        assert!(shared.lock().frames.is_empty());
        assert!(shared.lock().relaunch);
        transport.send(vec![b'z'; 10]).unwrap();
        assert_eq!(shared.lock().bytes, 10);
        drop(transport);
        assert!(shared.lock().closed, "dropping the transport closes it");
        assert!(shared.cancel.is_cancelled());
        assert!(shared.lock().end_by.is_some());
    }

    /// One word of single-quoted runs and `\x` escapes, read back; a `\` inside quotes (which
    /// fish would read as an escape) panics.
    fn unquote(word: &str) -> String {
        let mut out = String::new();
        let mut inside = false;
        let mut chars = word.chars();
        while let Some(c) = chars.next() {
            match (inside, c) {
                (_, '\'') => inside = !inside,
                (true, '\\') => panic!("a backslash inside quotes"),
                (true, c) => out.push(c),
                (false, '\\') => out.push(chars.next().unwrap()),
                (false, c) => panic!("unquoted {c:?}"),
            }
        }
        assert!(!inside);
        out
    }

    #[test]
    fn lines_quote_every_word() {
        let program = "/opt/it's/x\\y";
        let argv = vec![program.to_string(), "--stdio".to_string()];
        let path = "/a b/'q'/\\z:/usr/bin";
        let line = server_line("/m/a 'b'", path, &argv).unwrap();
        // Three levels, each one word whose quoted runs hold no backslash (the fish rule).
        let middle = unquote(line.strip_prefix("exec \"$SHELL\" -lc ").unwrap());
        let inner = unquote(middle.strip_prefix("exec /bin/sh -c ").unwrap());
        let (cd, run) = inner.split_once(" && exec /usr/bin/env PATH=").unwrap();
        assert_eq!(unquote(cd.strip_prefix("cd ").unwrap()), "/m/a 'b'");
        // The quoted words here hold no spaces outside quotes except between words.
        let (path_word, rest) = run
            .split_once("' '")
            .map(|(a, b)| (format!("{a}'"), format!("'{b}")))
            .unwrap();
        assert_eq!(unquote(&path_word), path);
        let words: Vec<String> = rest.split(' ').map(unquote).collect();
        assert_eq!(words, argv);
        assert!(server_line("relative", path, &argv).is_err());
        assert!(server_line("/m/a\nb", path, &argv).is_err());
        assert!(server_line("/m", "/a\nb", &argv).is_err());
        let long = format!("/{}", "'".repeat(2048));
        assert_eq!(
            server_line("/m", &long, &argv).unwrap_err().code(),
            Code::Limit
        );
        assert!(usable_program(b"/opt/a=b/gopls\n", &[]).is_none());
    }
}
