#!/usr/bin/env python3
"""Saturating SIMD/scalar results and sticky FPSR.QC, including every byte pair."""
import hashlib
import json
import os
from pathlib import Path
import random
import subprocess
import sys


def main():
    runner, output = map(lambda p: Path(p).resolve(), sys.argv[1:3])
    output.mkdir(parents=True, exist_ok=True)
    operations = []
    for shape, bits, total in [('8b',8,64),('16b',8,128),('4h',16,64),('8h',16,128),('2s',32,64),('4s',32,128),('2d',64,128),
                               ('b',8,8),('h',16,16),('s',32,32),('d',64,64)]:
        for op in ['sqadd','uqadd','sqsub','uqsub']:
            scalar = len(shape) == 1
            reg = lambda n: f'{shape}{n}' if scalar else f'v{n}.{shape}'
            operations.append((f'{op} {reg(2)}, {reg(0)}, {reg(1)}',op,bits,total,2))
    for rd in [0,1]:
        for op in ['sqadd','uqadd','sqsub','uqsub']:
            operations.append((f'{op} v{rd}.16b, v0.16b, v1.16b',op,8,128,rd))
    pairs = [(int.from_bytes(bytes(range(a,a+16)),'little'), int.from_bytes(bytes([b])*16,'little'))
             for a in range(0,256,16) for b in range(256)]
    edges = [0, (1<<128)-1, (1<<127), (1<<127)-1, int.from_bytes(bytes([0x80])*16,'little'), int.from_bytes(bytes([0x7f])*16,'little')]
    pairs.extend((a,b) for a in edges for b in edges)
    rng = random.Random(0x5e4b0)
    pairs.extend((rng.getrandbits(128), rng.getrandbits(128)) for _ in range(64))
    data, expected = bytearray(), bytearray()
    for i,(a,b) in enumerate(pairs):
        seed = 1 | ((i & 1) << 27) # Existing IOC and QC must not be cleared.
        data += a.to_bytes(16,'little') + b.to_bytes(16,'little') + seed.to_bytes(8,'little') + bytes(8)
        for _,op,bits,total,_ in operations:
            unsigned = op.startswith('u')
            low, high = (0,(1<<bits)-1) if unsigned else (-(1<<(bits-1)),(1<<(bits-1))-1)
            value, status = 0, seed
            for shift in range(0,total,bits):
                x,y = (a>>shift)&((1<<bits)-1), (b>>shift)&((1<<bits)-1)
                if not unsigned:
                    x -= (1<<bits) if x & (1<<(bits-1)) else 0
                    y -= (1<<bits) if y & (1<<(bits-1)) else 0
                exact = x-y if op.endswith('sub') else x+y
                clipped = min(high,max(low,exact))
                if exact != clipped: status |= 1<<27
                value |= (clipped & ((1<<bits)-1)) << shift
            expected += value.to_bytes(16,'little') + status.to_bytes(8,'little')
    (output/'saturation-input.bin').write_bytes(data)
    body = '\n'.join(f'ldp q0,q1,[x19]\nmovi v2.16b,#255\nmsr fpsr,x9\n{ins}\nstr q{rd},[x20],#16\nmrs x0,fpsr\nstr x0,[x20],#8' for ins,_,_,_,rd in operations)
    source = f'''.global _start
.text
_start:
adr x19,inputs
adr x20,output
adr x21,inputs_end
1:
ldr x9,[x19,#32]
{body}
add x19,x19,#48
cmp x19,x21
b.lo 1b
mov x0,#1
adr x1,output
sub x2,x20,x1
mov x8,#64
svc #0
mov x0,#0
mov x8,#93
svc #0
.balign 16
inputs:
.incbin "saturation-input.bin"
inputs_end:
.bss
.balign 16
output: .skip {len(expected)}
'''
    asm,obj,elf = [output/f'saturation.{ext}' for ext in ['S','o','elf']]
    asm.write_text(source)
    subprocess.run([os.environ.get('SENKO_RUNTIME_CLANG','clang'),'--target=aarch64-linux-gnu','-c',str(asm),'-I',str(output),'-o',str(obj)],check=True)
    subprocess.run([os.environ.get('SENKO_RUNTIME_LD','ld.lld'),'-m','aarch64elf','-static','--build-id=none','-e','_start','-o',str(elf),str(obj)],check=True)
    guest = subprocess.run([str(runner),'--instructions','10000000','--output-mib','8',str(elf)],capture_output=True,timeout=90)
    assert guest.returncode == 0 and not guest.stderr, (guest.returncode,guest.stderr)
    reference = json.loads(os.environ.get('SENKO_RUNTIME_REFERENCE_JSON','[]'))
    results = [('rust',guest.stdout)]
    if reference:
        native = subprocess.run([*reference,str(elf)],capture_output=True,timeout=30)
        assert native.returncode == 0 and not native.stderr, (native.returncode,native.stderr)
        results.append(('native',native.stdout))
    for name,observed in results:
        assert len(observed)==len(expected),(name,len(observed),len(expected))
        for at in range(0,len(expected),24):
            assert observed[at:at+24]==expected[at:at+24], (name,at//(24*len(operations)),operations[(at//24)%len(operations)][0],observed[at:at+24].hex(),expected[at:at+24].hex())
    report = {'status':'pass','observations':len(expected)//24,'operations':[op[0] for op in operations],
              'input_sha256':hashlib.sha256(data).hexdigest(),'output_sha256':hashlib.sha256(expected).hexdigest(),
              'reference':reference or 'integer oracle only','runner_sha256':hashlib.sha256(runner.read_bytes()).hexdigest()}
    (output/'saturation-report.json').write_text(json.dumps(report,indent=2)+'\n')
    print(f'PASS {len(expected)//24} saturating arithmetic result/FPSR checks')

if __name__=='__main__':
    main()
