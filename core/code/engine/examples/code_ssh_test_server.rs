//! The loopback build machine for the native UI tests of Settings › Build machines (Phase 4 Task 7):
//! `tests/support/ssh_server.rs` (a `russh` server on 127.0.0.1) as a process of its own, started
//! by `scripts/tests/code_ssh_test_server.sh` on the Mac the simulator runs on. Tests only; the app
//! never links it, and it is built only with the engine's `test-ssh` feature.
//!
//! Usage: `code_ssh_test_server <state folder> <device seed, 64 hex digits>`
//!
//! - It authorizes exactly one client key, the one the device seed makes (the UI tests launch the
//!   app with the same test seed, `-codeTestDeviceSeed`), and offers no password.
//! - Its host key starts as host key A. Once it listens it writes `<state>/server.json`:
//!   `{"port":n,"fingerprintA":"SHA256:…","fingerprintB":"SHA256:…","deviceSeed":"<hex>"}`
//!   (atomically, so a reader never sees half of it). The seed is a test key's, never a device's.
//! - Every 100 ms it reads `<state>/control` and removes it: `switch` gives new connections host
//!   key B (a machine that was reinstalled, or a connection someone intercepts), `reset` host key
//!   A again, `stop` ends the server. Anything else is ignored.
//! - Commands run in a temporary home under the process's `TMPDIR` (the script points it at the
//!   test's scratch folder).

#[path = "../tests/support/ssh_server.rs"]
mod ssh_server;

use ssh_server::{Options, SshServer, key_from_seed};
use std::path::{Path, PathBuf};
use std::time::Duration;

const HOST_A: [u8; 32] = [0xA1; 32];
const HOST_B: [u8; 32] = [0xB2; 32];

fn seed(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn fingerprint(seed: &[u8; 32]) -> String {
    key_from_seed(seed)
        .public_key()
        .fingerprint(russh::keys::HashAlg::Sha256)
        .to_string()
}

fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, bytes)?;
    std::fs::rename(&temp, path)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (Some(state), Some(hex), Some(device)) =
        (args.get(1), args.get(2), args.get(2).and_then(|h| seed(h)))
    else {
        eprintln!("usage: code_ssh_test_server <state folder> <device seed, 64 hex digits>");
        std::process::exit(2);
    };
    let state = PathBuf::from(state);
    std::fs::create_dir_all(&state).expect("state folder");
    let control = state.join("control");
    let _ = std::fs::remove_file(&control);

    let authorized = vec![key_from_seed(&device).public_key().clone()];
    let server = SshServer::start(Options {
        host_seed: HOST_A,
        authorized,
        password_only: false,
    });
    let info = format!(
        "{{\"port\":{},\"fingerprintA\":\"{}\",\"fingerprintB\":\"{}\",\"deviceSeed\":\"{}\"}}",
        server.port,
        fingerprint(&HOST_A),
        fingerprint(&HOST_B),
        hex.to_ascii_lowercase()
    );
    write_atomically(&state.join("server.json"), info.as_bytes()).expect("server.json");
    println!("{info}");

    loop {
        std::thread::sleep(Duration::from_millis(100));
        let Ok(word) = std::fs::read_to_string(&control) else {
            continue;
        };
        let _ = std::fs::remove_file(&control);
        match word.trim() {
            "switch" => server.set_host_seed(HOST_B),
            "reset" => server.set_host_seed(HOST_A),
            "stop" => break,
            _ => {}
        }
    }
    let _ = std::fs::remove_file(state.join("server.json"));
}
