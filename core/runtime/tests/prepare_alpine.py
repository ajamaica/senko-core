#!/usr/bin/env python3
"""Verify and extract the pinned ARM64 Alpine rootfs; never follow guest symlinks."""
import hashlib
import os
from pathlib import Path, PurePosixPath
import shutil
import tarfile
import tempfile
import urllib.request

VERSION = "3.21.0"
SHA256 = "f31202c4070c4ef7de9e157e1bd01cb4da3a2150035d74ea5372c5e86f1efac1"
NAME = f"alpine-minirootfs-{VERSION}-aarch64.tar.gz"
URL = f"https://dl-cdn.alpinelinux.org/alpine/v3.21/releases/aarch64/{NAME}"


def prepare(output, source=None):
    output = Path(output).resolve()
    output.mkdir(parents=True, exist_ok=True)
    archive = Path(source) if source else output / NAME
    if not archive.exists():
        with urllib.request.urlopen(URL, timeout=30) as response:
            data = response.read(16 * 1024 * 1024 + 1)
        if hashlib.sha256(data).hexdigest() != SHA256:
            raise ValueError("Alpine archive digest mismatch")
        archive.write_bytes(data)
    if hashlib.sha256(archive.read_bytes()).hexdigest() != SHA256:
        raise ValueError("Alpine archive digest mismatch")
    root = Path(tempfile.mkdtemp(prefix="alpine-", dir=output))
    try:
        with tarfile.open(archive) as tar:
            members = tar.getmembers()
            if len(members) > 16384 or sum(m.size for m in members) > 64 * 1024 * 1024:
                raise ValueError("Alpine archive exceeds bounds")
            for member in members:
                path = PurePosixPath(member.name)
                if path.is_absolute() or ".." in path.parts:
                    raise ValueError("invalid archive path")
            # No symlinks exist while regular files/directories/hardlinks are written.
            for member in members:
                if member.isdir() or member.isfile():
                    tar.extract(member, root, filter="data")
                elif not (member.issym() or member.islnk()):
                    raise ValueError("unexpected special file")
            for member in members:
                if member.islnk():
                    target = PurePosixPath(member.linkname)
                    if target.is_absolute() or ".." in target.parts:
                        raise ValueError("invalid archive hardlink")
                    os.link(root / target, root / member.name)
            for member in members:
                if member.issym():
                    # Absolute targets are guest paths, resolved by the Rust VFS at runtime.
                    (root / member.name).symlink_to(member.linkname)
        return root
    except BaseException:
        shutil.rmtree(root)
        raise
