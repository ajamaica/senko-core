#!/usr/bin/env python3
"""C ABI mount isolation, read-only enforcement, host writes, and reopen."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from prepare_alpine import prepare


def main():
    runner, bridge, output = (Path(p).resolve() for p in sys.argv[1:4])
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='senko-mount-') as temporary:
        root = Path(temporary)
        source = prepare(root, os.environ.get('SENKO_RUNTIME_ALPINE_ARCHIVE'))
        a, b, store = root/'a', root/'b', root/'store'
        a.mkdir(); b.mkdir()
        (b/'value').write_text('private-store\n')
        target = '/root/workspace'
        def config(script, folder, readonly=True):
            return json.dumps({'rootfs':str(source),'storage':str(store),'args':['/bin/sh','-c',script],
                               'create_mount_targets':True,'mounts':[{'source':str(folder),'target':target,'read_only':readonly}]})
        writer = "set -e; cd /root/workspace; mkdir sub; printf shared-store'\\n' > value; ln value hard; ln -s ../value sub/link; " \
                 "printf remove > temp; mv temp renamed; rm renamed; chmod 751 value; touch -t 200001010101.01 value; " \
                 "printf base-shared > /root/shared; sync"
        verify = "set -e; cd /root/workspace; test \"$(cat /root/shared)\" = base-shared; " \
                 "test \"$(stat -c '%a %h %Y' hard)\" = '751 2 946688461'; test \"$(readlink sub/link)\" = ../value; "
        denies = ['echo bad > value','mkdir bad','chmod 777 value','chown 123 value','touch value','mv value moved','rm hard','ln value other']
        readonly = verify + ''.join(f'if ( {command} ) 2>/dev/null; then exit 90; fi; ' for command in denies) + 'cat sub/link'
        isolated = "set -e; test \"$(cat /root/shared)\" = base-shared; test ! -e /root/workspace/hard; cat /root/workspace/value"
        ran = subprocess.run([str(bridge),config(writer,a,False),config(readonly,a),config(verify+'cat sub/link',a),config(isolated,b)],
                             check=True,timeout=60,capture_output=True,text=True)
        told = dict(line.split(' ',1) for line in ran.stdout.splitlines() if line.split(' ',1)[0] in ('CHANGES','AGAIN','ELSEWHERE'))
        here = os.path.realpath(a)
        changes = [(c['path'],os.path.relpath(c['host'],here),c['deleted'],c['file']) for c in json.loads(told['CHANGES'])]
        assert changes == [(f'{target}/{name}',name,False,file)
                           for name,file in (('hard',True),('sub',False),('sub/link',False),('value',True))], changes
        assert json.loads(told['AGAIN']) == [] and json.loads(told['ELSEWHERE']) == [], told
        assert not (source/'root/workspace').exists(), 'preparation must not edit the legacy source'
        assert (a/'value').read_text() == 'shared-store\n'
        assert (a/'hard').stat().st_ino == (a/'value').stat().st_ino
        assert (a/'value').stat().st_mode & 0o777 == 0o751
        assert int((a/'value').stat().st_mtime) == 946688461
        assert os.readlink(a/'sub/link') == '../value'
        assert not (a/'renamed').exists() and not (a/'bad').exists()
        assert (b/'value').read_text() == 'private-store\n'
        result = subprocess.run([str(runner),'--storage',str(store),'--rootfs',str(source),'/bin/sh','-c',
                                 'test ! -e /root/workspace/value && test "$(cat /root/shared)" = base-shared'],capture_output=True,timeout=30)
        assert result.returncode == 0, (result.stdout,result.stderr)
        report = {'status':'pass','checks':['concurrent-session-isolation','shared-base','shared-readonly-view','readonly-mutators',
                                          'host-files-and-links','host-modes-and-times','mounted-reopen','base-store-excludes-mounts',
                                          'mount-changes']}
        (output/'mounts-report.json').write_text(json.dumps(report,indent=2)+'\n')
        print('PASS host mounts, session isolation, read-only enforcement, and reopen')


if __name__ == '__main__':
    main()
