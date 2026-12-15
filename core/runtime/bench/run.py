#!/usr/bin/env python3
"""Time the interpreter on fixed shell workloads, through the CLI or a running app's debug RPC.

Every case runs `repeat` times; the report keeps each sample and the median. Nothing here
asserts output: a nonzero exit marks the case failed, a missing required command skips it.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import secrets
import statistics
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[5]
DEFAULT_CASES = Path(__file__).with_name("cases.json")
GUEST_PREFIX = "cd /root 2>/dev/null; "


class Cli:
    """senko-run on this host; `--stats` reports the guest instruction count."""

    def __init__(self, args):
        if not args.rootfs:
            raise SystemExit("--runner needs --rootfs")
        self.prefix = [str(args.runner), "--stats", "--network", args.network, "--memory-mib", str(args.memory_mib),
                       "--rootfs-mib", str(args.rootfs_mib), "--instructions", "4000000000000"]
        if args.storage:
            self.prefix += ["--storage", str(args.storage)]
        self.prefix += ["--rootfs", str(args.rootfs)]
        self.description = {"transport": "cli", "runner": str(args.runner), "runner_sha256": hashlib.sha256(args.runner.read_bytes()).hexdigest(),
                            "rootfs": str(args.rootfs), "storage": str(args.storage) if args.storage else None,
                            "network": args.network, "memory_mib": args.memory_mib, "rootfs_mib": args.rootfs_mib}

    def run(self, command, timeout):
        started = time.monotonic()
        try:
            done = subprocess.run([*self.prefix, "/bin/sh", "-c", GUEST_PREFIX + command], stdin=subprocess.DEVNULL,
                                  capture_output=True, timeout=timeout)
        except subprocess.TimeoutExpired:
            return {"status": "timeout", "seconds": time.monotonic() - started}
        seconds = time.monotonic() - started
        stderr = done.stderr.decode(errors="replace")
        match = re.search(r"^senko-run: instructions=(\d+)$", stderr, re.M)
        return {"status": "ok" if done.returncode == 0 else "fail", "exit": done.returncode, "seconds": seconds,
                "stdout": done.stdout.decode(errors="replace")[:4096],
                "stderr": re.sub(r"^senko-run: instructions=\d+\n?", "", stderr, flags=re.M)[:4096],
                "instructions": int(match.group(1)) if match else None}


class Rpc:
    """debug.shellExecute on a Debug build; the app measures the command's own duration."""

    def __init__(self, args):
        sys.path.insert(0, str(ROOT / "tools/debug-rpc"))
        import senko_rpc  # noqa: E402
        self.rpc = senko_rpc
        self.url, origin = senko_rpc.endpoint(args.rpc)
        record = json.loads(Path(args.token_file).expanduser().read_text(encoding="utf-8"))
        if record.get("origin") != origin:
            raise SystemExit("token file belongs to a different server origin")
        self.key = senko_rpc.unhex(record.get("token"), 32)
        self.session = args.session_id
        info = self.call("debug.appInfo", {}, 30)
        self.description = {"transport": "rpc", "url": args.rpc, "app": {k: info.get(k) for k in ("app", "version", "build", "buildDate")},
                            "device": info.get("_device")}

    def call(self, method, params, timeout):
        request_id = secrets.token_hex(16)
        request, nonce = self.rpc.seal(self.key, {"jsonrpc": "2.0", "id": request_id, "method": method, "params": params})
        response = self.rpc.opened(self.key, nonce, self.rpc.exchange(self.url, "/", request, timeout + 30), request_id)
        if "error" in response:
            raise RuntimeError(json.dumps(response["error"]))
        result = response["result"]
        if "_meta" in response and isinstance(result, dict):
            result.setdefault("_device", response["_meta"].get("device"))
        return result

    def run(self, command, timeout):
        params = {"command": command, "timeout": min(600, max(1, int(timeout)))}
        if self.session:
            params["sessionId"] = self.session
        result = self.call("debug.shellExecute", params, timeout)
        if result.get("timedOut"):
            return {"status": "timeout", "seconds": result.get("duration")}
        return {"status": "ok" if result.get("exitCode") == 0 else "fail", "exit": result.get("exitCode"),
                "seconds": result.get("duration"), "stdout": str(result.get("stdout", ""))[:4096],
                "stderr": str(result.get("stderr", ""))[:4096], "instructions": None}


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--label", required=True, help="where this ran, e.g. mac-m3-fast or iphone-17-pro")
    parser.add_argument("--report", required=True, type=Path)
    parser.add_argument("--cases", type=Path, default=DEFAULT_CASES)
    parser.add_argument("--group", action="append", default=[], help="run only these groups (repeatable)")
    parser.add_argument("--repeat", type=int, default=3)
    parser.add_argument("--timeout", type=float, default=300)
    cli = parser.add_argument_group("CLI transport")
    cli.add_argument("--runner", type=Path, help="senko-run binary")
    cli.add_argument("--rootfs", type=Path, help="extracted ARM64 Alpine rootfs")
    cli.add_argument("--storage", type=Path, help="persistent store; required for python/node groups installed with apk")
    cli.add_argument("--network", default="disabled", choices=["disabled", "loopback", "host"])
    cli.add_argument("--memory-mib", type=int, default=256)
    cli.add_argument("--rootfs-mib", type=int, default=256)
    rpc = parser.add_argument_group("debug RPC transport")
    rpc.add_argument("--rpc", help="origin of a running Debug build, e.g. http://127.0.0.1:8321")
    rpc.add_argument("--token-file", type=Path, help="credential file written by tools/debug-rpc pairing")
    rpc.add_argument("--session-id", help="optional chat session for /var/senko mounts")
    args = parser.parse_args()
    if bool(args.runner) == bool(args.rpc):
        parser.error("choose exactly one transport: --runner or --rpc")
    if args.rpc and not args.token_file:
        parser.error("--rpc needs --token-file")
    if args.repeat < 1 or args.timeout <= 0:
        parser.error("repeat and timeout must be positive")
    raw = args.cases.read_bytes()
    suite = json.loads(raw)
    cases = [c for c in suite["cases"] if not args.group or c["group"] in args.group]
    if not cases:
        parser.error("no cases selected")
    transport = Cli(args) if args.runner else Rpc(args)
    available = {}
    for required in sorted({c["requires"] for c in cases if c.get("requires")}):
        probe = transport.run(f"command -v {required} >/dev/null 2>&1 && echo yes || echo no", 120)
        available[required] = probe.get("status") == "ok" and probe.get("stdout", "").strip() == "yes"
    results = []
    width = max(len(c["id"]) for c in cases)
    for case in cases:
        row = {"id": case["id"], "group": case["group"], "command": case["command"]}
        if case.get("requires") and not available[case["requires"]]:
            row["status"] = "skipped"
            row["reason"] = f'{case["requires"]} is not installed'
            print(f'{case["id"]:{width}}  skipped ({row["reason"]})')
            results.append(row)
            continue
        samples = [transport.run(case["command"], args.timeout) for _ in range(args.repeat)]
        row["samples"] = samples
        statuses = {s["status"] for s in samples}
        row["status"] = "ok" if statuses == {"ok"} else "fail" if "fail" in statuses else "timeout"
        seconds = [s["seconds"] for s in samples if s.get("seconds") is not None]
        if seconds:
            row["median_seconds"] = statistics.median(seconds)
            row["min_seconds"] = min(seconds)
        instructions = [s["instructions"] for s in samples if s.get("instructions")]
        if instructions:
            row["median_instructions"] = int(statistics.median(instructions))
        note = f'{row.get("median_seconds", 0):8.3f} s'
        if instructions:
            note += f'  {row["median_instructions"] / 1e6:10.1f} M instr  {row["median_instructions"] / row["median_seconds"] / 1e6:7.1f} MIPS'
        if row["status"] != "ok":
            note += f'  {row["status"].upper()}: {samples[0].get("stderr", "")[:200].strip()}'
        print(f'{case["id"]:{width}}  {note}')
        results.append(row)
    report = {"schema_version": 1, "label": args.label, "host": platform.platform(), "machine": platform.machine(),
              "recorded_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), "suite_sha256": hashlib.sha256(raw).hexdigest(),
              "repeat": args.repeat, "timeout_seconds": args.timeout, "transport": transport.description,
              "available": available, "results": results}
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(report, indent=2) + "\n")
    failed = [r["id"] for r in results if r["status"] not in ("ok", "skipped")]
    print(f'report: {args.report}' + (f'; failed: {", ".join(failed)}' if failed else ""))
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
