#!/usr/bin/env python3
"""Real Alpine filesystem mutations across separate runtime processes and C ABI sessions."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from prepare_alpine import prepare


def main():
    runner, output = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()
    output.mkdir(parents=True, exist_ok=True)
    root = Path(tempfile.mkdtemp(prefix="senko-store-"))
    try:
        source, store = prepare(root, os.environ.get("SENKO_RUNTIME_ALPINE_ARCHIVE")), root / "store"
        prefix = [str(runner), "--instructions", "100000000", "--storage", str(store), "--rootfs", str(source), "/bin/sh", "-c"]
        def run(script):
            result = subprocess.run([*prefix, script], capture_output=True, text=True, timeout=60)
            assert result.returncode == 0, (result.returncode, result.stdout, result.stderr)
            assert not result.stderr, result.stderr
            return result.stdout
        run("set -e; mkdir -p /root/store; printf durable > /root/store/value; ln /root/store/value /root/store/hard; "
            "ln -s value /root/store/link; chmod 751 /root/store/value; chown 123:456 /root/store/value; "
            "touch -t 200001010101.01 /root/store/value; printf removed > /root/store/remove; rm /root/store/remove; sync")
        assert not (source / "root/store").exists(), "guest writes escaped into import source"
        assert run("set -e; cat /root/store/link; printf '\\n'; stat -c '%a %u %g %h %Y' /root/store/hard") == "durable\n751 123 456 2 946688461\n"
        run("set -e; mv /root/store/value /root/store/renamed; printf changed > /root/store/hard; test ! -e /root/store/link")
        assert run("set -e; cat /root/store/renamed; test ! -e /root/store/remove; test ! -e /root/store/value") == "changed"
        checks = ["cli-restart-metadata-hardlinks-symlinks", "cli-rename-unlink-write-through-hardlink", "import-source-unchanged"]
        if len(sys.argv) > 3:
            def config(script):
                return json.dumps({"rootfs": str(source), "storage": str(root / "bridge-store"), "args": ["/bin/sh", "-c", script]})
            subprocess.run([sys.argv[3], config("echo shared-store > /root/shared"), config("cat /root/shared"), config("cat /root/shared")], check=True, timeout=60)
            checks.append("bridge-concurrent-session-sharing-and-reopen")
        (output / "store-report.json").write_text(json.dumps({"checks": checks, "status": "pass"}, indent=2) + "\n")
        print(f"PASS {len(checks)} durable filesystem acceptance checks")
    finally:
        shutil.rmtree(root)

if __name__ == "__main__":
    main()
