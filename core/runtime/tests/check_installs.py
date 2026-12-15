#!/usr/bin/env python3
"""Real offline pip/npm installs, lifecycle scripts, and imports after runtime restart.

check_packages.py supplies the verified pinned package rootfs. A standalone run
accepts a trusted extracted rootfs for debugging. No guest network is enabled.
"""
import base64
import csv
import hashlib
import io
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import zipfile


def fixtures(root):
    directory = root / 'tmp/senko-install-fixtures'
    directory.mkdir(parents=True, exist_ok=True)
    files = {
        'senko_probe/__init__.py': b'def value(): return "persisted-python"\n',
        'senko_probe-1.0.dist-info/METADATA': b'Metadata-Version: 2.1\nName: senko-probe\nVersion: 1.0\n',
        'senko_probe-1.0.dist-info/WHEEL': b'Wheel-Version: 1.0\nGenerator: senko-tests\nRoot-Is-Purelib: true\nTag: py3-none-any\n',
    }
    record = io.StringIO()
    writer = csv.writer(record, lineterminator='\n')
    for name, data in files.items():
        digest = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b'=').decode()
        writer.writerow([name, 'sha256=' + digest, len(data)])
    writer.writerow(['senko_probe-1.0.dist-info/RECORD', '', ''])
    files['senko_probe-1.0.dist-info/RECORD'] = record.getvalue().encode()
    wheel = directory / 'senko_probe-1.0-py3-none-any.whl'
    with zipfile.ZipFile(wheel, 'w', compression=zipfile.ZIP_DEFLATED) as archive:
        for name, data in files.items():
            info = zipfile.ZipInfo(name, date_time=(2026,1,1,0,0,0))
            info.compress_type = zipfile.ZIP_DEFLATED
            archive.writestr(info, data)
    package = {
        'name':'senko-probe', 'version':'1.0.0', 'main':'index.js',
        'scripts':{'postinstall': '''node -e "require('fs').writeFileSync('installed.txt','persisted-node')"'''},
    }
    # Uncompressed tar avoids gzip timestamp differences in fixture digests.
    tar_path = directory / 'senko-probe-1.0.0.tar'
    with tarfile.open(tar_path, 'w') as archive:
        for name, data in {
            'package/package.json': json.dumps(package, sort_keys=True).encode(),
            'package/index.js': b"module.exports = require('fs').readFileSync(__dirname + '/installed.txt', 'utf8');\n",
        }.items():
            info = tarfile.TarInfo(name)
            info.size, info.mode = len(data), 0o644
            archive.addfile(info, io.BytesIO(data))
    return {path.name: hashlib.sha256(path.read_bytes()).hexdigest() for path in [wheel, tar_path]}


def check(runner, root, output):
    runner, root, output = (Path(p).resolve() for p in [runner, root, output])
    output.mkdir(parents=True, exist_ok=True)
    digest = hashlib.sha256(runner.read_bytes()).hexdigest()
    report = {'runner_sha256':digest, 'fixtures':fixtures(root), 'checks':[], 'status':'running'}
    storage = Path(tempfile.mkdtemp(prefix='install-store-', dir=output))
    prefix = [str(runner), '--storage', str(storage),
              '--env', 'PIP_ROOT_USER_ACTION=ignore', '--env', 'PIP_DISABLE_PIP_VERSION_CHECK=1',
              '--env', 'PYTHONPATH=/root/python-probe', '--memory-mib', '512', '--rootfs-mib', '256',
              '--instructions', '30000000000', '--rootfs', str(root)]
    cases = [
        ('pip-install', ['/usr/bin/python3','-m','pip','install','--no-index','--no-compile','--target','/root/python-probe',
                         '/tmp/senko-install-fixtures/senko_probe-1.0-py3-none-any.whl'], 'Successfully installed senko-probe-1.0'),
        ('python-reopen', ['/usr/bin/python3','-c','import senko_probe; print(senko_probe.value())'], 'persisted-python\n'),
        ('icu-collation', ['/usr/bin/node','-e','console.log(new Intl.Collator("en").compare("a","b"))'], '-1\n'),
        ('npm-install-lifecycle', ['/usr/bin/npm','install','--offline','--no-audit','--no-fund','--prefix','/root/npm-probe',
                                   '/tmp/senko-install-fixtures/senko-probe-1.0.0.tar'], 'added 1 package'),
        ('node-reopen', ['/usr/bin/node','-e','console.log(require("/root/npm-probe/node_modules/senko-probe"))'], 'persisted-node\n'),
    ]
    try:
        for name, args, expected in cases:
            started = time.monotonic()
            result = subprocess.run([*prefix,*args], capture_output=True, timeout=1200)
            (output/f'{name}.stdout').write_bytes(result.stdout)
            (output/f'{name}.stderr').write_bytes(result.stderr)
            ok = result.returncode == 0 and expected.encode() in result.stdout
            if name.endswith('reopen') or name == 'icu-collation':
                ok = ok and result.stdout == expected.encode()
            row = {'id':name,'exit':result.returncode,'seconds':time.monotonic()-started,'status':'pass' if ok else 'fail'}
            report['checks'].append(row)
            report['status'] = 'running' if ok else 'fail'
            (output/'installs-report.json').write_text(json.dumps(report,indent=2)+'\n')
            print(f'{row["status"].upper()} {name} ({row["seconds"]:.1f}s)',flush=True)
            assert ok, (name,result.returncode,result.stdout[-4096:],result.stderr[-4096:])
        assert hashlib.sha256(runner.read_bytes()).hexdigest() == digest, 'Runner changed during install suite'
        report['status'] = 'pass'
        (output/'installs-report.json').write_text(json.dumps(report,indent=2)+'\n')
        shutil.rmtree(storage)
    except BaseException:
        report['status'] = 'fail'
        report['debug_store'] = str(storage)
        (output/'installs-report.json').write_text(json.dumps(report,indent=2)+'\n')
        raise

if __name__ == '__main__':
    check(*sys.argv[1:4])
