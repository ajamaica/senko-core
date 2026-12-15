#!/usr/bin/env python3
"""Compile the actual Swift process adapter and run it against the Rust C ABI."""
import os
import hashlib
import sqlite3
import struct
from pathlib import Path
import subprocess
import sys
import tempfile
from prepare_alpine import prepare


def main():
    if sys.platform != 'darwin':
        print('SKIP Swift process integration: requires Apple toolchain')
        return
    library, output = (Path(value).resolve() for value in sys.argv[1:3])
    repo = Path(__file__).resolve().parents[5]
    output.mkdir(parents=True, exist_ok=True)
    binary = output/'swift-process-test'
    subprocess.run(['xcrun', 'swiftc', '-I', str(repo/'src/shared/core/include'),
                    str(repo/'src/ios/Terminal/RustRuntimeSession.swift'),
                    str(repo/'src/ios/Terminal/RustRuntimeProcess.swift'),
                    str(repo/'src/ios/Terminal/RuntimeCPUGovernor.swift'),
                    str(repo/'src/ios/Terminal/RuntimeMountObserver.swift'),
                    str(repo/'src/ios/Terminal/RustRuntimeKernel.swift'),
                    str(repo/'src/ios/Terminal/RustCommandExecutor.swift'),
                    str(repo/'src/ios/Terminal/RustRuntimeFiles.swift'),
                    str(repo/'src/ios/Terminal/RustRuntimeNativeIO.swift'),
                    str(repo/'src/ios/Terminal/RustNativeRegistry.swift'),
                    str(repo/'src/ios/Terminal/RustNativeInvocation.swift'),
                    str(repo/'src/ios/Terminal/RustRuntimeLegacyImport.swift'),
                    str(Path(__file__).with_name('swift_process.swift')), str(library), '-o', str(binary)],
                   check=True, timeout=60)
    governor = output/'swift-governor-test'
    subprocess.run(['xcrun', 'swiftc', str(repo/'src/ios/Terminal/RuntimeCPUGovernor.swift'),
                    str(Path(__file__).with_name('swift_governor.swift')), '-o', str(governor)], check=True, timeout=60)
    subprocess.run([str(governor)], check=True, timeout=10)
    terminal = output/'swift-terminal-output-test'
    subprocess.run(['xcrun', 'swiftc', str(repo/'src/ios/Terminal/RuntimeTerminalOutput.swift'),
                    str(Path(__file__).with_name('swift_terminal_output.swift')), '-o', str(terminal)], check=True, timeout=60)
    subprocess.run([str(terminal)], check=True, timeout=10)
    with tempfile.TemporaryDirectory(prefix='senko-swift-process-') as folder:
        root = Path(folder)
        source = prepare(root, os.environ.get('SENKO_RUNTIME_ALPINE_ARCHIVE'))
        # Legacy mount links can exist without a fakefs metadata row. Never
        # follow even a dangling host target, or remove unrelated guest links.
        mount = source/'var/minis/attachments'
        mount.parent.mkdir(parents=True, exist_ok=True)
        mount.symlink_to(root/'missing-host-directory')
        (source/'root/unrelated-link').symlink_to('/root/missing')
        database = root/'legacy.db'
        with sqlite3.connect(database) as db:
            db.executescript('PRAGMA user_version=3; CREATE TABLE stats(inode INTEGER PRIMARY KEY, stat BLOB); CREATE TABLE paths(path BLOB PRIMARY KEY, inode INTEGER);')
            db.execute('INSERT INTO stats VALUES(1,?)', (struct.pack('<IIII', 0o40755, 0, 0, 0),))
            db.execute('INSERT INTO paths VALUES(?,1)', (b'',))
        original = hashlib.sha256(database.read_bytes()).hexdigest()
        subprocess.run([str(binary), str(source), str(root/'state'), str(database)], check=True, timeout=60)
        assert mount.is_symlink() and os.readlink(mount) == str(root/'missing-host-directory')
        assert hashlib.sha256(database.read_bytes()).hexdigest() == original


if __name__ == '__main__':
    main()
