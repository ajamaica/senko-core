#!/usr/bin/env python3
"""Verify a pinned package rootfs, then run every seed case without omissions."""
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import shutil
import subprocess
import sys
import tarfile
import tempfile


def main():
    runner, archive, output = (Path(p).resolve() for p in sys.argv[1:4])
    runner_digest = hashlib.sha256(runner.read_bytes()).hexdigest()
    lock = json.loads(Path(__file__).with_name("packages.lock.json").read_text())
    with archive.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    assert digest == lock["archive_sha256"], "Package rootfs archive does not match packages.lock.json"
    output.mkdir(parents=True, exist_ok=True)
    root = Path(tempfile.mkdtemp(prefix="packages-", dir=output))
    try:
        with tarfile.open(archive) as tar:
            members = tar.getmembers()
            assert len(members) <= 16384 and sum(m.size for m in members) <= 256 << 20
            for member in members:
                path = PurePosixPath(member.name)
                assert not path.is_absolute() and ".." not in path.parts
                assert member.isdir() or member.isfile() or member.issym() or member.islnk()
            for member in members:
                if member.isdir() or member.isfile():
                    tar.extract(member, root, filter="data")
            for member in members:
                if member.islnk():
                    target = PurePosixPath(member.linkname)
                    assert not target.is_absolute() and ".." not in target.parts
                    os.link(root / target, root / member.name)
            for member in members:
                if member.issym():
                    (root / member.name).symlink_to(member.linkname)
        actual = []
        for entry in (root / "lib/apk/db/installed").read_text().split("\n\n"):
            fields = dict(line.split(":", 1) for line in entry.splitlines() if line.startswith(("P:", "V:")))
            if fields:
                actual.append(fields["P"] + "-" + fields["V"])
        assert sorted(actual) == lock["packages"]
        harness = Path(__file__).parent.parent / "compat/run.py"
        common = [sys.executable, str(harness), "--timeout", "240", "--rootfs-id", "packages:" + digest]
        reference = json.loads(os.environ.get("SENKO_RUNTIME_PACKAGES_REFERENCE_JSON", "[]"))
        if reference:
            subprocess.run([*common, "--label", "native-arm64", "--report", str(output / "native.json"), "--runner", *reference], check=True)
        subprocess.run([*common, "--label", "senko-rust", "--report", str(output / "rust.json"), "--runner", str(runner),
                        "--network", "loopback", "--rootfs-mib", "256", "--memory-mib", "256",
                        "--instructions", "2000000000", "--rootfs", str(root)], check=True)
        report = json.loads((output / "rust.json").read_text())
        assert not report["omitted_cases"]
        report["archive_sha256"] = digest
        report["package_lock_sha256"] = hashlib.sha256(Path(__file__).with_name("packages.lock.json").read_bytes()).hexdigest()
        assert hashlib.sha256(runner.read_bytes()).hexdigest() == runner_digest, "Runner changed during the suite"
        report["runner_sha256"] = runner_digest
        report["native_report"] = "native.json" if reference else "not run"
        (output / "rust.json").write_text(json.dumps(report, indent=2) + "\n")
        if os.environ.get("SENKO_RUNTIME_CHECK_INSTALLS", "1") != "0":
            from check_installs import check
            check(runner, root, output / "installs")
    finally:
        shutil.rmtree(root)


if __name__ == "__main__":
    main()
