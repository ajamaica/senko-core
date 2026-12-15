#!/usr/bin/env python3
"""Legacy SQLite export -> Rust import -> shell -> durable reopen, without source writes."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import sqlite3
import stat
import struct
import subprocess
import sys
import tempfile
from prepare_alpine import prepare


def main():
    bridge, output = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='senko-legacy-') as temporary:
        root = Path(temporary)
        data = prepare(root, os.environ.get('SENKO_RUNTIME_ALPINE_ARCHIVE'))
        (data/'root/value').write_text('legacy-user-data')
        # The legacy archive can contain duplicate host files for one guest inode.
        (data/'root/hard').write_text('legacy-user-data')
        (data/'root/link').symlink_to('value')
        for name in ['null', 'zero', 'full', 'urandom']:
            (data/'dev'/name).write_bytes(b'')
        database, manifest = root/'meta.db', root/'metadata.json'
        entries, identities = [], {}
        for path in [data, *sorted(data.rglob('*'))]:
            metadata = path.lstat()
            guest = '/' + path.relative_to(data).as_posix() if path != data else '/'
            identity = (metadata.st_dev, metadata.st_ino)
            inode = identities.setdefault(identity, len(identities) + 1)
            mode, uid, gid, rdev = metadata.st_mode, 0, 0, 0
            if guest in ['/root/value', '/root/hard']:
                inode, mode, uid, gid = 100000, 0o100751, 123, 456
            if guest in ['/dev/null', '/dev/zero', '/dev/full', '/dev/urandom']:
                mode = 0o20666
                rdev = {'null':0x103, 'zero':0x105, 'full':0x107, 'urandom':0x109}[path.name]
            if stat.S_ISLNK(metadata.st_mode):
                target = os.readlink(path)
                path.unlink()
                path.write_text(target)
            entries.append(dict(path=guest, inode=inode, mode=mode, uid=uid, gid=gid, rdev=rdev))
        with sqlite3.connect(database) as db:
            db.executescript('PRAGMA user_version=3; CREATE TABLE stats(inode INTEGER PRIMARY KEY, stat BLOB); CREATE TABLE paths(path BLOB PRIMARY KEY, inode INTEGER);')
            for entry in entries:
                db.execute('INSERT OR IGNORE INTO stats VALUES(?,?)', (entry['inode'], struct.pack('<IIII', *(entry[k] for k in ['mode','uid','gid','rdev']))))
                db.execute('INSERT INTO paths VALUES(?,?)', (b'' if entry['path'] == '/' else entry['path'].encode(), entry['inode']))
        database_hash = hashlib.sha256(database.read_bytes()).hexdigest()
        exporter = None
        if sys.platform == 'darwin':
            repository = Path(__file__).resolve().parents[5]
            main = output/'main.swift'
            main.write_text('import Foundation\ntry RustRuntimeLegacyImport.export(database: URL(fileURLWithPath: CommandLine.arguments[1]), to: URL(fileURLWithPath: CommandLine.arguments[2]))\n')
            exporter = output/'legacy-export'
            subprocess.run(['xcrun','swiftc',str(repository/'src/ios/Terminal/RustRuntimeLegacyImport.swift'),str(main),'-o',str(exporter)],check=True,timeout=60)
            subprocess.run([str(exporter),str(database),str(manifest)],check=True,timeout=30)
            assert json.loads(manifest.read_text()) == {'version':3,'entries':sorted(entries,key=lambda row: row['path']), 'mounts': []}
        else:
            manifest.write_text(json.dumps({'version':3,'entries':entries}))
        assert hashlib.sha256(database.read_bytes()).hexdigest() == database_hash
        android = prepare(root/'android', os.environ.get('SENKO_RUNTIME_ALPINE_ARCHIVE'))
        intermediate = android/'root/.l2s.saved0001'
        final = android/'root/.l2s.saved0001.0002'
        final.write_text('android-user-data')
        final.chmod(0o751)
        intermediate.symlink_to(final)
        (android/'root/one').symlink_to(intermediate)
        (android/'root/two').symlink_to(intermediate)
        (android/'root/.l2s.orphan').write_text('recovery-data')
        def android_config(script, imported=False):
            return json.dumps({'rootfs':str(root/'not-used' if imported else android), 'legacy_android':True,
                               'storage':str(root/'android-store'),'args':['/bin/sh','-c',script]})
        writer_android = "set -e; test \"$(cat /root/one)\" = android-user-data; test \"$(stat -c '%a %h' /root/two)\" = '751 2'; " \
                         "test ! -L /root/one; test ! -e /root/.l2s.saved0001; test ! -e /root/.l2s.saved0001.0002; " \
                         "test \"$(cat /root/.l2s.orphan)\" = recovery-data; printf shared-store'\\n' > /root/one"
        subprocess.run([str(bridge),android_config(writer_android),android_config('cat /root/two',True),android_config('cat /root/two',True)],check=True,timeout=60)
        assert final.read_text() == 'android-user-data' and (android/'root/one').is_symlink()
        # Real iSH bind mounts are host symlinks with directory/file guest metadata.
        outside = root/'outside-mount'
        outside.mkdir()
        (outside/'private').write_text('host-mount-data')
        (data/'mounted').symlink_to(outside)
        (data/'dns-mount').symlink_to(outside/'private')
        exported = json.loads(manifest.read_text())
        exported['mounts'] = ['/mounted', '/dns-mount']
        for path, inode, mode in [('/mounted', 200000, 0o40755), ('/mounted/private', 200001, 0o100644), ('/dns-mount', 200002, 0o100644)]:
            exported['entries'].append(dict(path=path, inode=inode, mode=mode, uid=0, gid=0, rdev=0))
        manifest.write_text(json.dumps(exported))
        store = root/'store'
        writer = "set -e; test -d /mounted; test ! -e /mounted/private; test -f /dns-mount; test ! -s /dns-mount; test \"$(cat /root/link)\" = legacy-user-data; test \"$(stat -c '%a %u %g %h' /root/value)\" = '751 123 456 2'; " \
                 "test \"$(stat -c '%t:%T' /dev/zero)\" = '1:5'; dd if=/dev/zero of=/root/zeros bs=16 count=1 2>/dev/null; " \
                 "test \"$(wc -c < /root/zeros)\" = 16; printf shared-store'\\n' > /root/hard; cat /root/link > /root/shared"
        def config(script, imported=False):
            return json.dumps({'rootfs': str(root/'not-used' if imported else data), 'legacy_metadata':str(root/'not-used.json' if imported else manifest),
                               'storage':str(store),'args':['/bin/sh','-c',script]})
        subprocess.run([str(bridge), config(writer), config('cat /root/shared', True), config('cat /root/link', True)],check=True,timeout=60)
        assert (data/'root/value').read_text() == 'legacy-user-data'
        assert (data/'root/hard').read_text() == 'legacy-user-data'
        assert (data/'root/link').read_text() == 'value'
        assert not (data/'root/shared').exists()
        assert hashlib.sha256(database.read_bytes()).hexdigest() == database_hash
        assert (outside/'private').read_text() == 'host-mount-data'
        assert (data/'mounted').is_symlink()
        if exporter:
            # Invalid schemas and missing stat rows cannot overwrite a valid export.
            saved = manifest.read_bytes()
            with sqlite3.connect(database) as db: db.execute('PRAGMA user_version=99')
            result = subprocess.run([str(exporter),str(database),str(manifest)],capture_output=True,timeout=30)
            assert result.returncode != 0 and manifest.read_bytes() == saved
            with sqlite3.connect(database) as db:
                db.execute('PRAGMA user_version=3')
                db.execute('DELETE FROM stats WHERE inode=100000')
            result = subprocess.run([str(exporter),str(database),str(manifest)],capture_output=True,timeout=30)
            assert result.returncode != 0 and manifest.read_bytes() == saved
        report = {'status':'pass','swift_export':'pass' if exporter else 'not run (requires macOS)',
                  'checks':['legacy-types-and-hardlinks','ownership-and-modes','virtual-devices','shared-session-import-once','durable-reopen','legacy-source-unchanged','android-hardlink-sentinels-and-orphan-preservation']}
        (output/'legacy-report.json').write_text(json.dumps(report,indent=2)+'\n')
        print('PASS legacy filesystem import, shared sessions, restart, and source preservation')


if __name__ == '__main__':
    main()
