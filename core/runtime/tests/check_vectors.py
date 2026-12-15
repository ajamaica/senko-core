#!/usr/bin/env python3
"""Differential check of integer SIMD paths used by Alpine Python and Node."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys


def instructions():
    result = []
    for shape, bits in [('8b', 8), ('16b', 8), ('4h', 16), ('8h', 16), ('2s', 32), ('4s', 32), ('2d', 64)]:
        for op in ['neg','abs']:
            result.append(f'{op} v2.{shape}, v0.{shape}')
        for op in ['cmeq','cmgt','cmge','cmlt','cmle']:
            result.append(f'{op} v2.{shape}, v0.{shape}, #0')
        for op in ['add', 'sub', 'cmeq', 'cmtst', 'cmgt', 'cmge', 'cmhi', 'cmhs', 'sshl', 'ushl', 'uzp1', 'uzp2', 'trn1', 'trn2', 'zip1', 'zip2']:
            result.append(f'{op} v2.{shape}, v0.{shape}, v1.{shape}')
        for op in ['sshr', 'ushr', 'ssra', 'usra']:
            for shift in [1, bits]:
                result.append(f'{op} v2.{shape}, v0.{shape}, #{shift}')
        for shift in [0, bits - 1]:
            result.append(f'shl v2.{shape}, v0.{shape}, #{shift}')
            result.append(f'sli v2.{shape}, v0.{shape}, #{shift}')
        for shift in [1,bits]:
            result.append(f'sri v2.{shape}, v0.{shape}, #{shift}')
    for small, large, bits in [('8b', '8h', 8), ('4h', '4s', 16), ('2s', '2d', 32)]:
        for op in ['sshll', 'ushll']:
            for shift in [0, bits - 1]:
                result.append(f'{op} v2.{large}, v0.{small}, #{shift}')
        result.append(f'xtn v2.{small}, v0.{large}')
        for shift in [1,bits]:
            result.append(f'shrn v2.{small}, v0.{large}, #{shift}')
            result.append(f'shrn2 v2.{int(small[:-1])*2}{small[-1]}, v0.{large}, #{shift}')
    for size, lanes in [('b', 16), ('h', 8), ('s', 4), ('d', 2)]:
        for dst, src in [(0, lanes - 1), (lanes - 1, 0)]:
            result.append(f'ins v2.{size}[{dst}], v0.{size}[{src}]')
        result.append(f'ins v2.{size}[{lanes - 1}], {"x" if size == "d" else "w"}0')
    for op in ['tbl', 'tbx']:
        for shape in ['8b', '16b']:
            result.append(f'{op} v2.{shape}, {{v0.16b, v1.16b}}, v2.{shape}')
    result += ['sli d2, d0, #0', 'sli d2, d0, #63', 'sri d2, d0, #1', 'sri d2, d0, #64', 'sli d2, d2, #8', 'addp d2, v0.2d', 'addp d2, v2.2d', 'ushr d2, d0, #8', 'ushr d2, d0, #64', 'sshr d2, d0, #64', 'shl d2, d0, #63',
               'add v2.2d, v2.2d, v0.2d', 'tbl v2.16b, {v1.16b, v2.16b}, v0.16b']
    for shape, bits in [('8b',8),('16b',8),('4h',16),('8h',16),('2s',32),('4s',32),('2d',64)]:
        result.append(f'addp v2.{shape}, v0.{shape}, v1.{shape}')
        if bits<64:
            for op in ['smaxp','sminp','umaxp','uminp']:
                result.append(f'{op} v2.{shape}, v0.{shape}, v1.{shape}')
            if shape!='2s':
                for op in ['addv','smaxv','sminv','umaxv','uminv']:
                    result.append(f'{op} {dict(b="b",h="h",s="s")[shape[-1]]}2, v0.{shape}')
            for group in [16,32,64]:
                if bits<group:
                    result.append(f'rev{group} v2.{shape}, v0.{shape}')
        result.append(f'dup v2.{shape}, v0.{shape[-1]}[0]')
    for shape in ['8b','16b']:
        result.append(f'cnt v2.{shape}, v0.{shape}')
        result.append(f'not v2.{shape}, v0.{shape}')
        for offset in [0,7]:
            result.append(f'ext v2.{shape}, v0.{shape}, v1.{shape}, #{offset}')
    for small,large,bits in [('8b','8h',8),('4h','4s',16),('2s','2d',32)]:
        for op in ['saddl','uaddl','ssubl','usubl']:
            result.append(f'{op} v2.{large}, v0.{small}, v1.{small}')
        for op in ['saddw','uaddw','ssubw','usubw']:
            result.append(f'{op} v2.{large}, v0.{large}, v1.{small}')
    for shape in ['16b','8h','4s','2d']:
        result.append(f'adr x1, inputs\nld1r {{v2.{shape}}},[x1]')
        result.append(f'adr x1, inputs\nld3 {{v0.{shape},v1.{shape},v2.{shape}}},[x1],#48')
        result.append(f'adr x1, inputs\nld4 {{v31.{shape},v0.{shape},v1.{shape},v2.{shape}}},[x1],#64')
    # Modified immediates overlap the shift/insert encoding class when immh=0.
    for shape, shifts in [('2s',[0,8,16,24]),('4s',[0,8,16,24]),('4h',[0,8]),('8h',[0,8])]:
        for op in ['movi','mvni','orr','bic']:
            for shift in shifts:
                for immediate in [0,1,8,0x55,0xff]:
                    result.append(f'{op} v2.{shape}, #{immediate}, lsl #{shift}')
    for shape in ['8b','16b']:
        for immediate in [0,1,8,0x55,0xff]:
            result.append(f'movi v2.{shape}, #{immediate}')
    for shape in ['2s','4s']:
        for op in ['movi','mvni']:
            for shift in [8,16]:
                for immediate in [0,1,8,0x55,0xff]:
                    result.append(f'{op} v2.{shape}, #{immediate}, msl #{shift}')
    return result


def main():
    runner, output = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()
    output.mkdir(parents=True, exist_ok=True)
    values = [0, (1 << 128) - 1, 0x807f403f201f100f0807040302010000,
              0x00112233445566778899aabbccddeeff]
    state = 0x123456789abcdef
    for _ in range(12):
        state ^= (state << 13) & ((1 << 128) - 1)
        state ^= state >> 7
        state ^= (state << 17) & ((1 << 128) - 1)
        values.append(state)
    pairs = list(zip(values, values[1:] + values[:1]))
    data = b''.join(a.to_bytes(16, 'little') + b.to_bytes(16, 'little') for a, b in pairs)
    (output / 'vector-input.bin').write_bytes(data)
    ops = instructions()
    body = '\n'.join(f'ldp q0, q1, [x19, #-32]\nmov v2.16b, v1.16b\n{op}\nstr q2, [x20], #16' for op in ops)
    source = f'''.global _start
.text
_start:
adr x19, inputs
adr x20, output
adr x21, inputs_end
paciasp
autiasp
dmb ishld
dsb sy
bti c
1:
ldp q0, q1, [x19], #32
fmov x0, d0
{body}
cmp x19, x21
b.lo 1b
mov x0, #1
adr x1, output
sub x2, x20, x1
mov x8, #64
svc #0
mov x0, #0
mov x8, #93
svc #0
.balign 16
inputs:
.incbin "vector-input.bin"
inputs_end:
.bss
.balign 16
output: .skip {len(pairs) * len(ops) * 16}
'''
    asm, obj, elf = [output / ('vectors.' + ext) for ext in ['S', 'o', 'elf']]
    asm.write_text(source)
    subprocess.run([os.environ.get('SENKO_RUNTIME_CLANG', 'clang'), '--target=aarch64-linux-gnu', '-c', str(asm), '-I', str(output), '-o', str(obj)], check=True)
    subprocess.run([os.environ.get('SENKO_RUNTIME_LD', 'ld.lld'), '-m', 'aarch64elf', '-static', '--build-id=none', '-e', '_start', '-o', str(elf), str(obj)], check=True)
    guest = subprocess.run([str(runner), str(elf)], capture_output=True, timeout=20)
    assert guest.returncode == 0 and not guest.stderr, (guest.returncode, guest.stderr)
    assert len(guest.stdout) == len(pairs) * len(ops) * 16
    qemu = os.environ.get('SENKO_RUNTIME_QEMU') or shutil.which('qemu-aarch64')
    reference = json.loads(os.environ['SENKO_RUNTIME_REFERENCE_JSON']) if 'SENKO_RUNTIME_REFERENCE_JSON' in os.environ else ([qemu] if qemu else [])
    if reference:
        native = subprocess.run([*reference, str(elf)], capture_output=True, timeout=20)
        assert native.returncode == 0 and not native.stderr, (native.returncode, native.stderr)
        (output / 'vectors-native.bin').write_bytes(native.stdout)
        (output / 'vectors-rust.bin').write_bytes(guest.stdout)
        for at in range(0, len(guest.stdout), 16):
            assert guest.stdout[at:at+16] == native.stdout[at:at+16], (at // (16 * len(ops)), ops[(at // 16) % len(ops)], guest.stdout[at:at+16].hex(), native.stdout[at:at+16].hex())
    digest = hashlib.sha256(guest.stdout).hexdigest()
    assert digest == (Path(__file__).parent / 'fixtures/vectors.sha256').read_text().strip(), digest
    report = {'status': 'pass', 'observations': len(pairs) * len(ops), 'operations': ops, 'input_sha256': hashlib.sha256(data).hexdigest(), 'output_sha256': digest, 'reference': reference or 'not run'}
    (output / 'vectors-report.json').write_text(json.dumps(report, indent=2) + '\n')
    print(f'PASS {len(pairs) * len(ops)} SIMD comparisons')


if __name__ == '__main__':
    main()
