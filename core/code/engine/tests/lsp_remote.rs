//! A language server on a build machine (`lsp::remote`, Task 2b), against the loopback SSH
//! server (`support/ssh_server.rs`, built with `test-ssh`). The machine's "server" is this test
//! binary playing a `senko-fake-lsp` script (`pump::serve_if_fake`), started by a small wrapper
//! named like the catalogue's program (`pyright-langserver`) in a folder the machine's login
//! profile (`~/.profile`, read by `$SHELL -l`) puts first on `PATH`.
//!
//! Its own runner (`harness = false`): run one test with `cargo test --profile fast -p
//! senko-code-engine --features test-ssh --test lsp_remote -- <name>`.

#[path = "support/pump.rs"]
mod pump;
#[path = "support/ssh_server.rs"]
mod ssh_server;

use pump::fixture;
use senko_code_engine::git::{Credentials, Purpose};
use senko_code_engine::lsp::remote::{self, Peek, ServerPlan, ServerTarget};
use senko_code_engine::lsp::{
    ClientId, Event, LspHub, LspKind, LspRequest, MAX_PEEK_BYTES, MAX_STDERR_TAIL, ServerState,
    StopReason,
};
use senko_code_engine::progress::{CancelToken, Progress};
use senko_code_engine::remote::KnownHosts;
use senko_code_engine::workspace::{Code, Error, Pos, Workspace};
use serde_json::{Value, json};
use ssh_server::{Event as SshEvent, Options, SshServer, key_from_seed};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

const SEED: [u8; 32] = [7; 32];
const HOST: [u8; 32] = [0xa1; 32];
const OTHER_HOST: [u8; 32] = [0xb2; 32];
const PROJECT: &str = "3b0d1c52-9f8e-4b55-8a41-1d6c2f0e7a90";
const DEVICE: &str = "d2f4a6b8-0c1e-4f3a-9b7d-5e6f7a8b9c0d";
const MACHINE: &str = "6f1c2a8e-0b7d-4a4e-9d55-3f2c9a1b7e10";
/// The catalogue row the tests use: `pyright-langserver --stdio`.
const SERVER: &str = "pyright";
const PROGRAM: &str = "pyright-langserver";
const LONG: Duration = Duration::from_secs(30);
/// The machine's `PATH` after the tests' profiles: clean, absolute, outside the work folder.
const BASE_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

fn main() {
    if pump::serve_if_fake() {
        return;
    }
    let tests: &[(&str, fn())] = &[
        (
            "start_runs_exactly_the_planned_command",
            start_runs_exactly_the_planned_command,
        ),
        ("stale_plan_runs_nothing", stale_plan_runs_nothing),
        (
            "resolution_refuses_relative_and_project_paths",
            resolution_refuses_relative_and_project_paths,
        ),
        (
            "host_keys_stop_the_client_and_pin_nothing",
            host_keys_stop_the_client_and_pin_nothing,
        ),
        (
            "server_not_installed_is_no_server",
            server_not_installed_is_no_server,
        ),
        (
            "handshake_and_request_round_trip",
            handshake_and_request_round_trip,
        ),
        ("server_flood_stays_bounded", server_flood_stays_bounded),
        (
            "stop_and_project_close_end_the_remote_process",
            stop_and_project_close_end_the_remote_process,
        ),
        (
            "lost_connection_relaunches_then_stops",
            lost_connection_relaunches_then_stops,
        ),
        (
            "relaunch_with_a_changed_program_stops",
            relaunch_with_a_changed_program_stops,
        ),
        (
            "peek_reads_only_returned_external_files",
            peek_reads_only_returned_external_files,
        ),
        (
            "mirror_with_spaces_quotes_and_home_is_quoted",
            mirror_with_spaces_quotes_and_home_is_quoted,
        ),
        ("sync_and_restart_syncs_again", sync_and_restart_syncs_again),
        ("unconfigured_is_refused", unconfigured_is_refused),
        (
            "path_entries_in_reach_of_the_project_are_refused",
            path_entries_in_reach_of_the_project_are_refused,
        ),
        (
            "reconnect_retries_a_dropped_machine",
            reconnect_retries_a_dropped_machine,
        ),
        (
            "command_over_64_kib_is_refused",
            command_over_64_kib_is_refused,
        ),
        (
            "path_folder_made_by_the_sync_is_checked",
            path_folder_made_by_the_sync_is_checked,
        ),
        (
            "unusable_realpath_answer_stops_without_retry",
            unusable_realpath_answer_stops_without_retry,
        ),
        (
            "no_cd_hook_runs_in_the_project",
            no_cd_hook_runs_in_the_project,
        ),
        ("start_waits_for_a_busy_sync", start_waits_for_a_busy_sync),
    ];
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--list") {
        for (name, _) in tests {
            println!("{name}: test");
        }
        return;
    }
    let filters: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    let exact = args.iter().any(|a| a == "--exact");
    let chosen: Vec<_> = tests
        .iter()
        .filter(|(name, _)| {
            filters.is_empty()
                || filters.iter().any(|f| {
                    if exact {
                        name == f
                    } else {
                        name.contains(f.as_str())
                    }
                })
        })
        .collect();
    println!("\nrunning {} tests", chosen.len());
    let mut failed = Vec::new();
    for (name, test) in &chosen {
        let started = Instant::now();
        let ok = std::panic::catch_unwind(*test).is_ok();
        println!(
            "test {name} ... {} ({:.1} s)",
            if ok { "ok" } else { "FAILED" },
            started.elapsed().as_secs_f64()
        );
        if !ok {
            failed.push(*name);
        }
    }
    println!(
        "\ntest result: {}. {} passed; {} failed",
        if failed.is_empty() { "ok" } else { "FAILED" },
        chosen.len() - failed.len(),
        failed.len()
    );
    if !failed.is_empty() {
        println!("failures: {failed:?}");
        std::process::exit(101);
    }
}

// ---- fixture ----

struct Seeded;

impl Credentials for Seeded {
    fn github_token(&self, _: &str, _: &str, _: Purpose) -> Option<Zeroizing<String>> {
        panic!("a language server never asks for the GitHub token")
    }

    fn ssh_seed(&self) -> Option<Zeroizing<[u8; 32]>> {
        Some(Zeroizing::new(SEED))
    }
}

/// A build machine (trusted unless `untrusted`), a project folder with `a.py`, a state folder.
struct Fx {
    server: SshServer,
    state: tempfile::TempDir,
    dir: tempfile::TempDir,
    work_folder: String,
}

impl Fx {
    fn new() -> Fx {
        Fx::with_work_folder("~/builds")
    }

    fn with_work_folder(work_folder: &str) -> Fx {
        let fx = Fx::untrusted(work_folder);
        KnownHosts::open(fx.state.path())
            .unwrap()
            .trust("127.0.0.1", fx.server.port, &fx.server.fingerprint())
            .unwrap();
        fx
    }

    fn untrusted(work_folder: &str) -> Fx {
        let server = SshServer::start(Options {
            host_seed: HOST,
            authorized: vec![key_from_seed(&SEED).public_key().clone()],
            password_only: false,
        });
        let dir = tempfile::TempDir::new().unwrap();
        fs::create_dir(dir.path().join("project")).unwrap();
        fs::create_dir(dir.path().join("trash")).unwrap();
        let fx = Fx {
            server,
            state: tempfile::TempDir::new().unwrap(),
            dir,
            work_folder: work_folder.into(),
        };
        fx.write("a.py", "pri\n");
        // A clean PATH (the test Mac's own login PATH may hold a relative entry).
        fx.profile(&format!("PATH=\"{BASE_PATH}\"\nexport PATH\n"));
        fx
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("project").canonicalize().unwrap()
    }

    fn workspace(&self) -> Workspace {
        Workspace::open(self.root(), self.dir.path().join("trash")).unwrap()
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.dir.path().join("project").join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn home(&self) -> &Path {
        self.server.home()
    }

    /// The mirror as the plan shows it: the work folder with `~/` resolved, then `My-App`.
    fn mirror(&self) -> String {
        let rest = self.work_folder.strip_prefix("~/").unwrap();
        format!("{}/{rest}/My-App", self.home().display())
    }

    fn target(&self) -> ServerTarget {
        serde_json::from_value(self.target_json()).unwrap()
    }

    fn target_json(&self) -> Value {
        json!({
            "server": SERVER,
            "machine": {
                "id": MACHINE, "name": "Test Mac", "host": "127.0.0.1", "port": self.server.port,
                "user": "builder", "workFolder": self.work_folder,
            },
            "mirror": {"projectId": PROJECT, "deviceId": DEVICE, "name": "My App"},
        })
    }

    /// `~/.profile`, which the machine's login shell reads.
    fn profile(&self, text: &str) {
        fs::write(self.home().join(".profile"), text).unwrap();
    }

    /// Puts `$HOME/<folder>` first on the login shell's `PATH`.
    fn path_first(&self, folder: &str) {
        self.profile(&format!(
            "PATH=\"$HOME/{folder}:/usr/bin:/bin:/usr/sbin:/sbin\"\nexport PATH\n"
        ));
    }

    /// `$HOME/<folder>/pyright-langserver`: records its process id, then becomes the fake
    /// server playing `script` (or, for `None`, a process that never reads or answers).
    fn install(&self, folder: &str, script: Option<&str>) -> String {
        let dir = self.home().join(folder);
        fs::create_dir_all(&dir).unwrap();
        let exe = std::env::current_exe().unwrap();
        let body = match script {
            Some(script) => format!(
                "export SENKO_FAKE_LSP_SCRIPT='{}'\nexport SENKO_FAKE_LSP_RECORD=\"$HOME/record.jsonl\"\nexec '{}'\n",
                fixture(script).display(),
                exe.display()
            ),
            None => "exec /bin/sleep 600\n".to_string(),
        };
        let path = dir.join(PROGRAM);
        fs::write(
            &path,
            format!(
                "#!/bin/sh\necho $$ >> \"$HOME/pids\"\nprintf '%s' \"$PWD\" > \"$HOME/seen-cwd\"\nprintf '%s' \"$PATH\" > \"$HOME/seen-path\"\nprintf '%s\\n' \"$@\" > \"$HOME/seen-args\"\n{body}"
            ),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path.display().to_string()
    }

    /// The usual machine: the fake playing `script` in `~/tools`, first on `PATH`.
    fn installed(script: &str) -> (Fx, String) {
        let fx = Fx::new();
        let program = fx.install("tools", Some(script));
        fx.path_first("tools");
        (fx, program)
    }

    fn plan(&self) -> Result<ServerPlan, Error> {
        remote::plan(
            &self.target(),
            &Seeded,
            Some(self.state.path()),
            &CancelToken::new(),
        )
    }

    fn start(&self, hub: &Arc<LspHub>, plan: &ServerPlan) -> Result<ClientId, Error> {
        self.start_target(hub, &self.target(), plan)
    }

    fn start_target(
        &self,
        hub: &Arc<LspHub>,
        target: &ServerTarget,
        plan: &ServerPlan,
    ) -> Result<ClientId, Error> {
        remote::start(
            hub,
            &self.root(),
            target,
            plan,
            Arc::new(Seeded),
            Some(self.state.path()),
            &|_: Progress| {},
            &CancelToken::new(),
        )
    }

    /// The server processes started so far, oldest first.
    fn pids(&self) -> Vec<i32> {
        fs::read_to_string(self.home().join("pids"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.trim().parse().ok())
            .collect()
    }

    /// The fake's record (`{"dir","message"}` lines), every process.
    fn record(&self) -> Vec<Value> {
        fs::read_to_string(self.home().join("record.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    fn known_hosts(&self) -> Option<String> {
        fs::read_to_string(self.state.path().join("known_hosts.json")).ok()
    }

    /// How many times the machine was asked to run exactly `command`.
    fn ran(&self, command: &str) -> usize {
        self.server
            .commands()
            .iter()
            .filter(|c| c.as_str() == command)
            .count()
    }
}

/// `s` as one shell word, the way the person's shell will read it back (the test's own
/// oracle, char by char: `'` as `'\''`, `\` as `'\\'`).
fn q(s: &str) -> String {
    let mut word = String::from("'");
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

/// The line the machine must get for `program --stdio` in `mirror`.
/// The ruled shape: the login shell runs its profile (no `cd`), then a plain `/bin/sh` changes
/// into the mirror and runs the program under `env` with exactly the checked `PATH`.
fn expected_line(mirror: &str, search_path: &str, program: &str) -> String {
    let inner = format!(
        "cd {} && exec /usr/bin/env PATH={} {} {}",
        q(mirror),
        q(search_path),
        q(program),
        q("--stdio")
    );
    format!(
        "exec \"$SHELL\" -lc {}",
        q(&format!("exec /bin/sh -c {}", q(&inner)))
    )
}

/// Splits a script of our own shape into its words: words apart by single spaces outside
/// quotes, each of plain characters, single-quoted runs and `\x` escapes; panics on a `\`
/// inside quotes (the fish rule) or anything else.
fn words(script: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut quoted = false;
    let mut chars = script.chars();
    while let Some(c) = chars.next() {
        match (quoted, c) {
            (_, '\'') => quoted = !quoted,
            (true, '\\') => panic!("a backslash inside single quotes: fish reads it as an escape"),
            (true, c) => out.last_mut().unwrap().push(c),
            (false, '\\') => out
                .last_mut()
                .unwrap()
                .push(chars.next().expect("a lone backslash")),
            (false, ' ') => out.push(String::new()),
            (false, c) if c.is_ascii_alphanumeric() || "/-_.=&$\"".contains(c) => {
                out.last_mut().unwrap().push(c)
            }
            (false, c) => panic!("unquoted {c:?} in {script:?}"),
        }
    }
    assert!(!quoted, "an unclosed quote");
    out
}

/// The three levels of a server line, read back: the login shell's script, `/bin/sh`'s
/// script, and the server's words (`cd`, mirror, `&&`, `exec`, `env`, `PATH=…`, program,
/// args).
fn levels(line: &str) -> Vec<String> {
    let outer = words(line);
    assert_eq!(outer[..3], ["exec", "\"$SHELL\"", "-lc"], "{line}");
    assert_eq!(outer.len(), 4);
    let middle = words(&outer[3]);
    assert_eq!(middle[..3], ["exec", "/bin/sh", "-c"], "{}", outer[3]);
    assert_eq!(middle.len(), 4);
    words(&middle[3])
}

fn code(result: Result<impl std::fmt::Debug, Error>) -> Code {
    result.expect_err("refused").code()
}

/// Waits (pumping the hub as a host does) until `client`'s state matches `want`.
fn wait_state(
    hub: &LspHub,
    client: ClientId,
    limit: Duration,
    want: impl Fn(&ServerState) -> bool,
) -> ServerState {
    let end = Instant::now() + limit;
    loop {
        if let Ok(state) = hub.state(client)
            && want(&state)
        {
            return state;
        }
        assert!(
            Instant::now() < end,
            "timed out; state {:?}; log {:?}",
            hub.state(client),
            hub.log(client)
        );
        hub.wait(Duration::from_millis(100));
    }
}

fn ready(hub: &LspHub, client: ClientId) {
    wait_state(hub, client, LONG, |s| *s == ServerState::Ready);
}

fn stopped(reason: &StopReason) -> impl Fn(&ServerState) -> bool + '_ {
    move |s| matches!(s, ServerState::Stopped { reason: r } if r == reason)
}

/// Polls `done` (pumping the hub) for up to `limit`.
fn eventually(hub: &LspHub, limit: Duration, what: &str, done: impl Fn() -> bool) {
    let end = Instant::now() + limit;
    while !done() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        hub.wait(Duration::from_millis(50));
    }
}

fn alive(pid: i32) -> bool {
    rustix::process::Pid::from_raw(pid)
        .is_some_and(|p| rustix::process::test_kill_process(p).is_ok())
}

/// Every command line the machine ran that starts a server (not the `command -v` or `$HOME`
/// lookups).
/// SFTP requests that write or remove (a plan's and a start's `realpath` reads are fine).
fn sftp_writes(fx: &Fx) -> Vec<String> {
    fx.server
        .sftp_ops()
        .into_iter()
        .filter(|op| {
            !op.starts_with("realpath ") && !op.starts_with("stat ") && !op.starts_with("lstat ")
        })
        .collect()
}

fn server_lines(fx: &Fx) -> Vec<String> {
    fx.server
        .commands()
        .into_iter()
        .filter(|c| c.contains(" && exec "))
        .collect()
}

// ---- tests ----

/// The plan shows the machine, the mirror, the resolved program and the full line; it syncs
/// nothing and runs only lookups. Start syncs, then runs exactly that line, once.
fn start_runs_exactly_the_planned_command() {
    let (fx, program) = Fx::installed("basic.json");
    let plan = fx.plan().expect("plan");
    let mirror = fx.mirror();
    assert_eq!(plan.server, SERVER);
    assert_eq!(plan.display_name, "Pyright");
    assert_eq!(plan.machine_id, MACHINE);
    assert_eq!(plan.machine_name, "Test Mac");
    assert_eq!(
        plan.destination,
        format!("builder@127.0.0.1:{}", fx.server.port)
    );
    assert_eq!(plan.mirror, mirror);
    assert_eq!(plan.program, program);
    assert_eq!(
        plan.search_path,
        format!("{}/tools:{BASE_PATH}", fx.home().display())
    );
    assert_eq!(plan.argv, vec![program.clone(), "--stdio".to_string()]);
    assert_eq!(
        plan.command,
        expected_line(&mirror, &plan.search_path, &program)
    );
    // The plan wrote nothing and started nothing.
    assert!(sftp_writes(&fx).is_empty(), "the plan synced");
    assert!(server_lines(&fx).is_empty(), "the plan started a server");
    assert!(fx.pids().is_empty());
    for c in fx.server.commands() {
        assert!(
            c == "printf '%s' \"$HOME\""
                || c.contains("command -v")
                || c.ends_with(r#"printf '\''%s'\'' "$PATH"'"#),
            "the plan ran {c:?}"
        );
    }
    // The card's JSON round-trips (the host hands the plan back at start).
    let shown = serde_json::to_value(&plan).unwrap();
    assert_eq!(shown["command"], plan.command);
    let back: ServerPlan = serde_json::from_value(shown).unwrap();
    assert_eq!(back, plan);

    let hub = Arc::new(LspHub::new());
    let client = fx.start(&hub, &plan).expect("start");
    ready(&hub, client);
    assert_eq!(server_lines(&fx), vec![plan.command.clone()]);
    assert_eq!(fx.ran(&plan.command), 1);
    assert_eq!(fx.pids().len(), 1);
    // Synced before it ran: the project's file is in the mirror.
    assert_eq!(
        fs::read_to_string(Path::new(&mirror).join("a.py")).unwrap(),
        "pri\n"
    );
    let first_exec = fx
        .server
        .events()
        .iter()
        .position(|e| *e == SshEvent::Exec(plan.command.clone()))
        .unwrap();
    let last_sftp = fx
        .server
        .events()
        .iter()
        .rposition(|e| matches!(e, SshEvent::Sftp(_)))
        .unwrap();
    assert!(
        last_sftp < first_exec,
        "the server started before the sync ended"
    );
    // Nothing a client should never ask for.
    assert!(
        !fx.server
            .events()
            .iter()
            .any(|e| matches!(e, SshEvent::Unwanted(_) | SshEvent::Pty(..))),
        "{:?}",
        fx.server.events()
    );
    hub.stop(client).unwrap();
}

/// A plan that no longer matches what would run is `stale`, and no server runs.
fn stale_plan_runs_nothing() {
    let (fx, _) = Fx::installed("basic.json");
    let plan = fx.plan().unwrap();
    let hub = Arc::new(LspHub::new());

    // Another program now comes first on the machine.
    fx.install("tools2", Some("basic.json"));
    fx.path_first("tools2");
    assert_eq!(code(fx.start(&hub, &plan)), Code::Stale);
    assert!(server_lines(&fx).is_empty(), "{:?}", fx.server.commands());
    assert!(fx.pids().is_empty());
    assert!(hub.clients().is_empty());

    // The same program, but the machine's PATH changed since the card: stale.
    fx.profile(&format!(
        "PATH=\"$HOME/tools:/opt:{BASE_PATH}\"\nexport PATH\n"
    ));
    assert_eq!(code(fx.start(&hub, &plan)), Code::Stale);
    assert!(server_lines(&fx).is_empty());
    assert!(sftp_writes(&fx).is_empty(), "synced for a stale plan");

    // A plan edited by hand (a program the machine never named) is stale too.
    fx.path_first("tools");
    let mut edited = plan.clone();
    edited.program = "/bin/sh".into();
    edited.argv[0] = "/bin/sh".into();
    assert_eq!(code(fx.start(&hub, &edited)), Code::Stale);
    let mut edited = plan.clone();
    edited.command.push_str("; touch /tmp/x");
    assert_eq!(code(fx.start(&hub, &edited)), Code::Stale);

    // Another project name: another mirror. Refused before anything is synced.
    let mut target = fx.target();
    target.mirror.name = "Other".into();
    fx.server.clear_events();
    assert_eq!(code(fx.start_target(&hub, &target, &plan)), Code::Stale);
    assert!(sftp_writes(&fx).is_empty(), "synced for a stale plan");
    // Another machine (port): refused before connecting.
    let mut target = fx.target();
    target.machine.port = fx.server.port.wrapping_add(1).max(1);
    assert_eq!(code(fx.start_target(&hub, &target, &plan)), Code::Stale);
    // Another server row.
    let mut target = fx.target();
    target.server = "gopls".into();
    assert_eq!(code(fx.start_target(&hub, &target, &plan)), Code::Stale);
    assert!(server_lines(&fx).is_empty());
    assert!(hub.clients().is_empty());

    // The plan still matching runs.
    let client = fx.start(&hub, &plan).expect("start");
    ready(&hub, client);
    hub.stop(client).unwrap();
}

/// `command -v` answers that are not a clean absolute path outside the work folder are
/// refused: the server is then "not installed" and nothing runs.
fn resolution_refuses_relative_and_project_paths() {
    let fx = Fx::new();
    let refused = |profile: &str| {
        fx.profile(profile);
        let result = fx.plan();
        assert_eq!(code(result), Code::NoServer, "accepted with {profile:?}");
        assert!(server_lines(&fx).is_empty());
    };
    // A shell function: `command -v` prints the bare name. A login shell that rejects a
    // hyphen in a function name (dash) fails its profile instead, which is refused as a
    // bad PATH; either way nothing runs.
    fx.profile(&format!("PATH={BASE_PATH}\n{PROGRAM}() {{ :; }}\n"));
    let function = code(fx.plan());
    assert!(
        matches!(function, Code::NoServer | Code::BadPath),
        "a shell function was accepted: {function:?}"
    );
    assert!(server_lines(&fx).is_empty());
    // An alias.
    refused(&format!("PATH={BASE_PATH}\nalias {PROGRAM}=/bin/true\n"));
    // A clean PATH folder whose program is a link into the mirror (its real path is there).
    fx.install("builds/My-App/bin", Some("basic.json"));
    fs::create_dir_all(fx.home().join("links")).unwrap();
    std::os::unix::fs::symlink(
        fx.home().join("builds/My-App/bin").join(PROGRAM),
        fx.home().join("links").join(PROGRAM),
    )
    .unwrap();
    refused(&format!("PATH=\"$HOME/links:{BASE_PATH}\"\nexport PATH\n"));
    // A folder name with a line break: the PATH itself is refused.
    fx.install("odd\nname", Some("basic.json"));
    fx.profile(&format!(
        "PATH=\"$HOME/odd\nname:{BASE_PATH}\"\nexport PATH\n"
    ));
    assert_eq!(code(fx.plan()), Code::BadPath);
    // The plain case is accepted.
    fx.install("elsewhere", Some("basic.json"));
    fx.path_first("elsewhere");
    assert_eq!(
        fx.plan().unwrap().program,
        format!("{}/elsewhere/{PROGRAM}", fx.home().display())
    );
    assert!(fx.pids().is_empty());
}

/// The server runs in the mirror and finds its own tools (`env node`, `cargo`, `go`) through
/// `PATH`: an entry that is empty, relative (`.` included) or in the work folder or the mirror
/// (by name, other letter case, or real path) would run the project's files. The plan and the
/// start refuse it (`badPath`, `detail.pathEntry` names the kind), and nothing runs.
fn path_entries_in_reach_of_the_project_are_refused() {
    let fx = Fx::new();
    fx.install("tools", Some("basic.json"));
    fx.install("builds/Other/bin", Some("basic.json"));
    std::os::unix::fs::symlink(
        fx.home().join("builds/Other/bin"),
        fx.home().join("linkdir"),
    )
    .unwrap();
    let refused = |entries: &str, kind: &str| {
        fx.profile(&format!("PATH=\"{entries}\"\nexport PATH\n"));
        let error = fx.plan().expect_err(entries);
        assert_eq!(error.code(), Code::BadPath, "{entries}: {error:?}");
        assert_eq!(
            error.detail().and_then(|d| d["pathEntry"].as_str()),
            Some(kind),
            "{entries}"
        );
        assert!(
            !error.to_string().contains("/usr/sbin"),
            "the PATH is in the message"
        );
        assert!(server_lines(&fx).is_empty());
    };
    refused(&format!(":$HOME/tools:{BASE_PATH}"), "empty");
    refused(&format!("$HOME/tools:{BASE_PATH}:"), "empty");
    refused(&format!("$HOME/tools::{BASE_PATH}"), "empty");
    refused(
        &format!("$HOME/tools:./node_modules/.bin:{BASE_PATH}"),
        "relative",
    );
    refused(&format!("$HOME/tools:.:{BASE_PATH}"), "relative");
    refused(&format!("$HOME/tools:bin:{BASE_PATH}"), "relative");
    refused(
        &format!("$HOME/tools:~/.dotnet/tools:{BASE_PATH}"),
        "relative",
    );
    refused(
        &format!("$HOME/tools:$HOME/x/../tools:{BASE_PATH}"),
        "relative",
    );
    refused(
        &format!("$HOME/tools:$HOME/builds/My-App/bin:{BASE_PATH}"),
        "project",
    );
    refused(
        &format!("$HOME/tools:$HOME/builds/Other/bin:{BASE_PATH}"),
        "project",
    );
    refused(
        &format!("$HOME/tools:$HOME/BUILDS/My-App/bin:{BASE_PATH}"),
        "project",
    );
    // A link to a folder in the work folder.
    refused(&format!("$HOME/tools:$HOME/linkdir:{BASE_PATH}"), "project");
    // The work folder itself is a link: its real path counts too.
    fs::rename(fx.home().join("builds"), fx.home().join("real-builds")).unwrap();
    std::os::unix::fs::symlink(fx.home().join("real-builds"), fx.home().join("builds")).unwrap();
    refused(
        &format!("$HOME/tools:$HOME/real-builds/Other/bin:{BASE_PATH}"),
        "project",
    );
    fs::remove_file(fx.home().join("builds")).unwrap();
    fs::rename(fx.home().join("real-builds"), fx.home().join("builds")).unwrap();

    // A clean PATH (a missing folder in it is fine) plans and starts.
    fx.profile(&format!(
        "PATH=\"$HOME/tools:$HOME/missing:{BASE_PATH}\"\nexport PATH\n"
    ));
    let plan = fx.plan().expect("a clean PATH");
    assert_eq!(
        plan.search_path,
        format!("{h}/tools:{h}/missing:{BASE_PATH}", h = fx.home().display())
    );
    // Turned bad between the card and the tap: refused before anything is synced or run.
    fx.profile(&format!(
        "PATH=\":$HOME/tools:$HOME/missing:{BASE_PATH}\"\nexport PATH\n"
    ));
    let hub = Arc::new(LspHub::new());
    assert_eq!(code(fx.start(&hub, &plan)), Code::BadPath);
    assert!(sftp_writes(&fx).is_empty());
    assert!(server_lines(&fx).is_empty());
    fx.profile(&format!(
        "PATH=\"$HOME/tools:$HOME/missing:{BASE_PATH}\"\nexport PATH\n"
    ));
    let client = fx.start(&hub, &plan).expect("start");
    ready(&hub, client);

    // Turned bad while it runs: the relaunch stops instead of running.
    fx.profile(&format!(
        "PATH=\"$HOME/tools:.:$HOME/missing:{BASE_PATH}\"\nexport PATH\n"
    ));
    fx.server.cut();
    let state = wait_state(&hub, client, LONG, |s| {
        matches!(s, ServerState::Stopped { .. })
    });
    assert_eq!(
        state,
        ServerState::Stopped {
            reason: StopReason::MachineUnreachable("badPath".into())
        }
    );
    assert_eq!(server_lines(&fx).len(), 1);
}

/// A relaunch whose machine is unreachable once tries again on the hub's backoff and runs the
/// same line when it is back.
fn reconnect_retries_a_dropped_machine() {
    let (fx, _) = Fx::installed("basic.json");
    let hub = Arc::new(LspHub::new());
    let plan = fx.plan().unwrap();
    let client = fx.start(&hub, &plan).unwrap();
    ready(&hub, client);
    fx.server.refuse_next(1);
    fx.server.cut();
    wait_state(&hub, client, LONG, |s| {
        matches!(s, ServerState::Restarting { attempt: 2 })
    });
    ready(&hub, client);
    assert_eq!(fx.ran(&plan.command), 2, "{:?}", fx.server.commands());
    hub.stop(client).unwrap();
}

/// An unknown or changed host key: plan and start refuse with the code, a running client stops
/// with `MachineUnreachable("hostKey…")`, and nothing is ever pinned.
fn host_keys_stop_the_client_and_pin_nothing() {
    let fx = Fx::untrusted("~/builds");
    fx.install("tools", Some("basic.json"));
    fx.path_first("tools");
    assert_eq!(code(fx.plan()), Code::HostKeyUnknown);
    assert!(!fx.server.saw_auth(), "authenticated past an unknown key");
    assert_eq!(fx.known_hosts(), None, "pinned a key");

    KnownHosts::open(fx.state.path())
        .unwrap()
        .trust("127.0.0.1", fx.server.port, &fx.server.fingerprint())
        .unwrap();
    let pinned = fx.known_hosts();
    let plan = fx.plan().unwrap();
    let hub = Arc::new(LspHub::new());

    // Changed before the start.
    fx.server.set_host_seed(OTHER_HOST);
    fx.server.clear_events();
    assert_eq!(code(fx.start(&hub, &plan)), Code::HostKeyChanged);
    assert!(!fx.server.saw_auth());
    assert!(sftp_writes(&fx).is_empty());
    assert_eq!(fx.known_hosts(), pinned);

    // Changed while it runs: the relaunch's reconnect stops the client.
    fx.server.set_host_seed(HOST);
    let client = fx.start(&hub, &plan).unwrap();
    ready(&hub, client);
    fx.server.set_host_seed(OTHER_HOST);
    fx.server.cut();
    let state = wait_state(&hub, client, LONG, |s| {
        matches!(s, ServerState::Stopped { .. })
    });
    assert_eq!(
        state,
        ServerState::Stopped {
            reason: StopReason::MachineUnreachable("hostKeyChanged".into())
        }
    );
    assert_eq!(fx.ran(&plan.command), 1, "ran again past a changed key");
    assert_eq!(fx.known_hosts(), pinned, "pinned the new key");
}

/// No candidate on the machine: `noServer`, for the plan and for a start whose program went.
fn server_not_installed_is_no_server() {
    let fx = Fx::new();
    let refused = fx.plan().expect_err("planned without a server");
    assert_eq!(refused.code(), Code::NoServer);
    assert!(!refused.to_string().to_lowercase().contains("linux"));

    let program = fx.install("tools", Some("basic.json"));
    fx.path_first("tools");
    let plan = fx.plan().unwrap();
    fs::remove_file(&program).unwrap();
    let hub = Arc::new(LspHub::new());
    assert_eq!(code(fx.start(&hub, &plan)), Code::NoServer);
    assert!(server_lines(&fx).is_empty());
    assert!(hub.clients().is_empty());
}

/// Through SSH: `initialize` with the mirror as the root, the open file, a completion answered,
/// and a definition whose URI maps back to the project path.
fn handshake_and_request_round_trip() {
    let (fx, _) = Fx::installed("basic.json");
    let mut ws = fx.workspace();
    let buffer = ws.open_file("a.py").unwrap().id;
    let hub = ws.hub();
    let plan = fx.plan().unwrap();
    let client = fx.start(&hub, &plan).unwrap();
    ready(&hub, client);
    let root_uri = format!("file://{}", fx.mirror());
    let saw = |method: &str| {
        fx.record()
            .iter()
            .any(|r| r["dir"] == "in" && r["message"]["method"] == method)
    };
    eventually(&hub, LONG, "didOpen", || saw("textDocument/didOpen"));
    let record = fx.record();
    let init = record
        .iter()
        .find(|r| r["message"]["method"] == "initialize")
        .unwrap();
    assert_eq!(init["message"]["params"]["rootUri"], root_uri);
    let open = record
        .iter()
        .find(|r| r["message"]["method"] == "textDocument/didOpen")
        .unwrap();
    assert_eq!(
        open["message"]["params"]["textDocument"]["uri"],
        format!("{root_uri}/a.py")
    );
    assert_eq!(open["message"]["params"]["textDocument"]["text"], "pri\n");

    let mut ask = |kind: LspKind| {
        let ticket = ws
            .lsp_request(LspRequest {
                buffer,
                revision: ws.info(buffer).unwrap().revision,
                pos: Pos { line: 0, col: 3 },
                kind,
            })
            .unwrap();
        let end = Instant::now() + LONG;
        loop {
            for event in hub.wait(Duration::from_millis(100)) {
                match event {
                    Event::Result {
                        ticket: t, result, ..
                    } if t == ticket => return result,
                    Event::Failed { ticket: t, reason } if t == ticket => panic!("{reason}"),
                    _ => {}
                }
            }
            assert!(Instant::now() < end, "no answer");
        }
    };
    let completion = ask(LspKind::Completion);
    assert_eq!(completion["items"][0]["label"], "print");
    // The answer names the project file by its project path, never the machine's URI.
    let definition = ask(LspKind::Definition)["locations"].clone();
    assert_eq!(definition[0]["path"], "a.py");
    assert!(definition[0].get("uri").is_none(), "{definition}");
    hub.stop(client).unwrap();
}

/// A server that floods stderr, notifications or one huge message: the hub's bounds hold
/// over SSH (log tail, memory, `Flood`), and the client keeps working or stops itself only.
fn server_flood_stays_bounded() {
    // 50 MiB of stderr.
    let (fx, _) = Fx::installed("flood-stderr.json");
    let hub = Arc::new(LspHub::new());
    let plan = fx.plan().unwrap();
    let client = fx.start(&hub, &plan).unwrap();
    eventually(&hub, Duration::from_secs(120), "the flood's end", || {
        hub.log(client)
            .unwrap_or_default()
            .contains(senko_fake_lsp::FLOOD_DONE)
    });
    let log = hub.log(client).unwrap();
    assert!(log.len() <= MAX_STDERR_TAIL, "log {} bytes", log.len());
    assert!(
        hub.memory_bytes() < 1 << 20,
        "hub {} bytes",
        hub.memory_bytes()
    );
    hub.stop(client).unwrap();

    // 100,000 publishes.
    let (fx, _) = Fx::installed("flood-notify.json");
    let hub = Arc::new(LspHub::new());
    let plan = fx.plan().unwrap();
    let client = fx.start(&hub, &plan).unwrap();
    let mut diagnostics_events = 0usize;
    let end = Instant::now() + Duration::from_secs(120);
    while !hub.log(client).unwrap_or_default().contains("flood done") {
        assert!(Instant::now() < end, "no flood end");
        for event in hub.wait(Duration::from_millis(100)) {
            if matches!(event, Event::Diagnostics { .. }) {
                diagnostics_events += 1;
            }
        }
    }
    let (stored, _) = hub.diagnostics(None, senko_code_engine::lsp::Severity::Hint);
    assert_eq!(stored.len(), 3);
    assert!(diagnostics_events < 10_000, "{diagnostics_events} events");
    assert!(hub.memory_bytes() < 1 << 20);
    hub.stop(client).unwrap();

    // One 9 MiB message: Flood, from its header.
    let (fx, _) = Fx::installed("oversized.json");
    let hub = Arc::new(LspHub::new());
    let plan = fx.plan().unwrap();
    let client = fx.start(&hub, &plan).unwrap();
    wait_state(&hub, client, LONG, stopped(&StopReason::Flood));
    assert!(hub.memory_bytes() < 1 << 20);
    eventually(&hub, LONG, "the flooding process to end", || {
        fx.pids().iter().all(|&p| !alive(p))
    });
}

/// The person's stop ends the process (answered `shutdown`, then `exit`); a server that never
/// answers is ended 2 s later (TERM); closing the project (the hub dropped) ends it too.
fn stop_and_project_close_end_the_remote_process() {
    // Answered stop.
    let (fx, _) = Fx::installed("basic.json");
    let hub = Arc::new(LspHub::new());
    let plan = fx.plan().unwrap();
    let client = fx.start(&hub, &plan).unwrap();
    ready(&hub, client);
    let pid = fx.pids()[0];
    assert!(alive(pid));
    hub.stop(client).unwrap();
    eventually(
        &hub,
        Duration::from_secs(10),
        "the stopped server to end",
        || !alive(pid),
    );
    assert!(
        fx.record()
            .iter()
            .any(|r| r["dir"] == "in" && r["message"]["method"] == "exit")
    );

    // A server that never reads or answers.
    let fx = Fx::new();
    fx.install("tools", None);
    fx.path_first("tools");
    let hub = Arc::new(LspHub::new());
    let plan = fx.plan().unwrap();
    let client = fx.start(&hub, &plan).unwrap();
    eventually(&hub, LONG, "the process", || !fx.pids().is_empty());
    let pid = fx.pids()[0];
    let stopped_at = Instant::now();
    hub.stop(client).unwrap();
    eventually(
        &hub,
        Duration::from_secs(10),
        "the silent server to end",
        || !alive(pid),
    );
    assert!(
        stopped_at.elapsed() >= Duration::from_millis(1_500),
        "ended before the 2 s grace"
    );
    assert!(
        fx.server
            .events()
            .contains(&SshEvent::Signal("TERM".into()))
    );

    // Project close: the workspace and every hub handle dropped.
    let (fx, _) = Fx::installed("basic.json");
    let ws = fx.workspace();
    let hub = ws.hub();
    let plan = fx.plan().unwrap();
    let client = fx.start(&hub, &plan).unwrap();
    ready(&hub, client);
    let pid = fx.pids()[0];
    drop(ws);
    let closed_at = Instant::now();
    drop(hub);
    while alive(pid) {
        assert!(
            closed_at.elapsed() < Duration::from_secs(10),
            "the server outlived the project"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    // It ended on its input's end, not on the signals after the grace.
    assert!(
        closed_at.elapsed() < Duration::from_millis(1_500),
        "ended only after {:?}",
        closed_at.elapsed()
    );

    // Final review M2: the close stops every server even while another holder of the hub (a
    // wait in flight) keeps it alive.
    let (fx, _) = Fx::installed("basic.json");
    let ws = fx.workspace();
    let hub = ws.hub();
    let held = hub.clone();
    let plan = fx.plan().unwrap();
    let client = fx.start(&hub, &plan).unwrap();
    ready(&hub, client);
    let pid = fx.pids()[0];
    drop(ws);
    hub.stop_all();
    drop(hub);
    eventually(
        &held,
        Duration::from_secs(10),
        "the server to end while the hub is still held",
        || !alive(pid),
    );
    assert!(
        held.state(client)
            .map_or(true, |s| matches!(s, ServerState::Stopped { .. })),
        "still running after the close"
    );
}

/// A connection that drops is an exit: the hub's relaunch reconnects and runs the identical
/// line; when the machine is gone the client stops with `MachineUnreachable`.
fn lost_connection_relaunches_then_stops() {
    let (fx, _) = Fx::installed("basic.json");
    let hub = Arc::new(LspHub::new());
    let plan = fx.plan().unwrap();
    let client = fx.start(&hub, &plan).unwrap();
    ready(&hub, client);
    fx.server.cut();
    wait_state(&hub, client, LONG, |s| {
        matches!(s, ServerState::Restarting { .. })
    });
    ready(&hub, client);
    assert_eq!(fx.ran(&plan.command), 2, "{:?}", fx.server.commands());
    assert_eq!(server_lines(&fx), vec![plan.command.clone(); 2]);
    // The mirror was synced once: a relaunch never syncs.
    let opens = fx
        .server
        .sftp_ops()
        .iter()
        .filter(|op| op.starts_with("open ") && op.contains("a.py"))
        .count();
    assert_eq!(opens, 1, "{:?}", fx.server.sftp_ops());

    // The machine goes away for good.
    let Fx {
        server, state, dir, ..
    } = fx;
    drop(server);
    let state_after = wait_state(&hub, client, Duration::from_secs(60), |s| {
        matches!(s, ServerState::Stopped { .. })
    });
    assert_eq!(
        state_after,
        ServerState::Stopped {
            reason: StopReason::MachineUnreachable("network".into())
        }
    );
    drop((state, dir));
}

/// A relaunch whose lookup now names another program does not run it: the client stops.
fn relaunch_with_a_changed_program_stops() {
    let (fx, _) = Fx::installed("basic.json");
    let hub = Arc::new(LspHub::new());
    let plan = fx.plan().unwrap();
    let client = fx.start(&hub, &plan).unwrap();
    ready(&hub, client);
    fx.install("tools2", Some("basic.json"));
    fx.path_first("tools2");
    fx.server.cut();
    let state = wait_state(&hub, client, LONG, |s| {
        matches!(s, ServerState::Stopped { .. })
    });
    assert_eq!(
        state,
        ServerState::Stopped {
            reason: StopReason::MachineUnreachable("stale".into())
        }
    );
    assert_eq!(server_lines(&fx), vec![plan.command.clone()]);
    assert_eq!(fx.pids().len(), 1);
}

/// Sends `kind` at `a.py` 0:3 through the hub (no workspace held) and waits for its answer:
/// the answering client and the shaped result.
fn ask(hub: &LspHub, ws: &Workspace, buffer: u64, kind: LspKind) -> (ClientId, Value) {
    let ticket = hub
        .request(&LspRequest {
            buffer,
            revision: ws.info(buffer).unwrap().revision,
            pos: Pos { line: 0, col: 3 },
            kind,
        })
        .unwrap();
    let end = Instant::now() + LONG;
    loop {
        for event in hub.wait(Duration::from_millis(100)) {
            match event {
                Event::Result {
                    client,
                    ticket: t,
                    result,
                    ..
                } if t == ticket => return (client, result),
                Event::Failed { ticket: t, reason } if t == ticket => panic!("{reason}"),
                _ => {}
            }
        }
        assert!(Instant::now() < end, "no answer");
    }
}

/// Peek takes no path: only a token the hub minted for an `External` location in a definition
/// or references answer of that running client. It reads that file on that client's machine,
/// at most 1 MiB, marks the text untrusted and names the file only. A made-up token, another
/// client's or another project's token, and a token after its client stopped are refused before
/// anything runs; answers never carry the machine path.
fn peek_reads_only_returned_external_files() {
    let fx = Fx::new();
    let home = fx.home().display().to_string();
    let lib = fx.home().join("lib");
    fs::create_dir_all(&lib).unwrap();
    fs::write(lib.join("dep.py"), "def dep():\n    pass\n").unwrap();
    fs::write(lib.join("big.txt"), vec![b'x'; MAX_PEEK_BYTES + 1]).unwrap();
    fs::write(lib.join("edge.txt"), vec![b'y'; MAX_PEEK_BYTES]).unwrap();
    fs::write(lib.join("nul.bin"), b"a\0b").unwrap();
    fs::write(lib.join("it's odd.py"), "odd\n").unwrap();
    fs::write(fx.home().join("secret.txt"), "never\n").unwrap();
    // A pipe: `head` on it would wait for a writer that never comes.
    assert!(
        std::process::Command::new("/usr/bin/mkfifo")
            .arg(lib.join("pipe"))
            .status()
            .unwrap()
            .success()
    );
    let at = |line: u32| json!({"start": {"line": line, "character": 0}, "end": {"line": line, "character": 1}});
    let loc = |uri: String| json!({"uri": uri, "range": at(0)});
    let locations: Vec<Value> = [
        "{{uri}}".to_string(),
        format!("file://{home}/lib/dep.py"),
        format!("file://{home}/lib/it%27s%20odd.py"),
        format!("file://{home}/lib/big.txt"),
        format!("file://{home}/lib/edge.txt"),
        format!("file://{home}/lib/nul.bin"),
        format!("file://{home}/lib/missing.py"),
        format!("file://{home}/lib"),
        format!("file://{home}/lib/pipe"),
        "https://evil.example/x.py".to_string(),
    ]
    .into_iter()
    .map(loc)
    .collect();
    let script = fx.dir.path().join("peek.json");
    fs::write(
        &script,
        json!({
            "capabilities": {"positionEncoding": "utf-16",
                "textDocumentSync": {"openClose": true, "change": 2},
                "definitionProvider": true, "hoverProvider": true},
            "on": {
                "textDocument/definition": {"result": locations},
                "textDocument/hover": {"result": {"contents": "x", "range": at(0),
                    "uri": format!("file://{home}/secret.txt")}},
            },
        })
        .to_string(),
    )
    .unwrap();
    fx.install("tools", Some(script.to_str().unwrap()));
    fx.path_first("tools");
    let mut ws = fx.workspace();
    let buffer = ws.open_file("a.py").unwrap().id;
    let hub = ws.hub();
    let plan = fx.plan().unwrap();
    let client = fx.start(&hub, &plan).unwrap();
    ready(&hub, client);
    let saw_open = || {
        fx.record()
            .iter()
            .any(|r| r["dir"] == "in" && r["message"]["method"] == "textDocument/didOpen")
    };
    eventually(&hub, LONG, "didOpen", saw_open);

    let (answered, def) = ask(&hub, &ws, buffer, LspKind::Definition);
    assert_eq!(answered, client);
    let text = def.to_string();
    assert!(
        !text.contains(&home) && !text.contains("file:") && !text.contains("evil"),
        "{text}"
    );
    assert_eq!(def["dropped"], 1, "{def}");
    let def = def["locations"].as_array().unwrap().clone();
    assert_eq!(def.len(), 9, "the refused one dropped: {def:?}");
    assert_eq!(def[0]["path"], "a.py");
    let token = |name: &str| -> String {
        let found = def.iter().find(|l| l["name"] == name).expect(name);
        let token = found["external"].as_str().unwrap().to_string();
        assert!(found.get("path").is_none() && found.get("uri").is_none());
        assert_eq!(token.len(), 32);
        token
    };
    // Not a location answer: no token, the outside file dropped.
    let (_, hover) = ask(&hub, &ws, buffer, LspKind::Hover);
    assert!(
        hover.get("uri").is_none() && hover.get("external").is_none(),
        "{hover}"
    );
    assert!(!hover.to_string().contains("secret"), "{hover}");

    let peek = |client: ClientId, token: &str| -> Result<Peek, Error> {
        remote::peek(
            &hub,
            client,
            token,
            &Seeded,
            Some(fx.state.path()),
            &CancelToken::new(),
        )
    };
    let sftp = fx.server.sftp_ops().len();
    let shown = peek(client, &token("dep.py")).unwrap();
    assert_eq!(shown.name, "dep.py");
    assert_eq!(shown.untrusted_text, "def dep():\n    pass\n");
    let json = serde_json::to_value(&shown).unwrap();
    assert_eq!(
        json,
        json!({"name": "dep.py", "untrustedText": "def dep():\n    pass\n"})
    );
    let line = fx.server.commands().last().unwrap().clone();
    assert!(
        line.contains(&format!("head -c {} -- ", MAX_PEEK_BYTES + 1)),
        "{line}"
    );
    // Quoting holds for a name with a quote and a space.
    assert_eq!(
        peek(client, &token("it's odd.py")).unwrap().untrusted_text,
        "odd\n"
    );
    assert_eq!(code(peek(client, &token("big.txt"))), Code::Limit);
    assert_eq!(
        peek(client, &token("edge.txt"))
            .unwrap()
            .untrusted_text
            .len(),
        MAX_PEEK_BYTES
    );
    assert_eq!(code(peek(client, &token("nul.bin"))), Code::Binary);
    assert_eq!(code(peek(client, &token("missing.py"))), Code::NotFile);
    assert_eq!(code(peek(client, &token("lib"))), Code::NotFile);
    let began = Instant::now();
    assert_eq!(code(peek(client, &token("pipe"))), Code::NotFile);
    assert!(began.elapsed() < Duration::from_secs(5), "waited on a pipe");
    let unconfigured = remote::peek(
        &hub,
        client,
        &token("dep.py"),
        &Seeded,
        None,
        &CancelToken::new(),
    );
    assert_eq!(code(unconfigured), Code::NotConfigured);
    // Read-only: no peek wrote anything on the machine.
    assert_eq!(fx.server.sftp_ops().len(), sftp, "a peek used SFTP");

    // Refused before anything runs.
    let before = fx.server.commands().len();
    for made_up in [
        "0".repeat(32),
        String::new(),
        format!("{home}/secret.txt"),
        format!("file://{home}/secret.txt"),
    ] {
        assert_eq!(code(peek(client, &made_up)), Code::BadRequest, "{made_up}");
    }
    assert_eq!(
        fx.server.commands().len(),
        before,
        "a refused peek ran something"
    );
    // Another client of the same project, a client that does not exist.
    let other = fx.start(&hub, &plan).unwrap();
    ready(&hub, other);
    assert_eq!(code(peek(other, &token("dep.py"))), Code::BadRequest);
    assert_eq!(code(peek(other + 100, &token("dep.py"))), Code::NoServer);
    // Another project's hub, with its own running client.
    let ws2 = fx.workspace();
    let hub2 = ws2.hub();
    let client2 = fx.start(&hub2, &plan).unwrap();
    ready(&hub2, client2);
    let before2 = fx.server.commands().len();
    let elsewhere = remote::peek(
        &hub2,
        client2,
        &token("dep.py"),
        &Seeded,
        Some(fx.state.path()),
        &CancelToken::new(),
    );
    assert_eq!(code(elsewhere), Code::BadRequest);
    assert_eq!(fx.server.commands().len(), before2);
    // Stopped: its tokens die with it.
    hub.stop(client).unwrap();
    assert_eq!(code(peek(client, &token("dep.py"))), Code::NoServer);
    assert_eq!(
        fx.server.commands().len(),
        before2,
        "a refused peek ran something"
    );
    hub.stop(other).unwrap();
    hub2.stop(client2).unwrap();
}

/// A work folder with spaces, both quotes, `$` and a leading `~/`, a program folder and a
/// `PATH` entry that also have backslashes: every level of the line reads back exactly (no
/// backslash inside single quotes at any level: the fish rule), the machine's real `/bin/sh`
/// runs it, and the server gets exactly the planned folder, `PATH` and arguments. A mirror
/// with a backslash can't be a server root: refused before anything is synced or run.
fn mirror_with_spaces_quotes_and_home_is_quoted() {
    let fx = Fx::with_work_folder("~/it's a \"dir\" $x");
    let program = fx.install("to'ol\\s \"$q\"", Some("basic.json"));
    let odd_entry = format!("{}/odd 'p' \"$y\" \\z", fx.home().display());
    // In the profile's double quotes: `\"`, `\$` and `\\` for the literal characters.
    fx.profile(&format!(
        "PATH=\"$HOME/to'ol\\\\s \\\"\\$q\\\":$HOME/odd 'p' \\\"\\$y\\\" \\\\z:{BASE_PATH}\"\nexport PATH\n"
    ));
    let plan = fx.plan().unwrap();
    let mirror = fx.mirror();
    assert!(mirror.starts_with(&fx.home().display().to_string()));
    assert!(mirror.ends_with("/it's a \"dir\" $x/My-App"));
    assert!(program.ends_with("/to'ol\\s \"$q\"/pyright-langserver"));
    let search = format!(
        "{}/to'ol\\s \"$q\":{odd_entry}:{BASE_PATH}",
        fx.home().display()
    );
    assert_eq!(plan.search_path, search);
    assert_eq!(plan.mirror, mirror);
    assert_eq!(plan.program, program);
    assert_eq!(plan.command, expected_line(&mirror, &search, &program));
    assert_eq!(
        levels(&plan.command),
        vec![
            "cd".to_string(),
            mirror.clone(),
            "&&".into(),
            "exec".into(),
            "/usr/bin/env".into(),
            format!("PATH={search}"),
            program.clone(),
            "--stdio".into(),
        ]
    );

    let hub = Arc::new(LspHub::new());
    let client = fx.start(&hub, &plan).unwrap();
    ready(&hub, client);
    // The machine got the plan's bytes, and its shells handed the server exactly that.
    assert_eq!(server_lines(&fx), vec![plan.command.clone()]);
    let seen = |name: &str| fs::read_to_string(fx.home().join(name)).unwrap();
    assert_eq!(seen("seen-cwd"), mirror);
    assert_eq!(seen("seen-path"), search);
    assert_eq!(seen("seen-args"), "--stdio\n");
    assert!(Path::new(&mirror).join("a.py").is_file());
    hub.stop(client).unwrap();

    // A backslash in the work folder.
    let odd = Fx::with_work_folder("~/back\\slash");
    odd.install("tools", Some("basic.json"));
    odd.path_first("tools");
    assert_eq!(code(odd.plan()), Code::BadPath);
    let mut forged = plan.clone();
    forged.destination = format!("builder@127.0.0.1:{}", odd.server.port);
    assert_eq!(code(odd.start(&hub, &forged)), Code::BadPath);
    assert!(sftp_writes(&odd).is_empty(), "synced");
    assert!(server_lines(&odd).is_empty(), "ran");
}

/// "Sync and restart": the old client stops, the mirror is synced again (the new file is
/// there) and the same planned line runs as a new client.
fn sync_and_restart_syncs_again() {
    let (fx, _) = Fx::installed("basic.json");
    let hub = Arc::new(LspHub::new());
    let plan = fx.plan().unwrap();
    let client = fx.start(&hub, &plan).unwrap();
    ready(&hub, client);
    fx.write("b.py", "new\n");
    assert!(!Path::new(&fx.mirror()).join("b.py").exists());
    // A client of another row (or machine) is never stopped by mistake.
    let mut other = fx.target();
    other.server = "gopls".into();
    let wrong = remote::sync_and_restart(
        &hub,
        client,
        &fx.root(),
        &other,
        &plan,
        Arc::new(Seeded),
        Some(fx.state.path()),
        &|_: Progress| {},
        &CancelToken::new(),
    );
    assert_eq!(code(wrong), Code::BadRequest);
    assert_eq!(hub.state(client).unwrap(), ServerState::Ready);
    let again = remote::sync_and_restart(
        &hub,
        client,
        &fx.root(),
        &fx.target(),
        &plan,
        Arc::new(Seeded),
        Some(fx.state.path()),
        &|_: Progress| {},
        &CancelToken::new(),
    )
    .unwrap();
    assert_ne!(again, client);
    ready(&hub, again);
    assert_eq!(
        fs::read_to_string(Path::new(&fx.mirror()).join("b.py")).unwrap(),
        "new\n"
    );
    assert_eq!(fx.ran(&plan.command), 2);
    assert!(!matches!(
        hub.state(client),
        Ok(ServerState::Ready | ServerState::Starting)
    ));
    hub.stop(again).unwrap();
}

/// Without the host's state folder (`SE_CONFIGURE`) nothing connects.
fn unconfigured_is_refused() {
    let (fx, _) = Fx::installed("basic.json");
    let refused = remote::plan(&fx.target(), &Seeded, None, &CancelToken::new());
    assert_eq!(code(refused), Code::NotConfigured);
    let plan = fx.plan().unwrap();
    fx.server.clear_events();
    let hub = Arc::new(LspHub::new());
    let refused = remote::start(
        &hub,
        &fx.root(),
        &fx.target(),
        &plan,
        Arc::new(Seeded),
        None,
        &|_: Progress| {},
        &CancelToken::new(),
    );
    assert_eq!(code(refused), Code::NotConfigured);
    assert!(fx.server.events().is_empty(), "{:?}", fx.server.events());
}

/// A sync of the same project to that machine in progress (a Run's): the start waits for its
/// turn (Phase 4's `busy`), then syncs and runs.
fn start_waits_for_a_busy_sync() {
    let (fx, _) = Fx::installed("basic.json");
    let plan = fx.plan().unwrap();
    let (held_tx, held) = std::sync::mpsc::channel::<()>();
    let (go, go_rx) = std::sync::mpsc::channel::<()>();
    let (root, target, state) = (fx.root(), fx.target(), fx.state.path().to_path_buf());
    let other = std::thread::spawn(move || {
        senko_code_engine::hooks::__set_hook(Some(Box::new(move |step| {
            if step == "sync-turn" {
                held_tx.send(()).unwrap();
                go_rx.recv().unwrap();
            }
        })));
        senko_code_engine::remote::sync_machine(
            &root,
            &target.mirror,
            &target.machine,
            &Seeded,
            &state,
            &|_: Progress| {},
            &CancelToken::new(),
        )
    });
    held.recv().unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(700));
        go.send(()).unwrap();
    });
    let began = Instant::now();
    let hub = Arc::new(LspHub::new());
    let client = fx.start(&hub, &plan).expect("start after the other sync");
    assert!(
        began.elapsed() >= Duration::from_millis(600),
        "did not wait: {:?}",
        began.elapsed()
    );
    release.join().unwrap();
    other.join().unwrap().expect("the other sync");
    ready(&hub, client);
    assert_eq!(fx.ran(&plan.command), 1);
    hub.stop(client).unwrap();
}

/// A `PATH` whose quoting would make the line longer than the machine takes (64 KiB): the plan
/// refuses it (never cut), and nothing runs.
fn command_over_64_kib_is_refused() {
    let fx = Fx::new();
    fx.install("tools", Some("basic.json"));
    // Five missing folders of 250 quotes each: each quote grows about 64-fold over three levels.
    let quotes = "'".repeat(250);
    let entries: Vec<String> = (0..5).map(|i| format!("$HOME/{quotes}{i}")).collect();
    fx.profile(&format!(
        "PATH=\"$HOME/tools:{}:{BASE_PATH}\"\nexport PATH\n",
        entries.join(":")
    ));
    assert_eq!(code(fx.plan()), Code::Limit);
    assert!(server_lines(&fx).is_empty());
    // Two such folders fit.
    fx.profile(&format!(
        "PATH=\"$HOME/tools:{}:{BASE_PATH}\"\nexport PATH\n",
        entries[..2].join(":")
    ));
    let plan = fx.plan().expect("under 64 KiB");
    assert!(plan.command.len() <= 64 << 10);
}

/// A `PATH` folder that did not exist at the check (a link of the person's into the mirror,
/// dangling until the first sync makes the mirror) is checked again after the sync, before the
/// server runs.
fn path_folder_made_by_the_sync_is_checked() {
    let (fx, _) = Fx::installed("basic.json");
    fx.write("bin/tool", "x\n");
    std::os::unix::fs::symlink(fx.home().join("builds/My-App"), fx.home().join("devlink")).unwrap();
    fx.profile(&format!(
        "PATH=\"$HOME/tools:$HOME/devlink/bin:{BASE_PATH}\"\nexport PATH\n"
    ));
    let plan = fx.plan().expect("the folder does not exist yet");
    let hub = Arc::new(LspHub::new());
    let refused = fx
        .start(&hub, &plan)
        .expect_err("ran with a PATH into the mirror");
    assert_eq!(refused.code(), Code::BadPath);
    assert_eq!(
        refused.detail().and_then(|d| d["pathEntry"].as_str()),
        Some("project")
    );
    assert!(Path::new(&fx.mirror()).join("bin/tool").is_file(), "synced");
    assert!(server_lines(&fx).is_empty(), "ran");
    assert!(hub.clients().is_empty());
}

/// An SFTP `realpath` answer the engine can't use is `invalid`, not `network`: the plan says so,
/// and a relaunch stops at once instead of retrying.
fn unusable_realpath_answer_stops_without_retry() {
    let (fx, _) = Fx::installed("basic.json");
    let plan = fx.plan().unwrap();
    let hub = Arc::new(LspHub::new());
    let client = fx.start(&hub, &plan).unwrap();
    ready(&hub, client);
    fx.server.garble_realpath(true);
    assert_eq!(code(fx.plan()), Code::Invalid);
    let cut_at = Instant::now();
    fx.server.cut();
    let state = wait_state(&hub, client, LONG, |s| {
        matches!(s, ServerState::Stopped { .. })
    });
    assert_eq!(
        state,
        ServerState::Stopped {
            reason: StopReason::MachineUnreachable("invalid".into())
        }
    );
    assert!(cut_at.elapsed() < Duration::from_secs(4), "retried");
    assert_eq!(fx.ran(&plan.command), 1);
}

/// The login shell never changes into the project: a hook on `cd` (here a `cd` function in the
/// profile, as zsh `chpwd` or fish PWD handlers would be) never runs for the server.
fn no_cd_hook_runs_in_the_project() {
    let (fx, _) = Fx::installed("basic.json");
    fx.profile(&format!(
        "PATH=\"$HOME/tools:{BASE_PATH}\"\nexport PATH\ncd() {{ echo \"$1\" >> \"$HOME/hooked\"; command cd \"$@\"; }}\n"
    ));
    let plan = fx.plan().unwrap();
    let hub = Arc::new(LspHub::new());
    let client = fx.start(&hub, &plan).unwrap();
    ready(&hub, client);
    let hooked = fs::read_to_string(fx.home().join("hooked")).unwrap_or_default();
    assert!(
        !hooked.contains("My-App"),
        "the login shell went into the project: {hooked:?}"
    );
    hub.stop(client).unwrap();
}
