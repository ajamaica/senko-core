#!/usr/bin/env python3
"""Run the Android owner's actual bootstrap through the real Rust C boundary."""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
from prepare_alpine import prepare


def snapshot(root):
    result = {}
    for path in sorted(root.rglob('*')):
        stat = path.lstat()
        value = os.readlink(path) if path.is_symlink() else (
            hashlib.sha256(path.read_bytes()).hexdigest() if path.is_file() else 'directory')
        result[str(path.relative_to(root))] = (stat.st_mode, stat.st_mtime_ns, value)
    return result


def main():
    bridge, output = (Path(path).resolve() for path in sys.argv[1:3])
    repo = Path(__file__).resolve().parents[5]
    owner = repo/'src/android/app/src/main/java/com/usesenko/app/sandbox/RustRuntimeKernel.kt'
    kotlin = owner.read_text().split('internal const val BOOTSTRAP = ', 1)[1].split('internal fun defaultEnvironment', 1)[0]
    bootstrap = ''.join(json.loads(value) for value in re.findall(r'"(?:[^"\\]|\\.)*"', kotlin))
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='senko-bootstrap-') as temporary:
        root = Path(temporary)
        source = prepare(root, os.environ.get('SENKO_RUNTIME_ALPINE_ARCHIVE'))
        (source/'root/retained-user-file').write_text('keep my data\n')
        before = snapshot(source)
        assets, store = root/'assets', root/'store'
        shutil.copytree(repo/'src/android/app/src/main/assets/default_mount', assets)
        # Android's Gradle build and iOS both layer the shared tree over the platform assets.
        shutil.copytree(repo/'src/shared/default_mount', assets, dirs_exist_ok=True)
        (assets/'etc/resolv.conf').write_text('nameserver 127.0.0.1\n')
        for path in (assets/'usr/local/bin').iterdir():
            path.chmod(0o755)
        def config(script, mounted=False):
            value = {'rootfs': str(source), 'storage': str(store), 'legacy_android': True,
                     'args': ['/bin/sh', '-c', script], 'instructions': 100_000_000}
            if mounted:
                value.update(create_mount_targets=True, mounts=[{
                    'source': str(assets), 'target': '/run/senko-assets', 'read_only': True}])
            return json.dumps(value)
        verify = 'set -e; test "$(cat /root/retained-user-file)" = "keep my data"; ' \
                 'test "$(cat /etc/resolv.conf)" = "nameserver 127.0.0.1"; ' \
                 'test -x /usr/local/bin/senko-mcp-cli; test -d /var/senko/mcp-servers; ' \
                 'test "$(readlink /var/minis)" = /var/senko; test ! -e /usr/local/bin/minis-mcp-cli; ' \
                 'test "$(stat -c %a /usr/local/lib/senko-mcp-cli/main.py)" = 444; ' \
                 "printf 'shared-store\\n'"
        # The C fixture creates both readers before running the writer, then
        # closes every session and reopens the store for the third configuration.
        subprocess.run([str(bridge), config(bootstrap, True), config(verify), config(verify)],
                       check=True, timeout=120)
        (assets/'etc/hostname').write_text('updated-app-overlay\n')
        updated = verify + '; test "$(cat /etc/hostname)" = updated-app-overlay'
        subprocess.run([str(bridge), config(bootstrap, True), config(updated), config(updated)],
                       check=True, timeout=120)
        assert snapshot(source) == before, 'bootstrap changed the migration source' 
        assert (assets/'etc/resolv.conf').read_text() == 'nameserver 127.0.0.1\n'
        (output/'bootstrap-report.json').write_text(json.dumps({
            'status': 'pass', 'checks': ['actual-android-bootstrap', 'asset-overlay', 'dns',
            'executable-wrappers', 'readonly-library', 'persistent-reopen', 'legacy-source-preserved']}, indent=2)+'\n')
        print('PASS Android runtime bootstrap, app assets, DNS, durable reopen, and original source preservation')


if __name__ == '__main__':
    main()
