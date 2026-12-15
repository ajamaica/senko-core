#!/usr/bin/env python3
"""Import the shipping iOS seed format through the real C ABI, then reopen it."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import zipfile
from prepare_alpine import NAME, prepare


def main():
    bridge = Path(sys.argv[1]).resolve()
    repo = Path(__file__).resolve().parents[5]
    with tempfile.TemporaryDirectory(prefix="senko-seed-") as directory:
        root = Path(directory)
        source = os.environ.get("SENKO_RUNTIME_ALPINE_ARCHIVE")
        if source:
            archive = Path(source)
        else:
            prepare(root)
            archive = root / NAME
        zip_path = root / "seed.zip"
        subprocess.run([sys.executable, str(repo / "deps/prepare_runtime_seed.py"), str(archive), str(zip_path)], check=True)
        seed = root / "unpacked/alpine-rootfs"
        if sys.platform == "darwin":
            extractor = root / "extract-seed"
            subprocess.run(["xcrun", "swiftc", str(repo/"src/ios/Terminal/RuntimeSeed.swift"),
                            str(Path(__file__).with_name("swift_seed.swift")), "-o", str(extractor)], check=True)
            subprocess.run([str(extractor), str(zip_path), str(seed)], check=True)
            # Fail closed before publishing a directory, including a late CRC
            # error after earlier entries have already been decompressed.
            original = zip_path.read_bytes()
            with zipfile.ZipFile(zip_path) as zip:
                last = next(info for info in reversed(zip.infolist()) if info.file_size > 100)
            import struct
            offset = last.header_offset
            name, extra = struct.unpack_from("<HH", original, offset + 26)
            damaged = bytearray(original)
            damaged[offset + 30 + name + extra + last.compress_size // 2] ^= 0x40
            cases = {"crc": bytes(damaged), "truncated": original[:-9], "tiny": b"PK"}
            for label, content in cases.items():
                broken = root / (label + ".zip"); broken.write_bytes(content)
                target = root / (label + "-output")
                result = subprocess.run([str(extractor), str(broken), str(target)], capture_output=True)
                assert result.returncode != 0 and not target.exists(), label
            for name, mode in [("alpine-rootfs/../../outside", 0o100644), ("alpine-rootfs/data/link", 0o120777)]:
                broken = root / "unsafe.zip"
                with zipfile.ZipFile(broken, "w") as zip:
                    info = zipfile.ZipInfo(name); info.external_attr = mode << 16
                    zip.writestr(info, b"/outside")
                target = root / "unsafe-output"
                result = subprocess.run([str(extractor), str(broken), str(target)], capture_output=True)
                assert result.returncode != 0 and not target.exists(), name
            result = subprocess.run([str(extractor), str(zip_path), str(seed)], capture_output=True)
            assert result.returncode != 0  # never overwrite an existing installation
            assert not list(root.rglob(".senko-seed-*"))
        else:
            with zipfile.ZipFile(zip_path) as zip:
                zip.extractall(root / "unpacked")  # Builder emits safe regular files.
        before = {str(p.relative_to(seed)): hashlib.sha256(p.read_bytes()).hexdigest() for p in seed.rglob("*") if p.is_file()}
        def config(script, imported=False):
            return json.dumps(dict(rootfs=str(root / "missing" if imported else seed / "data"),
                legacy_metadata=str(root / "missing.json" if imported else seed / "metadata.json"),
                storage=str(root / "store"), args=["/bin/sh", "-c", script]))
        script = "set -e; test $(uname -m) = aarch64; test -L /bin/sh; test -x /bin/busybox; test -c /dev/null; test -c /dev/urandom; printf discarded >/dev/null; dd if=/dev/zero of=/root/zeros bs=8 count=1 2>/dev/null; test $(wc -c </root/zeros) = 8; printf 'shared-store\\n' > /root/check"
        subprocess.run([str(bridge), config(script), config("cat /root/check", True), config("cat /root/check", True)], check=True, timeout=60)
        after = {str(p.relative_to(seed)): hashlib.sha256(p.read_bytes()).hexdigest() for p in seed.rglob("*") if p.is_file()}
        assert before == after
        print("PASS iSH-independent seed, Linux modes/links, durable reopen, original seed unchanged")


if __name__ == "__main__":
    main()
