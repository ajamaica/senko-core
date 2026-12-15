//! Tests only: runs the scripted server (`senko-fake-lsp`) as a child process and moves its
//! bytes through `LspHub::feed` / `outbox` / `exited` the way a host does: a thread per output
//! stream feeding the hub, the outbox drained into the child's stdin on `Event::Outbox`, a new
//! child on `Event::Relaunch`, the child ended when the hub stops the client.
//!
//! The child is this test binary itself, playing the script through `senko_fake_lsp::run`
//! (`serve_if_fake`, first thing in `main`), so it is never a stale build. Set
//! `SENKO_FAKE_LSP=<path to a senko-fake-lsp binary>` to run that binary instead.
#![allow(dead_code)]

use senko_code_engine::lsp::{
    ClientId, ClientSpec, Event, Host, Launch, Link, LspHub, PathMap, ServerState, StopReason,
    Stream,
};
use serde_json::Value;
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

const SCRIPT_ENV: &str = "SENKO_FAKE_LSP_SCRIPT";
const RECORD_ENV: &str = "SENKO_FAKE_LSP_RECORD";

/// In a child started by the pump: plays the script and exits. Returns false in the test run.
pub fn serve_if_fake() -> bool {
    let Ok(script) = std::env::var(SCRIPT_ENV) else {
        return false;
    };
    let record = std::env::var(RECORD_ENV).ok().filter(|r| !r.is_empty());
    let code = senko_fake_lsp::run(Path::new(&script), record.as_deref().map(Path::new));
    std::process::exit(code);
}

/// `src/shared/code/lsp-fixtures/<name>`.
pub fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../code/lsp-fixtures")
        .join(name)
}

/// Frames one message.
pub fn frame(message: &Value) -> Vec<u8> {
    let body = message.to_string();
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(body.as_bytes());
    out
}

/// Splits framed bytes back into messages (bytes the client wrote, so well formed).
pub fn unframe(mut bytes: &[u8]) -> Vec<Value> {
    let mut out = Vec::new();
    while let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
        let header = std::str::from_utf8(&bytes[..end]).unwrap();
        let length: usize = header
            .lines()
            .find_map(|l| l.strip_prefix("Content-Length: "))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let body = &bytes[end + 4..end + 4 + length];
        out.push(serde_json::from_slice(body).unwrap());
        bytes = &bytes[end + 4 + length..];
    }
    out
}

/// A spec for a project whose folder is `root_uri`'s path on both sides (the test machine is
/// this Mac): a `PathMap` with that one root.
pub fn spec(server: &str, root_uri: &str, launch: Launch) -> ClientSpec {
    let root = root_uri.strip_prefix("file://").expect("a file:// root");
    ClientSpec {
        server: server.to_string(),
        host: Host::Device,
        languages: vec!["python".to_string()],
        paths: PathMap::new(PathBuf::from(root), vec![root.to_string()]).expect("a clean root"),
        settings: None,
        initialization_options: None,
        launch,
    }
}

struct Running {
    child: Arc<Mutex<Child>>,
    stdin: Option<ChildStdin>,
}

pub struct Pump {
    pub hub: Arc<LspHub>,
    pub client: ClientId,
    pub root_uri: String,
    record: PathBuf,
    launch: Launch,
    running: Option<Running>,
    /// Every byte written to the server's stdin, all generations.
    sent: Vec<u8>,
    /// Children started.
    pub spawned: usize,
}

impl Pump {
    /// Starts a client for `script` on `hub` with the project at `dir`, and its first child.
    pub fn start(hub: Arc<LspHub>, script: &str, dir: &Path) -> Pump {
        Self::start_with(hub, script, dir, |_| {})
    }

    pub fn start_with(
        hub: Arc<LspHub>,
        script: &str,
        dir: &Path,
        edit: impl FnOnce(&mut ClientSpec),
    ) -> Pump {
        let root_uri = format!("file://{}", dir.display());
        let script = fixture(script);
        assert!(script.is_file(), "no script {}", script.display());
        let launch = Launch {
            argv: vec!["senko-fake-lsp".into(), script.display().to_string()],
            env: Vec::new(),
            cwd: dir.display().to_string(),
            memory_mib: None,
        };
        let mut spec = spec("fake", &root_uri, launch.clone());
        edit(&mut spec);
        let client = hub.start(spec, Link::Outbox).expect("start");
        let mut pump = Pump {
            hub,
            client,
            root_uri,
            record: dir.join(format!("fake-record-{client}.jsonl")),
            launch,
            running: None,
            sent: Vec::new(),
            spawned: 0,
        };
        pump.spawn();
        pump
    }

    fn spawn(&mut self) {
        self.kill();
        let script = &self.launch.argv[1];
        let mut command = match std::env::var("SENKO_FAKE_LSP") {
            Ok(binary) => {
                let mut c = Command::new(binary);
                c.arg(script).arg("--record").arg(&self.record);
                c
            }
            Err(_) => {
                let mut c = Command::new(std::env::current_exe().unwrap());
                c.env(SCRIPT_ENV, script).env(RECORD_ENV, &self.record);
                c
            }
        };
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn the fake server");
        self.spawned += 1;
        let stdin = child.stdin.take();
        let mut stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let child = Arc::new(Mutex::new(child));
        let (hub, client) = (self.hub.clone(), self.client);
        let err_hub = hub.clone();
        let errors = thread::spawn(move || {
            let mut buf = vec![0; 64 << 10];
            while let Ok(n) = stderr.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let _ = err_hub.feed(client, Stream::Stderr, &buf[..n]);
            }
        });
        let waiter = child.clone();
        thread::spawn(move || {
            let mut buf = vec![0; 64 << 10];
            while let Ok(n) = stdout.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let _ = hub.feed(client, Stream::Stdout, &buf[..n]);
            }
            let _ = errors.join();
            let status = waiter.lock().unwrap().wait().ok();
            let _ = hub.exited(client, status.and_then(|s| s.code()));
        });
        self.running = Some(Running { child, stdin });
    }

    pub fn kill(&mut self) {
        if let Some(mut running) = self.running.take() {
            running.stdin.take();
            let _ = running.child.lock().unwrap().kill();
        }
    }

    /// Writes bytes straight to the server, past the hub (to drive the script directly).
    pub fn send_raw(&mut self, message: &Value) {
        if let Some(stdin) = self.running.as_mut().and_then(|r| r.stdin.as_mut()) {
            let _ = stdin.write_all(&frame(message));
            let _ = stdin.flush();
        }
    }

    fn drain(&mut self) {
        loop {
            let bytes = self.hub.outbox(self.client, 64 << 10).unwrap_or_default();
            if bytes.is_empty() {
                return;
            }
            self.sent.extend_from_slice(&bytes);
            if let Some(stdin) = self.running.as_mut().and_then(|r| r.stdin.as_mut()) {
                // A child that already exited: the bytes are lost, as on a device.
                let _ = stdin.write_all(&bytes);
                let _ = stdin.flush();
            }
        }
    }

    /// One `wait`, acting on the events as a host does; returns them.
    pub fn wait(&mut self, timeout: Duration) -> Vec<Event> {
        let events = self.hub.wait(timeout);
        for event in &events {
            match event {
                Event::Outbox { client } if *client == self.client => self.drain(),
                Event::Relaunch { client, .. } if *client == self.client => {
                    self.spawn();
                    self.drain();
                }
                Event::State {
                    client,
                    state: ServerState::Stopped { reason },
                    ..
                } if *client == self.client && *reason != StopReason::User => self.kill(),
                _ => {}
            }
        }
        events
    }

    /// Waits until `done` holds for an event (or `limit` passes: panics). Returns every event
    /// seen, the matching one last.
    pub fn wait_until(
        &mut self,
        limit: Duration,
        mut done: impl FnMut(&Event) -> bool,
    ) -> Vec<Event> {
        let end = Instant::now() + limit;
        let mut seen = Vec::new();
        while Instant::now() < end {
            for event in self.wait(Duration::from_millis(200)) {
                let hit = done(&event);
                seen.push(event);
                if hit {
                    return seen;
                }
            }
        }
        panic!("timed out; events seen: {seen:#?}");
    }

    pub fn wait_for_state(
        &mut self,
        limit: Duration,
        want: impl Fn(&ServerState) -> bool,
    ) -> Vec<Event> {
        let client = self.client;
        self.wait_until(
            limit,
            |e| matches!(e, Event::State { client: c, state, .. } if *c == client && want(state)),
        )
    }

    /// The messages the client sent the server, in order.
    pub fn sent(&self) -> Vec<Value> {
        unframe(&self.sent)
    }

    /// The fake's record of the current child: `{"dir": "in"|"out", "message": ...}` lines.
    pub fn record(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.record)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    /// Polls the record until `done` holds for it (or `limit` passes: panics), pumping events
    /// meanwhile.
    pub fn record_until(&mut self, limit: Duration, done: impl Fn(&[Value]) -> bool) -> Vec<Value> {
        let end = Instant::now() + limit;
        loop {
            let record = self.record();
            if done(&record) {
                return record;
            }
            assert!(Instant::now() < end, "timed out; record: {record:#?}");
            self.wait(Duration::from_millis(50));
        }
    }
}

impl Drop for Pump {
    fn drop(&mut self) {
        self.kill();
    }
}
