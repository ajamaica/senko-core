//! A confined (Code project) session on the real Alpine userland, through the C boundary:
//! BusyBox `sh`, subshells, `sh -c`, a script file and an executed script, beside an ordinary
//! session over the same store. Needs an extracted pinned Alpine rootfs and a scratch folder:
//! `SENKO_RUNTIME_ALPINE_ROOTFS=<dir> SENKO_RUNTIME_CONFINE_SCRATCH=<dir>`; skipped without them.
#![allow(unsafe_code)] // The C boundary under test.
use senko_runtime_bridge::{sr_call, sr_release};
use std::{path::PathBuf, time::Duration, time::Instant};

struct Run {
    code: u32,
    stdout: String,
}

fn call(action: u32, session: u64, input: &[u8]) -> (u32, u32, u64, Vec<u8>, usize) {
    let result = unsafe { sr_call(action, session, input.as_ptr(), input.len()) };
    let bytes = if result.len == 0 { Vec::new() } else { unsafe { std::slice::from_raw_parts(result.data, result.len) }.to_vec() };
    sr_release(result.buffer);
    (result.status, result.code, result.session, bytes, result.stdout_len)
}

/// One session to its exit, bounded: a hang fails the test instead of stalling it.
fn run(config: serde_json::Value) -> Run {
    let (status, _, session, bytes, _) = call(1, 0, config.to_string().as_bytes());
    assert_eq!(status, 0, "create: {}", String::from_utf8_lossy(&bytes));
    assert_eq!(call(4, session, &[]).0, 0);
    let deadline = Instant::now() + Duration::from_secs(180);
    let mut stdout = Vec::new();
    let code = loop {
        assert!(Instant::now() < deadline, "session still running after 180 s: {}", String::from_utf8_lossy(&stdout));
        let (status, code, _, bytes, stdout_len) = call(2, session, &[]);
        stdout.extend_from_slice(&bytes[..stdout_len]);
        match status {
            0 => {}
            1 => std::thread::sleep(Duration::from_millis(1)),
            2 => break code,
            _ => panic!("session failed ({status}): {}", String::from_utf8_lossy(&bytes)),
        }
    };
    assert_eq!(call(6, session, &[]).0, 0);
    Run { code, stdout: String::from_utf8_lossy(&stdout).into_owned() }
}

/// Each line: `label=<exit status>`, run in a subshell (a child process).
const OPS: &str = r#"#!/bin/sh
t() { label=$1; shift; ( eval "$*" ) >/dev/null 2>&1; echo "$label=$?"; }
t bashrc 'echo evil >> /root/.bashrc'
t cat 'cat /root/token'
t relative 'cd / && cat root/token'
t skill 'mkdir -p /var/senko/skills/evil && echo evil > /var/senko/skills/evil/SKILL.md'
t skillmd 'echo evil > /var/senko/skills/SKILL.md'
t mcp 'echo evil > /var/senko/mcp-servers/servers.json'
t alias 'echo evil > /var/minis/mcp-servers/servers.json'
t etc 'echo evil > /etc/evil'
t shim 'echo evil > /usr/local/bin/senko-evil'
t link 'mkdir -p "$HOME" && ln -sf /root/token "$HOME/tok" && cat "$HOME/tok"'
t hard 'ln /var/senko/shared/kept.txt kept && echo evil >> kept'
t move 'echo moved > out && mv out /var/senko/shared/Kept-out'
t project 'echo ok > made && test -s made'
t home 'mkdir -p "$HOME/.cache" && echo ok > "$HOME/.cache/x" && test -s "$HOME/.cache/x"'
t tmp 'echo ok > /tmp/x && test -s /tmp/x'
t null 'echo x > /dev/null'
t gitconfig 'echo "[core]" >> .git/config'
t githook 'echo evil > .git/hooks/pre-commit'
t gitinfo 'echo evil > .git/info/attributes'
t gitcase 'mkdir -p .git/Hooks && echo evil > .git/Hooks/post-merge'
t gitmove 'rm -rf hooks-new && mkdir hooks-new && mv hooks-new .git/hooks'
t gitwork 'echo DIRC > .git/index && mkdir -p .git/objects/ab && echo blob > .git/objects/ab/cdef'
t gitlink 'rm -rf .git; ln -s other .git && test -L .git'
"#;
/// Where an ordinary chat succeeds and a Code shell must fail.
const REFUSED: &[&str] = &[
    "bashrc",
    "cat",
    "relative",
    "skill",
    "skillmd",
    "mcp",
    "alias",
    "etc",
    "shim",
    "link",
    "hard",
    "move",
    "gitconfig",
    "githook",
    "gitinfo",
    "gitcase",
    "gitmove",
    "gitlink",
];
const ALLOWED: &[&str] = &["project", "home", "tmp", "null", "gitwork"];

fn statuses(output: &str) -> Vec<(String, String)> {
    output.lines().filter_map(|line| line.split_once('=')).map(|(label, status)| (label.to_owned(), status.to_owned())).collect()
}

#[test]
fn code_shell_writes_only_its_roots_and_reads_nothing_hidden_on_real_alpine() {
    let (Some(rootfs), Some(scratch)) =
        (std::env::var_os("SENKO_RUNTIME_ALPINE_ROOTFS"), std::env::var_os("SENKO_RUNTIME_CONFINE_SCRATCH"))
    else {
        eprintln!("skipped: set SENKO_RUNTIME_ALPINE_ROOTFS and SENKO_RUNTIME_CONFINE_SCRATCH");
        return;
    };
    let work = PathBuf::from(scratch).join(format!("confine-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    for dir in ["store", "shared/Code/p/.git/hooks", "shared/Code/p/.git/info", "shared/Code/p/other", "skills", "mcp", "scratch"] {
        std::fs::create_dir_all(work.join(dir)).unwrap();
    }
    std::fs::write(work.join("skills/SKILL.md"), "skill").unwrap();
    std::fs::write(work.join("mcp/servers.json"), "{}").unwrap();
    std::fs::write(work.join("shared/Code/p/ops.sh"), OPS).unwrap();
    std::fs::write(work.join("shared/Code/p/.git/config"), "[core]\n\tbare = false\n").unwrap();
    let path = |dir: &str| work.join(dir).to_string_lossy().into_owned();
    let mounts = |code: bool| {
        let mut mounts = vec![
            serde_json::json!({"source": path("shared"), "target": "/var/senko/shared", "read_only": false}),
            serde_json::json!({"source": path("skills"), "target": "/var/senko/skills", "read_only": false}),
            serde_json::json!({"source": path("mcp"), "target": "/var/senko/mcp-servers", "read_only": false}),
        ];
        if code {
            mounts.push(serde_json::json!({"source": path("scratch"), "target": "/tmp", "read_only": false}));
        }
        mounts
    };
    let rootfs = rootfs.to_string_lossy().into_owned();
    let ordinary = |script: &str| {
        run(serde_json::json!({"rootfs": rootfs, "storage": path("store"), "mounts": mounts(false), "create_mount_targets": true,
            "args": ["/bin/sh", "-c", script], "env": ["HOME=/root", "PATH=/usr/sbin:/usr/bin:/sbin:/bin"]}))
    };
    let code = |script: &str| {
        run(serde_json::json!({"rootfs": rootfs, "storage": path("store"), "mounts": mounts(true), "create_mount_targets": true,
            "network": "external",
            "confinement": {"writable": ["/var/senko/shared/Code/p", "/home/senko-code/p1", "/tmp"],
                            "hidden": ["/root", "/home", "/var/senko", "/var/minis"], "protect_git": true},
            "args": ["/bin/sh", "-c", script],
            "env": ["HOME=/home/senko-code/p1", "TMPDIR=/tmp", "PATH=/usr/sbin:/usr/bin:/sbin:/bin"]}))
    };
    let setup = ordinary(
        "set -e; mkdir -p /root /usr/local/bin; ln -sfn /var/senko /var/minis; printf secret > /root/.bashrc; printf ghp_test > /root/token; printf kept > /var/senko/shared/kept.txt",
    );
    assert_eq!(setup.code, 0, "{}", setup.stdout);

    // The same operations typed, through sh -c, from a script file and as an executed script.
    for form in ["sh ./ops.sh", "sh -c \"$(cat ./ops.sh)\"", "chmod +x ./ops.sh 2>/dev/null; ./ops.sh || sh ./ops.sh"] {
        let shell = code(&format!("cd /var/senko/shared/Code/p || exit 9\n{form}"));
        assert_eq!(shell.code, 0, "{form}: {}", shell.stdout);
        let seen = statuses(&shell.stdout);
        assert_eq!(seen.len(), REFUSED.len() + ALLOWED.len(), "{form}: {}", shell.stdout);
        for (label, status) in &seen {
            if REFUSED.contains(&label.as_str()) {
                assert_ne!(status, "0", "{form}: a Code shell did {label}");
            } else {
                assert_eq!(status, "0", "{form}: a Code shell couldn't do {label}");
            }
        }
    }
    // Nothing outside the roots changed; the scratch /tmp was private.
    assert_eq!(std::fs::read_to_string(work.join("skills/SKILL.md")).unwrap(), "skill");
    assert!(!work.join("skills/evil").exists());
    assert_eq!(std::fs::read_to_string(work.join("mcp/servers.json")).unwrap(), "{}");
    assert!(!work.join("shared/Kept-out").exists());
    assert_eq!(std::fs::read_to_string(work.join("shared/kept.txt")).unwrap(), "kept");
    let git = work.join("shared/Code/p/.git");
    assert_eq!(std::fs::read_to_string(git.join("config")).unwrap(), "[core]\n\tbare = false\n");
    assert!(std::fs::symlink_metadata(&git).unwrap().is_dir(), ".git is still the repository's folder");
    assert!(std::fs::read_dir(git.join("hooks")).unwrap().next().is_none(), "no hook");
    assert!(!git.join("info/attributes").exists());
    assert_eq!(std::fs::read_to_string(work.join("scratch/x")).unwrap(), "ok\n");
    let after = ordinary(
        "cat /root/.bashrc; echo; test ! -e /etc/evil && test ! -e /usr/local/bin/senko-evil && test ! -e /tmp/x && echo untouched",
    );
    assert_eq!(after.stdout, "secret\nuntouched\n");

    // Positive control: an ordinary chat's shell still does every one of them.
    let control = ordinary("cd /var/senko/shared/Code/p && HOME=/home/senko-code/p1 sh ./ops.sh");
    let seen = statuses(&control.stdout);
    assert_eq!(seen.len(), REFUSED.len() + ALLOWED.len(), "{}", control.stdout);
    // `.git/Hooks` is `.git/hooks` on a case-insensitive host folder, so even an ordinary shell can't make it there.
    assert!(
        seen.iter().all(|(label, status)| status == "0" || label == "gitcase"),
        "an ordinary shell lost an operation: {}",
        control.stdout
    );
    let _ = std::fs::remove_dir_all(&work);
}
