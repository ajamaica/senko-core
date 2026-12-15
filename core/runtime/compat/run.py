#!/usr/bin/env python3
"""Run explicit Linux compatibility expectations through a caller-supplied backend."""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import selectors
import signal
import subprocess
import time

DEFAULT_CASES = Path(__file__).with_name("cases.json")


def execute(argv, timeout, output_limit):
    """Bound wall time and combined output, including children holding inherited pipes."""
    started = time.monotonic()
    captured = {"stdout": bytearray(), "stderr": bytearray()}
    status = "completed"
    try:
        process = subprocess.Popen(argv, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                   stderr=subprocess.PIPE, start_new_session=True)
    except OSError as error:
        return {"status": "launch_error", "exit": None, "stdout": "", "stderr": str(error),
                "seconds": time.monotonic() - started}
    try:
        with selectors.DefaultSelector() as selector:
            selector.register(process.stdout, selectors.EVENT_READ, "stdout")
            selector.register(process.stderr, selectors.EVENT_READ, "stderr")
            while selector.get_map() or process.poll() is None:
                remaining_time = timeout - (time.monotonic() - started)
                if remaining_time <= 0:
                    status = "timeout"
                    break
                for key, _ in selector.select(min(remaining_time, 0.05)):
                    chunk = os.read(key.fileobj.fileno(), 16384)
                    if not chunk:
                        selector.unregister(key.fileobj)
                        continue
                    remaining = output_limit - sum(len(value) for value in captured.values())
                    captured[key.data].extend(chunk[:remaining])
                    if len(chunk) > remaining:
                        status = "output_limit"
                        break
                if status != "completed":
                    break
    finally:
        # Also stop descendants after the launcher exits. Remote adapters must provide
        # their own guest cleanup; killing adb/ssh alone cannot promise that.
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        process.wait()
        process.stdout.close()
        process.stderr.close()
    return {"status": status, "exit": process.returncode,
            **{key: bytes(value).decode("utf-8", errors="replace") for key, value in captured.items()},
            "seconds": time.monotonic() - started}


def load_cases(path, groups):
    raw = path.read_bytes()
    suite = json.loads(raw)
    if suite.get("schema_version") != 1 or not isinstance(suite.get("cases"), list):
        raise ValueError("unsupported case manifest")
    ids = set()
    for case in suite["cases"]:
        if not all(isinstance(case.get(key), str) and case[key] for key in ("id", "group", "command")):
            raise ValueError("case id, group and command must be nonempty strings")
        if case["id"] in ids:
            raise ValueError("duplicate case id: " + case["id"])
        ids.add(case["id"])
        if not isinstance(case.get("stdout"), str) or type(case.get("exit")) is not int:
            raise ValueError("cases require exact stdout and exit expectations")
    available = {case["group"] for case in suite["cases"]}
    if set(groups) - available:
        raise ValueError("unknown groups: " + ", ".join(sorted(set(groups) - available)))
    selected = [case for case in suite["cases"] if not groups or case["group"] in groups]
    if not selected:
        raise ValueError("no cases selected")
    omitted = [case["id"] for case in suite["cases"] if case not in selected]
    return selected, omitted, hashlib.sha256(raw).hexdigest()


def run_cases(cases, runner, timeout, output_limit):
    results = []
    for case in cases:
        result = execute([*runner, "/bin/sh", "-c", case["command"]], timeout, output_limit)
        if result["status"] == "completed":
            result["status"] = "pass" if result["exit"] == case["exit"] and result["stdout"] == case["stdout"] else "fail"
        results.append({"id": case["id"], "group": case["group"], "command": case["command"],
                        "expected": {"stdout": case["stdout"], "exit": case["exit"]}, **result})
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cases", type=Path, default=DEFAULT_CASES)
    parser.add_argument("--label", required=True, help="backend name, e.g. ish-arm64 or proot-android")
    parser.add_argument("--rootfs-id", required=True, help="caller-recorded rootfs version or digest")
    parser.add_argument("--report", required=True, type=Path)
    parser.add_argument("--group", action="append", default=[])
    parser.add_argument("--timeout", type=float, default=30)
    parser.add_argument("--output-limit", type=int, default=256 * 1024)
    parser.add_argument("--runner", nargs=argparse.REMAINDER, default=[],
                        help="backend executable and prefix args; must be the last option")
    args = parser.parse_args()
    if not math.isfinite(args.timeout) or args.timeout <= 0 or args.output_limit <= 0:
        parser.error("timeout and output limit must be positive finite values")
    try:
        cases, omitted, digest = load_cases(args.cases, args.group)
    except (OSError, ValueError) as error:
        parser.error(str(error))
    results = run_cases(cases, args.runner, args.timeout, args.output_limit)
    report = {"schema_version": 1, "backend": args.label, "rootfs_id": args.rootfs_id,
              "host": platform.platform(), "runner": args.runner, "suite_sha256": digest,
              "timeout_seconds": args.timeout, "output_limit_bytes": args.output_limit,
              "omitted_cases": omitted, "results": results}
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(report, indent=2) + "\n")
    passed = sum(result["status"] == "pass" for result in results)
    for result in results:
        print(f'{result["status"]:12} {result["id"]} ({result["seconds"]:.3f}s)')
    print(f"{passed}/{len(results)} passed; {len(omitted)} omitted; report: {args.report}")
    return 0 if passed == len(results) else 1


if __name__ == "__main__":
    raise SystemExit(main())
