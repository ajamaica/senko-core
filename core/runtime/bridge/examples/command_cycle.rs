//! Times what one tool call costs around the command itself: the store, the mounts and the
//! saves. Runs the same boundary calls an app makes for a shell command, against an existing
//! store directory (a copy of a real install, so the cost is the one its owner pays).
//!
//!   cargo run --profile fast -p senko-runtime-bridge --example command_cycle -- \
//!       --storage <store dir> [--mount <host dir>=<guest dir>]... [--rounds 20] \
//!       [--command 'echo hi'] [--file-views 2] [--native 0]
//!
//! `--file-views` is how many file views the host opens around each command (an app that lists
//! files before and after a command opens two). `--native` is how many host commands each
//! session registers, as an app that offers its own tools to the guest does. Prints the median time of each step and the
//! whole round, and how many times a round saved the store's index (each save is two flushes of
//! the device's cache); run it under `/usr/bin/time -l` for instructions retired on a busy machine.
#![allow(unsafe_code)]
use senko_runtime_bridge::{SrResult, sr_call, sr_release};
use std::{
    os::unix::fs::MetadataExt,
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

static INDEX: OnceLock<std::path::PathBuf> = OnceLock::new();
static INDEX_INODE: AtomicU64 = AtomicU64::new(0);
static SAVES: AtomicU64 = AtomicU64::new(0);

fn call(action: u32, id: u64, input: &[u8]) -> (SrResult, Vec<u8>) {
    let result = unsafe { sr_call(action, id, input.as_ptr(), input.len()) };
    let bytes = if result.len == 0 { Vec::new() } else { unsafe { std::slice::from_raw_parts(result.data, result.len) }.to_vec() };
    sr_release(result.buffer);
    // A save publishes the index by renaming a new file over it, so its inode changes.
    if let Some(inode) = INDEX.get().and_then(|path| std::fs::metadata(path).ok()).map(|metadata| metadata.ino())
        && INDEX_INODE.swap(inode, Ordering::Relaxed) != inode
    {
        SAVES.fetch_add(1, Ordering::Relaxed);
    }
    (result, bytes)
}
fn must(action: u32, id: u64, input: &[u8]) -> (SrResult, Vec<u8>) {
    let (result, bytes) = call(action, id, input);
    assert!(result.status != 3, "action {action} failed: {}", String::from_utf8_lossy(&bytes));
    (result, bytes)
}
fn median(values: &mut [Duration]) -> f64 {
    values.sort();
    values[values.len() / 2].as_secs_f64() * 1000.0
}

fn main() {
    let mut storage = None;
    let mut mounts = Vec::new();
    let mut rounds = 20usize;
    let mut command = String::from("echo hi");
    let mut file_views = 2usize;
    let mut native_commands = 0usize;
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        let mut value = || args.next().unwrap_or_else(|| panic!("{flag} needs a value"));
        match flag.as_str() {
            "--storage" => storage = Some(value()),
            "--mount" => {
                let pair = value();
                let (source, target) = pair.split_once('=').expect("--mount <host dir>=<guest dir>");
                mounts.push(serde_json::json!({"source": source, "target": target, "read_only": false, "app_owned": true}));
            }
            "--rounds" => rounds = value().parse().expect("--rounds <count>"),
            "--command" => command = value(),
            "--file-views" => file_views = value().parse().expect("--file-views <count>"),
            "--native" => native_commands = value().parse().expect("--native <count>"),
            _ => panic!("unknown option {flag}"),
        }
    }
    let storage = storage.expect("--storage <store dir>");
    INDEX.set(std::path::Path::new(&storage).join("rootfs.bin")).unwrap();
    let scratch = std::env::temp_dir().join(format!("senko-command-cycle-{}", std::process::id()));
    let (source, native) = (scratch.join("source"), scratch.join("native"));
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(&native).unwrap();
    let view = serde_json::to_vec(&serde_json::json!({"rootfs": source, "storage": storage, "native_directory": native, "mounts": mounts}))
        .unwrap();
    let commands: Vec<_> = (0..native_commands)
        .map(|i| serde_json::json!({"path": format!("/usr/local/bin/host-tool-{i}"), "handler": format!("tool-{i}")}))
        .collect();
    let process = serde_json::to_vec(&serde_json::json!({
        "rootfs": source, "storage": storage, "native_directory": native, "mounts": mounts, "create_mount_targets": true,
        "native_commands": commands,
        "args": ["/bin/sh", "-c", command], "env": ["PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin", "HOME=/root"],
        "network": "host",
    }))
    .unwrap();

    let list = |path: &str| {
        let id = must(17, 0, &view).0.session;
        let mut directories = vec![path.to_string()];
        let mut files = 0usize;
        while let Some(directory) = directories.pop() {
            let request = serde_json::to_vec(&serde_json::json!({"op": "list", "path": directory})).unwrap();
            let (reply, bytes) = call(18, id, &request);
            if reply.status != 0 {
                continue;
            }
            for entry in serde_json::from_slice::<Vec<serde_json::Value>>(&bytes).unwrap_or_default() {
                let (Some(path), Some(mode)) = (entry["path"].as_str(), entry["mode"].as_u64()) else { continue };
                let name = path.rsplit('/').next().unwrap_or_default();
                if name.is_empty() || name == "." || name == ".." {
                    continue;
                }
                if mode & 0o170000 == 0o40000 {
                    directories.push(format!("{directory}/{name}"));
                } else {
                    files += 1;
                }
            }
        }
        must(19, id, b"");
        files
    };
    let run = || {
        let id = must(1, 0, &process).0.session;
        let mut output = Vec::new();
        loop {
            let (reply, bytes) = must(2, id, b"");
            output.extend_from_slice(&bytes[..reply.stdout_len]);
            match reply.status {
                0 => {
                    must(16, id, b"");
                }
                1 => std::thread::sleep(Duration::from_millis(1)),
                _ => break,
            }
        }
        // What the command changed in mounted folders, as an app asks before it lets go.
        let changed = serde_json::from_slice::<Vec<serde_json::Value>>(&must(20, id, b"").1).map_or(0, |changes| changes.len());
        must(6, id, b"");
        (output, changed)
    };

    let (mut views, mut commands, mut totals, mut saves) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut listed = 0;
    let (mut output, mut changed) = (Vec::new(), 0);
    for _ in 0..rounds {
        let saved = SAVES.load(Ordering::Relaxed);
        let start = Instant::now();
        let mut view_time = Duration::ZERO;
        for _ in 0..file_views / 2 + file_views % 2 {
            let at = Instant::now();
            listed = list("/var/senko");
            view_time += at.elapsed();
        }
        let at = Instant::now();
        (output, changed) = run();
        commands.push(at.elapsed());
        for _ in 0..file_views / 2 {
            let at = Instant::now();
            listed = list("/var/senko");
            view_time += at.elapsed();
        }
        views.push(view_time);
        totals.push(start.elapsed());
        saves.push(SAVES.load(Ordering::Relaxed) - saved);
    }
    saves.sort();
    let _ = std::fs::remove_dir_all(&scratch);
    println!(
        "rounds={rounds} file_views={file_views} listed={listed} changed={changed} output={:?}\nmedian ms: round {:.2}  command {:.2}  file views {:.2}  index saves per round {}",
        String::from_utf8_lossy(&output).trim_end(),
        median(&mut totals),
        median(&mut commands),
        median(&mut views),
        saves[saves.len() / 2]
    );
}
