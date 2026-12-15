//! The SSH core (`remote`): the device key from its seed, host keys pinned in the host's state
//! folder and checked before anything else is sent, public-key authentication only, the
//! connection test, and the limits a hostile or broken server meets. Every server is on
//! 127.0.0.1 in this process (`support/ssh_server.rs`). Built with `test-ssh`.
#[path = "support/ssh_server.rs"]
mod ssh_server;

use base64::Engine as _;
use senko_code_engine::git::{Credentials, Purpose};
use senko_code_engine::progress::CancelToken;
use senko_code_engine::remote::{
    self, CONNECT_TIMEOUT_MS, KEEPALIVE_SECS, KnownHosts, Machine, STALL_TIMEOUT_MS, Timeouts,
};
use senko_code_engine::workspace::{Code, Error};
use serde_json::{Value, json};
use ssh_server::{Event, GarbageServer, Options, SilentListener, SshServer, key_from_seed};
use std::fmt::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

/// RFC 8032's first Ed25519 test vector: its seed and public key.
const SEED: [u8; 32] = hex32("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60");
const SEED_PUBLIC: [u8; 32] =
    hex32("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a");
const HOST_A: [u8; 32] = [0xa1; 32];
const HOST_B: [u8; 32] = [0xb2; 32];

const fn hex32(s: &str) -> [u8; 32] {
    let b = s.as_bytes();
    let mut out = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        out[i] = (nibble(b[2 * i]) << 4) | nibble(b[2 * i + 1]);
        i += 1;
    }
    out
}

const fn nibble(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        _ => panic!("hex"),
    }
}

/// A provider that holds the device seed (or none) and counts how often it was asked.
struct Seeded {
    seed: Option<[u8; 32]>,
    asked: AtomicUsize,
}

impl Seeded {
    fn new(seed: Option<[u8; 32]>) -> Seeded {
        Seeded {
            seed,
            asked: AtomicUsize::new(0),
        }
    }

    fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }
}

impl Credentials for Seeded {
    fn github_token(&self, _: &str, _: &str, _: Purpose) -> Option<Zeroizing<String>> {
        panic!("an SSH connection never asks for the GitHub token")
    }

    fn ssh_seed(&self) -> Option<Zeroizing<[u8; 32]>> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        self.seed.map(Zeroizing::new)
    }
}

fn device_key() -> russh::keys::PublicKey {
    key_from_seed(&SEED).public_key().clone()
}

fn server() -> SshServer {
    SshServer::start(Options {
        host_seed: HOST_A,
        authorized: vec![device_key()],
        password_only: false,
    })
}

fn fingerprint_of(seed: &[u8; 32]) -> String {
    key_from_seed(seed)
        .public_key()
        .fingerprint(russh::keys::HashAlg::Sha256)
        .to_string()
}

fn machine(port: u16, work_folder: &str) -> Machine {
    serde_json::from_value(json!({
        "id": "6f1c2a8e-0b7d-4a4e-9d55-3f2c9a1b7e10",
        "name": "Test Mac",
        "host": "127.0.0.1",
        "port": port,
        "user": "builder",
        "workFolder": work_folder,
    }))
    .unwrap()
}

fn state() -> tempfile::TempDir {
    tempfile::TempDir::new().unwrap()
}

fn hosts(state: &Path) -> KnownHosts {
    KnownHosts::open(state).unwrap()
}

fn trust(state: &Path, port: u16, fingerprint: &str) {
    let mut hosts = hosts(state);
    hosts.trust("127.0.0.1", port, fingerprint).unwrap();
}

fn code_of(result: &Result<impl std::fmt::Debug, Error>) -> Code {
    match result {
        Ok(v) => panic!("expected a failure, got {v:?}"),
        Err(e) => e.code(),
    }
}

/// Every log record of this test binary, at every level (russh logs through `log`).
fn captured() -> &'static Mutex<String> {
    static LOG: OnceLock<Mutex<String>> = OnceLock::new();
    struct Capture;
    impl log::Log for Capture {
        fn enabled(&self, _: &log::Metadata) -> bool {
            true
        }
        fn log(&self, record: &log::Record) {
            let mut log = captured().lock().unwrap();
            if log.len() < 64 << 20 {
                let _ = writeln!(log, "{} {}", record.target(), record.args());
            }
        }
        fn flush(&self) {}
    }
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        let _ = log::set_logger(&Capture);
        log::set_max_level(log::LevelFilter::Trace);
    });
    LOG.get_or_init(|| Mutex::new(String::new()))
}

#[test]
fn constants_are_the_plans() {
    assert_eq!(CONNECT_TIMEOUT_MS, 15_000);
    assert_eq!(KEEPALIVE_SECS, 15);
    const { assert!(STALL_TIMEOUT_MS >= 10_000) };
}

#[test]
fn public_key_from_seed() {
    let creds = Seeded::new(Some(SEED));
    let (openssh, fingerprint) = remote::public_key(&creds, "senko-test").unwrap();
    // The OpenSSH line built by hand: string "ssh-ed25519", string <32-byte key>.
    let mut blob = Vec::new();
    blob.extend(11u32.to_be_bytes());
    blob.extend(b"ssh-ed25519");
    blob.extend(32u32.to_be_bytes());
    blob.extend(SEED_PUBLIC);
    let expected = format!(
        "ssh-ed25519 {} senko-test",
        base64::engine::general_purpose::STANDARD.encode(&blob)
    );
    assert_eq!(openssh, expected);
    // ssh-key reads it back to the same key, and its fingerprint is OpenSSH's SHA256 form.
    let parsed = russh::keys::PublicKey::from_openssh(&openssh).unwrap();
    assert_eq!(parsed.key_data(), device_key().key_data());
    assert_eq!(
        fingerprint,
        parsed.fingerprint(russh::keys::HashAlg::Sha256).to_string()
    );
    assert!(fingerprint.starts_with("SHA256:"));
    assert_eq!(fingerprint.len(), "SHA256:".len() + 43);
    assert!(!fingerprint.contains('='));
    assert_eq!(fingerprint, remote::fingerprint(&parsed));
    assert_eq!(creds.asked(), 1);

    let none = Seeded::new(None);
    assert_eq!(code_of(&remote::public_key(&none, "senko")), Code::Auth);
    for comment in ["", "a b", "x\ny", "é", &"c".repeat(65)] {
        assert_eq!(
            code_of(&remote::public_key(&creds, comment)),
            Code::BadRequest,
            "{comment:?}"
        );
    }
}

#[test]
fn first_connect_is_unknown() {
    let server = server();
    let state = state();
    let creds = Seeded::new(Some(SEED));
    let m = machine(server.port, "~/senko-builds");
    let result = remote::test_machine(&m, &creds, state.path(), &CancelToken::new());
    let Err(Error::Detailed { code, detail, .. }) = &result else {
        panic!("expected hostKeyUnknown, got {result:?}");
    };
    assert_eq!(*code, Code::HostKeyUnknown);
    assert_eq!(
        *detail,
        json!({"host": "127.0.0.1", "port": server.port, "fingerprint": server.fingerprint()})
    );
    assert_eq!(server.fingerprint(), fingerprint_of(&HOST_A));
    assert!(!server.saw_auth(), "{:?}", server.events());
    assert!(!server.events().contains(&Event::ChannelOpen));
    assert_eq!(
        creds.asked(),
        0,
        "the seed is never asked for before the host is known"
    );
    // Nothing was pinned by the attempt.
    assert!(
        hosts(state.path())
            .pinned("127.0.0.1", server.port)
            .is_none()
    );
}

#[test]
fn trusted_connects_and_runs() {
    let server = server();
    let state = state();
    let creds = Seeded::new(Some(SEED));
    trust(state.path(), server.port, &server.fingerprint());
    let local = std::process::Command::new("uname")
        .arg("-a")
        .output()
        .unwrap();
    let local = String::from_utf8(local.stdout).unwrap().trim().to_string();

    let m = machine(server.port, "~/senko-builds");
    let result = remote::test_machine(&m, &creds, state.path(), &CancelToken::new()).unwrap();
    assert_eq!(result.uname, local);
    assert_eq!(
        Path::new(&result.work_folder),
        server.home().join("senko-builds")
    );
    let value = serde_json::to_value(&result).unwrap();
    let keys: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(|k| k.as_str())
        .collect();
    assert_eq!(keys, ["uname", "workFolder"]);
    assert_eq!(creds.asked(), 1);
    assert!(
        server
            .events()
            .contains(&Event::AuthPublicKey("builder".into()))
    );
    assert!(
        !server
            .events()
            .iter()
            .any(|e| matches!(e, Event::AuthPassword(_)))
    );

    // An absolute work folder is reported as it is, without asking for $HOME.
    server.clear_events();
    let m = machine(server.port, "/srv/builds/");
    let result = remote::test_machine(&m, &creds, state.path(), &CancelToken::new()).unwrap();
    assert_eq!(result.work_folder, "/srv/builds");
    assert_eq!(server.commands(), ["uname -a"]);
}

#[test]
fn changed_host_key_blocks_before_auth() {
    let server = server();
    let state = state();
    let creds = Seeded::new(Some(SEED));
    trust(state.path(), server.port, &fingerprint_of(&HOST_A));
    server.set_host_seed(HOST_B);
    server.clear_events();
    let m = machine(server.port, "~/b");
    let result = remote::test_machine(&m, &creds, state.path(), &CancelToken::new());
    let Err(Error::Detailed { code, detail, .. }) = &result else {
        panic!("expected hostKeyChanged, got {result:?}");
    };
    assert_eq!(*code, Code::HostKeyChanged);
    assert_eq!(
        *detail,
        json!({
            "host": "127.0.0.1",
            "port": server.port,
            "expected": fingerprint_of(&HOST_A),
            "actual": fingerprint_of(&HOST_B),
        })
    );
    assert!(!server.saw_auth(), "{:?}", server.events());
    assert!(!server.events().contains(&Event::ChannelOpen));
    assert!(server.commands().is_empty());
    assert_eq!(creds.asked(), 0);
    // The old pin stays: a changed key is never trusted by connecting.
    assert_eq!(
        hosts(state.path()).pinned("127.0.0.1", server.port),
        Some(fingerprint_of(&HOST_A).as_str())
    );
    // Trusting the new key over the old pin is refused too: forget first.
    let mut known = hosts(state.path());
    let refused = known.trust("127.0.0.1", server.port, &fingerprint_of(&HOST_B));
    assert_eq!(code_of(&refused), Code::HostKeyChanged);
}

#[test]
fn forget_then_reconnect() {
    let server = server();
    let state = state();
    let creds = Seeded::new(Some(SEED));
    trust(state.path(), server.port, &server.fingerprint());
    let m = machine(server.port, "~/b");
    remote::test_machine(&m, &creds, state.path(), &CancelToken::new()).unwrap();
    hosts(state.path())
        .forget("127.0.0.1", server.port)
        .unwrap();
    // Forgetting a host that is not pinned is fine.
    hosts(state.path())
        .forget("127.0.0.1", server.port)
        .unwrap();
    let again = remote::test_machine(&m, &creds, state.path(), &CancelToken::new());
    assert_eq!(code_of(&again), Code::HostKeyUnknown);
}

#[test]
fn no_password_auth() {
    let server = SshServer::start(Options {
        host_seed: HOST_A,
        authorized: vec![device_key()],
        password_only: true,
    });
    let state = state();
    let creds = Seeded::new(Some(SEED));
    trust(state.path(), server.port, &server.fingerprint());
    let m = machine(server.port, "~/b");
    let result = remote::test_machine(&m, &creds, state.path(), &CancelToken::new());
    assert_eq!(code_of(&result), Code::Auth);
    assert!(
        !server
            .events()
            .iter()
            .any(|e| matches!(e, Event::AuthPassword(_))),
        "{:?}",
        server.events()
    );
    assert!(!server.events().contains(&Event::ChannelOpen));
}

#[test]
fn unknown_device_key_is_auth() {
    let server = SshServer::start(Options {
        host_seed: HOST_A,
        authorized: vec![key_from_seed(&[7; 32]).public_key().clone()],
        password_only: false,
    });
    let state = state();
    trust(state.path(), server.port, &server.fingerprint());
    let creds = Seeded::new(Some(SEED));
    let m = machine(server.port, "~/b");
    let result = remote::test_machine(&m, &creds, state.path(), &CancelToken::new());
    assert_eq!(code_of(&result), Code::Auth);
    assert!(!server.events().contains(&Event::ChannelOpen));
}

#[test]
fn missing_seed_is_auth() {
    let server = server();
    let state = state();
    trust(state.path(), server.port, &server.fingerprint());
    let creds = Seeded::new(None);
    let m = machine(server.port, "~/b");
    let result = remote::test_machine(&m, &creds, state.path(), &CancelToken::new());
    assert_eq!(code_of(&result), Code::Auth);
    assert_eq!(creds.asked(), 1);
    assert!(!server.saw_auth(), "{:?}", server.events());
}

#[test]
fn connect_timeout() {
    let listener = SilentListener::start();
    let state = state();
    trust(state.path(), listener.port, &fingerprint_of(&HOST_A));
    let creds = Seeded::new(Some(SEED));
    let m = machine(listener.port, "~/b");
    let began = Instant::now();
    let result = remote::test_machine(&m, &creds, state.path(), &CancelToken::new());
    let took = began.elapsed();
    assert_eq!(code_of(&result), Code::Network);
    assert!(
        took < Duration::from_millis(CONNECT_TIMEOUT_MS + 1000),
        "{took:?}"
    );
    assert!(
        took >= Duration::from_millis(CONNECT_TIMEOUT_MS - 500),
        "{took:?}"
    );
    assert_eq!(creds.asked(), 0);
}

#[test]
fn cancel_stops_a_connect() {
    let listener = SilentListener::start();
    let state = state();
    let creds = Seeded::new(Some(SEED));
    let m = machine(listener.port, "~/b");
    let cancel = CancelToken::new();
    let stopper = {
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            cancel.cancel();
        })
    };
    let began = Instant::now();
    let result = remote::test_machine(&m, &creds, state.path(), &cancel);
    stopper.join().unwrap();
    assert_eq!(code_of(&result), Code::Cancelled);
    assert!(
        began.elapsed() < Duration::from_secs(2),
        "{:?}",
        began.elapsed()
    );
}

#[test]
fn bad_server_banner_no_panic() {
    let garbage = GarbageServer::start(1 << 20);
    let state = state();
    trust(state.path(), garbage.port, &fingerprint_of(&HOST_A));
    let creds = Seeded::new(Some(SEED));
    let m = machine(garbage.port, "~/b");
    let began = Instant::now();
    let result = remote::test_machine(&m, &creds, state.path(), &CancelToken::new());
    assert_eq!(code_of(&result), Code::Network);
    assert!(
        began.elapsed() < Duration::from_millis(CONNECT_TIMEOUT_MS + 1000),
        "{:?}",
        began.elapsed()
    );
    assert_eq!(creds.asked(), 0);
}

#[test]
fn command_output_is_capped_and_a_silent_command_times_out() {
    let server = server();
    let state = state();
    trust(state.path(), server.port, &server.fingerprint());
    let creds = Seeded::new(Some(SEED));
    let m = machine(server.port, "~/b");
    let known = hosts(state.path());
    let cancel = CancelToken::new();
    let timeouts = Timeouts {
        stall: Duration::from_millis(1500),
        ..Timeouts::default()
    };
    remote::runtime()
        .unwrap()
        .block_on(async {
            let session = remote::connect_with(&m, &creds, &known, &cancel, timeouts).await?;
            // 2 MB of output, 4 KiB kept; the command still runs to its end.
            let exec = session
                .exec(
                    "head -c 2000000 /dev/zero; echo done >&2; exit 3",
                    4096,
                    &cancel,
                )
                .await?;
            assert_eq!(exec.stdout.len(), 4096);
            assert!(exec.truncated);
            assert_eq!(exec.stderr, b"done\n");
            assert_eq!(exec.exit, Some(3));
            // Silent past the stall timeout: the wait ends as a network failure.
            let began = Instant::now();
            let silent = session.exec("sleep 10", 4096, &cancel).await;
            assert_eq!(code_of(&silent), Code::Network);
            assert!(
                began.elapsed() < Duration::from_secs(4),
                "{:?}",
                began.elapsed()
            );
            Ok::<(), Error>(())
        })
        .unwrap();
}

#[test]
fn known_hosts_file_and_checks() {
    let state = state();
    let mut known = hosts(state.path());
    let a = fingerprint_of(&HOST_A);
    known.trust("Build.Example.COM.", 22, &a).unwrap();
    known.trust("::1", 2222, &a).unwrap();
    known.trust("[::1]", 2222, &a).unwrap(); // same host, same pin
    let file = state.path().join("known_hosts.json");
    let saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(saved, json!({"build.example.com:22": a, "[::1]:2222": a}));
    // A fresh read sees the pins; a key check compares by fingerprint.
    let known = hosts(state.path());
    assert_eq!(known.pinned("build.example.com", 22), Some(a.as_str()));
    assert!(
        known
            .check("build.example.com", 22, key_from_seed(&HOST_A).public_key())
            .is_ok()
    );
    assert_eq!(
        code_of(&known.check("build.example.com", 22, key_from_seed(&HOST_B).public_key())),
        Code::HostKeyChanged
    );
    assert_eq!(
        code_of(&known.check(
            "build.example.com",
            2200,
            key_from_seed(&HOST_A).public_key()
        )),
        Code::HostKeyUnknown
    );
    // Malformed fingerprints and hosts are refused, and nothing is written.
    let mut known = hosts(state.path());
    for bad in [
        "",
        "SHA256:",
        "MD5:aa",
        "SHA256:short",
        &format!("{a}="),
        &format!("{a}A"),
        &a.replace('S', "s"),
        &a.replacen(&a[10..11], "!", 1),
    ] {
        assert_eq!(
            code_of(&known.trust("example.com", 22, bad)),
            Code::BadRequest,
            "{bad}"
        );
    }
    for host in [
        "",
        "a b",
        "-oProxyCommand=x",
        "x\n",
        "a..b",
        "user@host",
        "host:22",
    ] {
        assert_eq!(
            code_of(&known.trust(host, 22, &a)),
            Code::BadRequest,
            "{host:?}"
        );
    }
    assert_eq!(
        code_of(&known.trust("example.com", 0, &a)),
        Code::BadRequest
    );
    let saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(saved.as_object().unwrap().len(), 2);
    // A file that cannot be read as pins fails closed: no check passes, nothing is trusted.
    std::fs::write(&file, b"{not json").unwrap();
    assert!(KnownHosts::open(state.path()).is_err());
    std::fs::write(&file, br#"{"example.com:22":"SHA256:nope"}"#).unwrap();
    assert!(KnownHosts::open(state.path()).is_err());
}

#[test]
fn machines_are_checked() {
    let good = json!({
        "id": "6f1c2a8e-0b7d-4a4e-9d55-3f2c9a1b7e10", "name": "Mac", "host": "mac.local",
        "port": 22, "user": "me", "workFolder": "~/senko-builds",
    });
    let m: Machine = serde_json::from_value(good.clone()).unwrap();
    assert!(m.check().is_ok());
    for (field, value) in [
        ("host", json!("")),
        ("host", json!("-oProxyCommand=sh")),
        ("host", json!("a b")),
        ("host", json!("me@mac")),
        ("port", json!(0)),
        ("user", json!("")),
        ("user", json!("-l")),
        ("user", json!("a b")),
        ("user", json!("me\n")),
        ("workFolder", json!("/")),
        ("workFolder", json!("~")),
        ("workFolder", json!("~/")),
        ("workFolder", json!("$HOME")),
        ("workFolder", json!("relative/x")),
        ("workFolder", json!("~/a/../../etc")),
        ("workFolder", json!("/tmp/x\ny")),
        ("id", json!("")),
        ("id", json!("../x")),
        ("name", json!("")),
    ] {
        let mut bad = good.clone();
        bad[field] = value.clone();
        let m: Machine = serde_json::from_value(bad).unwrap();
        assert_eq!(code_of(&m.check()), Code::BadRequest, "{field} {value}");
    }
    let mut extra = good.clone();
    extra["password"] = json!("hunter2");
    assert!(serde_json::from_value::<Machine>(extra).is_err());
}

/// The seed (raw, hex, base64 in either alphabet, with or without padding) is in nothing the
/// engine hands back: results, errors (text and debug), details, the known-hosts file, and every
/// log record russh or the engine wrote meanwhile.
#[test]
fn seed_never_echoes() {
    let log = captured();
    let server = server();
    let state = state();
    let creds = Seeded::new(Some(SEED));
    let m = machine(server.port, "~/senko-builds");
    let mut seen = String::new();
    let note = |seen: &mut String, r: &Result<remote::TestResult, Error>| match r {
        Ok(v) => seen.push_str(&serde_json::to_string(v).unwrap()),
        Err(e) => {
            let _ = write!(seen, "{e} {e:?} {:?}", e.detail());
        }
    };
    note(
        &mut seen,
        &remote::test_machine(&m, &creds, state.path(), &CancelToken::new()),
    );
    trust(state.path(), server.port, &server.fingerprint());
    note(
        &mut seen,
        &remote::test_machine(&m, &creds, state.path(), &CancelToken::new()),
    );
    let (openssh, fingerprint) = remote::public_key(&creds, "senko").unwrap();
    seen.push_str(&openssh);
    seen.push_str(&fingerprint);
    server.set_host_seed(HOST_B);
    note(
        &mut seen,
        &remote::test_machine(&m, &creds, state.path(), &CancelToken::new()),
    );
    let wrong = SshServer::start(Options {
        host_seed: HOST_A,
        authorized: vec![],
        password_only: false,
    });
    trust(state.path(), wrong.port, &wrong.fingerprint());
    note(
        &mut seen,
        &remote::test_machine(
            &machine(wrong.port, "~/b"),
            &creds,
            state.path(),
            &CancelToken::new(),
        ),
    );
    seen.push_str(&String::from_utf8_lossy(
        &std::fs::read(state.path().join("known_hosts.json")).unwrap(),
    ));
    assert!(creds.asked() >= 2, "the seed was used");
    let log = log.lock().unwrap().clone();
    assert!(!log.is_empty(), "russh's log was captured");

    let hex: String = SEED.iter().map(|b| format!("{b:02x}")).collect();
    let forms = [
        hex.clone(),
        hex.to_uppercase(),
        base64::engine::general_purpose::STANDARD.encode(SEED),
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(SEED),
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(SEED),
        String::from_utf8_lossy(&SEED).into_owned(),
        format!("{:?}", SEED),
        format!("{:?}", &SEED[..16]),
    ];
    for (what, text) in [("results", &seen), ("log", &log)] {
        for form in &forms {
            assert!(
                !text.contains(form.as_str()),
                "the seed is in the {what}: {form}"
            );
        }
    }
}
