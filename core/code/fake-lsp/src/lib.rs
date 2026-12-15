//! `senko-fake-lsp`: a scripted language server for Senko Code's tests. Tests only: it is a
//! dev-dependency of the engine and never linked into, or shipped with, the app's core library.
//!
//! It reads LSP messages (`Content-Length` framing) on stdin and answers from a script
//! (`script.rs`; the scripts are `src/shared/code/lsp-fixtures/*.json`). With a record file it
//! writes every message it reads (`"in"`) and writes (`"out"`) there, one JSON object per line,
//! so a test can see what the server saw.

pub mod script;

use script::{Rule, Script, Vars};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs::File,
    io::{self, BufRead, BufReader, Write},
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

/// The last stderr line of `stderrFloodBytes`.
pub const FLOOD_DONE: &str = "senko-fake-lsp: stderr flood done";
/// JSON-RPC `RequestCancelled` (LSP).
const REQUEST_CANCELLED: i64 = -32800;
const METHOD_NOT_FOUND: i64 = -32601;

struct Out {
    stdout: io::Stdout,
    record: Option<File>,
}

impl Out {
    fn note(&mut self, dir: &str, message: &Value) {
        if let Some(file) = &mut self.record {
            let line = json!({"dir": dir, "message": message}).to_string();
            let _ = writeln!(file, "{line}");
            let _ = file.flush();
        }
    }

    fn send(&mut self, message: &Value) {
        let body = message.to_string();
        let _ = write!(self.stdout, "Content-Length: {}\r\n\r\n{body}", body.len());
        let _ = self.stdout.flush();
        self.note("out", message);
    }

    fn raw(&mut self, bytes: &[u8]) {
        let _ = self.stdout.write_all(bytes);
        let _ = self.stdout.flush();
    }
}

/// Reads one framed message; `None` at the end of input or on a header it cannot read.
fn read_message(input: &mut impl BufRead) -> Option<Value> {
    let mut length = None;
    loop {
        let mut line = String::new();
        if input.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':')?;
        if name.trim().eq_ignore_ascii_case("content-length") {
            length = Some(value.trim().parse::<usize>().ok()?);
        }
    }
    let mut body = vec![0; length?];
    input.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

struct Server {
    script: Script,
    out: Arc<Mutex<Out>>,
    cancelled: Arc<Mutex<HashSet<String>>>,
    root: Option<String>,
    next_request: u64,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Server {
    fn send(&self, message: Value) {
        lock(&self.out).send(&message);
    }

    fn follow_ups(&mut self, rule: &Rule, vars: &Vars) {
        for n in &rule.notify {
            let n = vars.apply(n);
            self.send(json!({"jsonrpc": "2.0", "method": n["method"], "params": n.get("params").cloned().unwrap_or(Value::Null)}));
        }
        for r in &rule.request {
            let r = vars.apply(r);
            self.next_request += 1;
            let id = format!("fake-{}", self.next_request);
            self.send(
                json!({"jsonrpc": "2.0", "id": id, "method": r["method"], "params": r.get("params").cloned().unwrap_or(Value::Null)}),
            );
        }
        if let Some(code) = rule.exit {
            std::process::exit(code);
        }
    }

    fn answer(&mut self, id: Value, method: &str, params: &Value) {
        let vars = Vars::from_params(self.root.as_deref(), params);
        if method == "initialize" {
            self.root = params.get("rootUri").and_then(Value::as_str).map(str::to_string);
            let vars = Vars::from_params(self.root.as_deref(), params);
            let rule = self.script.rule("initialize").unwrap_or_default();
            let result = match &rule.result {
                Some(r) => vars.apply(r),
                None => json!({"capabilities": self.script.capabilities, "serverInfo": {"name": "senko-fake-lsp"}}),
            };
            match &rule.error {
                Some(e) => self.send(json!({"jsonrpc": "2.0", "id": id, "error": vars.apply(e)})),
                None => self.send(json!({"jsonrpc": "2.0", "id": id, "result": result})),
            }
            if let Some(bytes) = self.script.modes.oversized_bytes {
                let mut out = lock(&self.out);
                out.raw(format!("Content-Length: {bytes}\r\n\r\n").as_bytes());
                // A JSON string body of the stated size, written in pieces.
                let chunk = vec![b' '; 64 << 10];
                let mut left = bytes;
                while left > 0 {
                    let n = left.min(chunk.len() as u64) as usize;
                    out.raw(&chunk[..n]);
                    left -= n as u64;
                }
            }
            if let Some(code) = self.script.modes.exit_after_initialize {
                std::process::exit(code);
            }
            self.follow_ups(&rule, &vars);
            return;
        }
        if method == "shutdown" && self.script.rule("shutdown").is_none() {
            self.send(json!({"jsonrpc": "2.0", "id": id, "result": null}));
            return;
        }
        let Some(rule) = self.script.rule(method) else {
            self.send(
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": METHOD_NOT_FOUND, "message": format!("fake: no rule for {method}")}}),
            );
            return;
        };
        let reply = match &rule.error {
            Some(e) => json!({"jsonrpc": "2.0", "id": id, "error": vars.apply(e)}),
            None => json!({"jsonrpc": "2.0", "id": id, "result": rule.result.as_ref().map(|r| vars.apply(r)).unwrap_or(Value::Null)}),
        };
        if rule.delay_ms == 0 {
            self.send(reply);
            self.follow_ups(&rule, &vars);
            return;
        }
        // Answer later on a thread of its own, so the server keeps reading (and sees a
        // `$/cancelRequest` for this id meanwhile).
        let out = self.out.clone();
        let cancelled = self.cancelled.clone();
        let key = id.to_string();
        let delay = Duration::from_millis(rule.delay_ms);
        thread::spawn(move || {
            thread::sleep(delay);
            let reply = if lock(&cancelled).remove(&key) {
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": REQUEST_CANCELLED, "message": "cancelled"}})
            } else {
                reply
            };
            lock(&out).send(&reply);
        });
        // Follow-ups of a delayed rule go out now; delayed rules are for answers only.
        self.follow_ups(&Rule { exit: None, ..rule }, &vars);
    }

    fn notified(&mut self, method: &str, params: &Value) {
        match method {
            "exit" => std::process::exit(0),
            "$/cancelRequest" => {
                if let Some(id) = params.get("id") {
                    lock(&self.cancelled).insert(id.to_string());
                }
                return;
            }
            "initialized" => {
                if let Some(flood) = self.script.modes.notify_flood.clone() {
                    let vars = Vars::from_params(self.root.as_deref(), &Value::Null);
                    let message = json!({"jsonrpc": "2.0", "method": flood.method, "params": vars.apply(&flood.params)});
                    let body = message.to_string();
                    let frame = format!("Content-Length: {}\r\n\r\n{body}", body.len());
                    let mut out = lock(&self.out);
                    for _ in 0..flood.count {
                        out.raw(frame.as_bytes());
                    }
                    out.note("out", &json!({"flood": flood.count, "method": flood.method}));
                }
            }
            _ => {}
        }
        if let Some(rule) = self.script.rule(method) {
            let vars = Vars::from_params(self.root.as_deref(), params);
            self.follow_ups(&rule, &vars);
        }
    }
}

fn flood_stderr(bytes: u64) {
    let mut err = io::stderr().lock();
    let mut written = 0u64;
    let mut n = 0u64;
    let mut block = String::new();
    while written < bytes {
        block.clear();
        while block.len() < (64 << 10) && written + (block.len() as u64) < bytes {
            n += 1;
            block.push_str(&format!("senko-fake-lsp: flood line {n:010} ..............................\n"));
        }
        if err.write_all(block.as_bytes()).is_err() {
            return;
        }
        written += block.len() as u64;
    }
    let _ = writeln!(err, "{FLOOD_DONE}");
    let _ = err.flush();
}

/// Plays `script` on stdin/stdout. Returns the exit code (most exits happen inside: `exit`,
/// a rule's `exit`, the exit modes).
pub fn run(script: &Path, record: Option<&Path>) -> i32 {
    let script = match Script::load(script) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("senko-fake-lsp: {e}");
            return 2;
        }
    };
    let record = match record.map(File::create).transpose() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("senko-fake-lsp: record: {e}");
            return 2;
        }
    };
    if let Some(code) = script.modes.exit_on_start {
        eprintln!("senko-fake-lsp: exiting on start with {code}");
        return code;
    }
    let out = Arc::new(Mutex::new(Out { stdout: io::stdout(), record }));
    if script.modes.garbage_header {
        lock(&out).raw(b"Content-Lenght: twelve\r\nthis is not a header\r\n\r\n{}");
    }
    if script.modes.stderr_flood_bytes > 0 {
        flood_stderr(script.modes.stderr_flood_bytes);
    }
    let mut server = Server { script, out, cancelled: Arc::new(Mutex::new(HashSet::new())), root: None, next_request: 0 };
    let stdin = io::stdin();
    let mut input = BufReader::new(stdin.lock());
    while let Some(message) = read_message(&mut input) {
        lock(&server.out).note("in", &message);
        let method = message.get("method").and_then(Value::as_str).map(str::to_string);
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        match (method, message.get("id").cloned()) {
            (Some(method), Some(id)) => server.answer(id, &method, &params),
            (Some(method), None) => server.notified(&method, &params),
            // A response to one of the server's own requests: recorded only.
            (None, _) => {}
        }
    }
    0
}
