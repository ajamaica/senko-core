#!/usr/bin/env python3
"""Real musl/BusyBox acceptance cases, optionally compared with native ARM64 Linux."""
import argparse
import hashlib
import json
import os
import re
from pathlib import Path
import shutil
import subprocess
import time
from prepare_alpine import prepare, SHA256, VERSION

CASES = [
    ("mkdir-parents-trailing-slash", 'set -e; mkdir -p /tmp/parents/a/b/ /tmp/parents/a/c///; test -d /tmp/parents/a/b; test -d /tmp/parents/a/c; mkdir -p /tmp/parents/a/b/', 0, b""),
    ("numeric-decimals", "printf '%s\\n' 10 -2 0.25 -0.5 3.125 1e10 | sort -n", 0, b"-2\n-0.5\n0.25\n3.125\n10\n1e10\n"),
    ("signal-handler", "trap 'printf caught' USR1; kill -USR1 $$; printf '\\n'", 0, b"caught\n"),
    ("child-signal-handler", "trap 'printf child' CHLD; /bin/sh -c 'exit 0' & wait; printf '\\n'", 0, b"child\n"),
    ("directory-rename", 'set -e; d=$(mktemp -d); mkdir "$d/sub"; echo hi >"$d/sub/file"; mv "$d/sub" "$d/new"; cat "$d/new/file"; rm -rf "$d"; test ! -e "$d"', 0, b"hi\n"),
    ("unlinked-open-file", 'echo kept >/tmp/open; exec 3</tmp/open; rm /tmp/open; cat <&3; test ! -e /tmp/open', 0, b"kept\n"),
    ("hello", 'printf "hello\\n"', 0, b"hello\n"),
    ("pipeline-file", 'printf "b\\na\\n" | sort > /tmp/result; cat /tmp/result', 0, b"a\nb\n"),
    ("three-processes", "printf 'c\\na\\nb\\n' | sort | cat", 0, b"a\nb\nc\n"),
    ("basic-child-exit", "/bin/sh -c 'exit 7'; printf '%s\\n' \"$?\"", 0, b"7\n"),
    ("fork-memory", 'value=parent; (value=child; printf "%s\\n" "$value"); printf "%s\\n" "$value"', 0, b"child\nparent\n"),
    ("substitution", 'value=$(printf "child\\n"); printf "%s\\n" "$value"', 0, b"child\n"),
    ("append", 'printf one > /tmp/result; printf two >> /tmp/result; cat /tmp/result', 0, b"onetwo"),
    ("shared-offset", "printf abc > /tmp/result; exec 3</tmp/result; (cat <&3); cat <&3", 0, b"abc"),
    ("dev-null", 'printf ignored >/dev/null; cat /dev/null; printf "ok\\n"', 0, b"ok\n"),
    ("dev-zero-large-blocks", "dd if=/dev/zero of=/tmp/zeros bs=1M count=20 2>/dev/null && stat -c %s /tmp/zeros", 0, b"20971520\n"),
    ("absolute-symlink", 'test -s /etc/alpine-release && /usr/bin/printf "ok\\n"', 0, b"ok\n"),
    ("cwd", 'cd /tmp; pwd; cd ../..; pwd', 0, b"/tmp\n/\n"),
    ("guest-exit", 'exit 42', 42, b""),
    ("missing-file", 'cat /missing >/dev/null 2>&1; printf "%s\\n" "$?"', 0, b"1\n"),
    ("new-session", 'test ! -e /tmp/result && printf "clean\\n"', 0, b"clean\n"),
    ("proc-meminfo", "free | awk '/^Mem:/ {print $2}'; awk '/^MemTotal:/ {print $2, $3}' /proc/meminfo", 0, b"65536\n65536 kB\n"),
    ("proc-files", "grep -c '^processor' /proc/cpuinfo; grep -c ' aes ' /proc/cpuinfo; head -c 5 /proc/stat; echo; cut -d' ' -f1-3 /proc/mounts /proc/self/mounts; ls /proc", 0,
     b"1\n1\ncpu  \nsenko / senko\nsenko / senko\ncpuinfo\nloadavg\nmeminfo\nmounts\nself\nstat\nuptime\nversion\n"),
    ("proc-read-only", "echo x 2>/dev/null >/proc/meminfo; test \"$(wc -c </proc/meminfo)\" -gt 100 && echo ok", 0, b"ok\n"),
    ("statfs", "df -P /tmp | awk 'NR==2 {print $1, $6, ($2 > 0 && $4 >= 0)}'", 0, b"senko / 1\n"),
    # The senko-hash built-in replaces the guest process with host Rust; its output
    # must match coreutils exactly, through a pipe and a file, for sha256 and sha512.
    ("builtin-hash-stdin", 'printf abc | senko-hash', 0, b"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  -\n"),
    ("builtin-hash-matches-sha256sum", 'head -c 30000 /dev/zero >/tmp/h; test "$(senko-hash </tmp/h)" = "$(sha256sum </tmp/h)"; printf "ok\\n"', 0, b"ok\n"),
    ("builtin-hash-sha512", 'printf abc | senko-hash sha512', 0, b"ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f  -\n"),
    ("builtin-hash-usage-error", 'printf x | senko-hash md5 2>/dev/null; printf "%s\\n" "$?"', 0, b"2\n"),
]

# Preserve every expectation in the broader shell compatibility group.
CASES += [(case["id"], case["command"], case["exit"], case["stdout"].encode())
          for case in json.loads((Path(__file__).parent.parent / "compat/cases.json").read_text())["cases"]
          if case["group"] == "shell"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("runner", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--archive", type=Path, default=os.environ.get("SENKO_RUNTIME_ALPINE_ARCHIVE"))
    parser.add_argument("--reference-json", default=os.environ.get("SENKO_RUNTIME_ALPINE_REFERENCE_JSON"), help="JSON argv prefix for the SAME pinned ARM64 rootfs")
    args = parser.parse_args()
    runner = args.runner.resolve()
    root = prepare(args.output, args.archive)
    reference = json.loads(args.reference_json) if args.reference_json else []
    if not isinstance(reference, list) or not all(isinstance(s, str) for s in reference):
        raise ValueError("reference must be a JSON argv array")
    report = {"rootfs": f"Alpine {VERSION} aarch64", "archive_sha256": SHA256,
              "runner": str(runner), "runner_sha256": hashlib.sha256(runner.read_bytes()).hexdigest(),
              "reference_runner": reference, "results": []}
    try:
        for name, command, expected_exit, expected_stdout in CASES:
            started = time.monotonic()
            result = subprocess.run([str(runner), "--rootfs", str(root), "/bin/sh", "-c", command], capture_output=True, timeout=20)
            row = {"id": name, "command": command, "exit": result.returncode,
                   "stdout": result.stdout.decode(errors="replace"), "stderr": result.stderr.decode(errors="replace"),
                   "seconds": time.monotonic() - started, "reference": "not run"}
            row["status"] = "pass" if (result.returncode, result.stdout) == (expected_exit, expected_stdout) else "fail"
            # ENOSYS remains visible in the report; musl/BusyBox may explicitly fall back.
            if result.stderr and not re.fullmatch(rb"senko-run: [0-9]+ unimplemented syscall\(s\) returned ENOSYS\n", result.stderr):
                row["status"] = "fail"
            if reference:
                native = subprocess.run([*reference, "/bin/sh", "-c", command], capture_output=True, timeout=20)
                row["reference"] = {"exit": native.returncode, "stdout": native.stdout.decode(errors="replace"), "stderr": native.stderr.decode(errors="replace")}
                if (native.returncode, native.stdout, native.stderr) != (expected_exit, expected_stdout, b""):
                    row["status"] = "fail"
            report["results"].append(row)
            print(f"{row['status'].upper()} {name}: {result.stderr.decode().strip()}")
        signal_elf=args.output.parent / "signal.elf"
        if not signal_elf.is_file():
            raise RuntimeError("Run tests/check_elf.py into the parent output directory first (or use test_senko_runtime.sh)")
        signal_hash=hashlib.sha256(signal_elf.read_bytes()).hexdigest()
        elf_report=json.loads((args.output.parent / "report.json").read_text())
        assert elf_report["signal_elf_sha256"]==signal_hash
        shutil.copyfile(signal_elf,root / "tmp/signal")
        (root / "tmp/signal").chmod(0o755)
        signal=subprocess.run([str(runner),"--rootfs",str(root),"/tmp/signal"],capture_output=True,timeout=20)
        report["results"].append({"id":"signal-frame","elf_sha256":signal_hash,"reference":elf_report["signal_reference"],"status":"pass" if (signal.returncode,signal.stdout,signal.stderr)==(0,b"signal ok\n",b"") else "fail", "exit":signal.returncode,"stdout":signal.stdout.decode(errors="replace"),"stderr":signal.stderr.decode(errors="replace")})
        print(f"{report["results"][-1]["status"].upper()} signal-frame")
        vfork_elf=args.output.parent / "vfork.elf"
        vfork_hash=hashlib.sha256(vfork_elf.read_bytes()).hexdigest()
        assert elf_report["vfork_elf_sha256"]==vfork_hash
        shutil.copyfile(vfork_elf,root / "tmp/vfork")
        (root / "tmp/vfork").chmod(0o755)
        vfork=subprocess.run([str(runner),"--rootfs",str(root),"/tmp/vfork"],capture_output=True,timeout=20)
        report["results"].append({"id":"vfork-exec-exit","elf_sha256":vfork_hash,"reference":elf_report["vfork_reference"],"status":"pass" if (vfork.returncode,vfork.stdout,vfork.stderr)==(0,b"vfork-childvfork-parent\n",b"") else "fail", "exit":vfork.returncode,"stdout":vfork.stdout.decode(errors="replace"),"stderr":vfork.stderr.decode(errors="replace")})
        print(f"{report["results"][-1]["status"].upper()} vfork-exec-exit")
        pty_elf=args.output.parent / "pty.elf"
        pty_hash=hashlib.sha256(pty_elf.read_bytes()).hexdigest()
        assert elf_report["pty_elf_sha256"]==pty_hash
        shutil.copyfile(pty_elf,root / "tmp/pty")
        (root / "tmp/pty").chmod(0o755)
        pty=subprocess.run([str(runner),"--rootfs",str(root),"/tmp/pty"],capture_output=True,timeout=20)
        report["results"].append({"id":"pseudo-terminal","elf_sha256":pty_hash,"reference":elf_report["pty_reference"],"status":"pass" if (pty.returncode,pty.stdout,pty.stderr)==(0,b"pty ok\n",b"") else "fail", "exit":pty.returncode,"stdout":pty.stdout.decode(errors="replace"),"stderr":pty.stderr.decode(errors="replace")})
        print(f"{report["results"][-1]["status"].upper()} pseudo-terminal")
        # Host files and prior invocations are unaffected by guest writes.
        assert not (root / "tmp/result").exists()
        path = args.output / "alpine-report.json"
        path.write_text(json.dumps(report, indent=2) + "\n")
        print(f"Report: {path}")
        return int(any(row["status"] != "pass" for row in report["results"]))
    finally:
        shutil.rmtree(root)


if __name__ == "__main__":
    raise SystemExit(main())
