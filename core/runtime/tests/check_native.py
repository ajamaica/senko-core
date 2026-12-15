#!/usr/bin/env python3
"""Real Alpine shell + C ABI host handlers, with bounded streaming and cancellation."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from prepare_alpine import prepare


def main():
    bridge, output = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='senko-native-') as temporary:
        root = prepare(Path(temporary),os.environ.get('SENKO_RUNTIME_ALPINE_ARCHIVE'))
        commands = [{'path':f'/usr/local/bin/native-{name}','handler':name} for name in ['copy','spam','exit','wait','files','stage']]
        (root/'mnt').mkdir(exist_ok=True)
        host = Path(temporary)/'host-files'; host.mkdir()
        (host/'value').write_text('old\n'); (host/'obsolete').write_text('removed')
        staging = Path(temporary)/'staging'; staging.mkdir()
        cases = [
            ('staged-files',"printf old > /tmp/from-guest; exec 3< /tmp/from-guest; native-stage; cat /tmp/native-output; cat <&3",'staged\nupdated\n','',0,'normal'),
            ('host-files',"exec 3< /mnt/value; native-files; cat /mnt/value; cat /mnt/created; cat <&3; test ! -e /mnt/obsolete",'new\ncreated\nold\n','',0,'normal'),
            ('pipeline',"printf 'hello native\\n' | native-copy | tr a-z A-Z",'HELLO NATIVE\n','',0,'normal'),
            ('binary-stream',"head -c 200000 /bin/busybox | native-copy > /tmp/copied; wc -c < /tmp/copied",'200000\n','',0,'normal'),
            ('backpressure',"native-spam | wc -c",'200000\n','',0,'backpressure'),
            ('stderr-exit',"native-exit 2>/tmp/native-error; code=$?; test $code = 23 || exit 99; cat /tmp/native-error",'native-error\n','',0,'normal'),
            ('root-exit',"exec native-exit",'','native-error\n',23,'normal'),
            ('cancel',"native-wait",'','',0,'cancel'),
        ]
        for name, script, stdout, stderr, code, mode in cases:
            config=json.dumps({'rootfs':str(root),'args':['/bin/sh','-c',script],
                               'env':['PATH=/usr/local/bin:/usr/bin:/bin'],'native_commands':commands,'instructions':100000000,'native_directory':str(staging),
                               'mounts':[{'source':str(host),'target':'/mnt','read_only':False}]})
            result=subprocess.run([str(bridge),config,stdout,stderr,str(code),mode],capture_output=True,timeout=60,env={**os.environ,"SENKO_NATIVE_FILES":str(host)})
            (output/f'{name}.stdout').write_bytes(result.stdout);(output/f'{name}.stderr').write_bytes(result.stderr)
            assert result.returncode==0,(name,result.returncode,result.stdout,result.stderr)
            assert not list(staging.iterdir()), 'Native staging leaked after close'
            print(f'PASS native {name}',flush=True)
        (output/'native-report.json').write_text(json.dumps({'status':'pass','checks':[case[0] for case in cases]},indent=2)+'\n')


if __name__=='__main__':
    main()
