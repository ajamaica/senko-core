#!/usr/bin/env python3
"""Differential check of AdvSIMD floating point and integer operations: every result and FPSR."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys

SINGLES = [0, 0x80000000, 0x3f800000, 0xbf800000, 0x3fc00000, 0x40000000, 0x40400000, 0xc0400000,
           0x7f800000, 0xff800000, 0x7fc00001, 0xffc00002, 0x7f800001, 0x7f7fffff, 0x00800000,
           0x007fffff, 0x00000001, 0x00200000, 0x3effffff, 0x4f000000, 0xcf000001, 0x4f800000,
           0x3f000000, 0x501502f9, 0x3f7fffff, 0x3e800000]
DOUBLES = [0, 0x8000000000000000, 0x3ff0000000000000, 0xbff0000000000000, 0x3ff8000000000000,
           0x4000000000000000, 0x4008000000000000, 0x7ff0000000000000, 0xfff0000000000000,
           0x7ff8000000000001, 0xfff0000000000002, 0x7fefffffffffffff, 0x0010000000000000,
           0x000fffffffffffff, 0x0000000000000001, 0x0004000000000000, 0x43e0000000000000,
           0xc3e0000000000001, 0x43f0000000000000, 0x41dfffffffc00000, 0x3fe0000000000000,
           0x3fefffffffffffff]
# Half-precision lanes for FCVTL: zero, one, max, subnormals, infinity and both NaN kinds.
HALVES = [0, 0x8000, 0x3c00, 0x7bff, 0x0001, 0x03ff, 0x7c00, 0x7e01, 0x7c01, 0xfc00, 0x3555]


def records():
    def xorshift(state):
        state ^= (state << 13) & ((1 << 64) - 1)
        state ^= state >> 7
        state ^= (state << 17) & ((1 << 64) - 1)
        return state

    def singles(at):
        return sum(SINGLES[(at + i * 7) % len(SINGLES)] << (32 * i) for i in range(4))

    def doubles(at):
        return sum(DOUBLES[(at + i * 5) % len(DOUBLES)] << (64 * i) for i in range(2))

    values = [singles(i) for i in range(len(SINGLES))] + [doubles(i) for i in range(len(DOUBLES))]
    values.append(sum(h << (16 * i) for i, h in enumerate(HALVES[:8])))
    values.append(sum(h << (16 * i) for i, h in enumerate(HALVES[3:] + HALVES[:0])))
    # Integer lane extremes, and shift counts around each element width in every byte.
    values += [(1 << 128) - 1, int('80' * 16, 16), int('7f' * 16, 16), int('8000' * 8, 16), int('7fff' * 8, 16),
               int('80000000' * 4, 16), int('7fffffff' * 4, 16), int('8000000000000000' * 2, 16), int('01' * 16, 16)]
    counts = [1, 0xff, 7, 0xf9, 8, 0xf8, 15, 0xf1, 16, 0xf0, 31, 0xe1, 32, 0xe0, 63, 0xc1, 64, 0xc0, 0x7f, 0x80, 0]
    for start in range(0, len(counts), 4):
        values.append(int.from_bytes(bytes(counts[(start + i) % len(counts)] for i in range(16)), 'little'))
    state = 0x123456789abcdef
    for _ in range(16):
        state = xorshift(state)
        low = state
        state = xorshift(state)
        values.append(low | (state << 64))
    result = []
    for i, a in enumerate(values):
        b = values[(i * 7 + 3) % len(values)]
        c = values[(i * 11 + 5) % len(values)]
        result.append((a, b, c, (i % 4) << 22))
    return result


def instructions():
    ops = []
    vector = [('2s', 's'), ('4s', 's'), ('2d', 'd')]
    for shape, _ in vector:
        for op in ['fmaxnm', 'fminnm', 'fmla', 'fmls', 'fadd', 'fsub', 'fmulx', 'fcmeq', 'fmax', 'fmin', 'frecps', 'frsqrts',
                   'fmaxnmp', 'fminnmp', 'faddp', 'fabd', 'fmul', 'fcmge', 'fcmgt', 'facge', 'facgt', 'fmaxp', 'fminp', 'fdiv']:
            ops.append(f'{op} v2.{shape}, v0.{shape}, v1.{shape}')
        for op in ['frintn', 'frintm', 'frintp', 'frintz', 'frinta', 'frintx', 'frinti', 'fcvtns', 'fcvtnu', 'fcvtms', 'fcvtmu',
                   'fcvtas', 'fcvtau', 'fcvtps', 'fcvtpu', 'fcvtzs', 'fcvtzu', 'scvtf', 'ucvtf', 'fsqrt', 'frecpe', 'frsqrte']:
            ops.append(f'{op} v2.{shape}, v0.{shape}')
        for op in ['fcmgt', 'fcmeq', 'fcmlt', 'fcmge', 'fcmle']:
            ops.append(f'{op} v2.{shape}, v0.{shape}, #0.0')
        bits = 64 if shape == '2d' else 32
        for op in ['scvtf', 'ucvtf', 'fcvtzs', 'fcvtzu']:
            for fraction in [1, bits]:
                ops.append(f'{op} v2.{shape}, v0.{shape}, #{fraction}')
        lanes = [0, 1] if shape == '2d' else [0, 3]
        for op in ['fmla', 'fmls', 'fmul', 'fmulx']:
            for index in lanes:
                ops.append(f'{op} v2.{shape}, v0.{shape}, v1.{shape[-1]}[{index}]')
    for reg, last in [('s', 3), ('d', 1)]:
        for op in ['fmulx', 'fcmeq', 'frecps', 'frsqrts', 'fcmge', 'fcmgt', 'facge', 'facgt', 'fabd']:
            ops.append(f'{op} {reg}2, {reg}0, {reg}1')
        for op in ['fcvtns', 'fcvtnu', 'fcvtms', 'fcvtmu', 'fcvtas', 'fcvtau', 'fcvtps', 'fcvtpu', 'fcvtzs', 'fcvtzu',
                   'scvtf', 'ucvtf', 'frecpe', 'frsqrte', 'frecpx']:
            ops.append(f'{op} {reg}2, {reg}0')
        for op in ['fcmgt', 'fcmeq', 'fcmlt', 'fcmge', 'fcmle']:
            ops.append(f'{op} {reg}2, {reg}0, #0.0')
        for op in ['fmla', 'fmls', 'fmul', 'fmulx']:
            ops.append(f'{op} {reg}2, {reg}0, v1.{reg}[{last}]')
        pair = '2s' if reg == 's' else '2d'
        for op in ['faddp', 'fmaxp', 'fminp', 'fmaxnmp', 'fminnmp']:
            ops.append(f'{op} {reg}2, v0.{pair}')
        bits = 32 if reg == 's' else 64
        for op in ['fcvtzs', 'fcvtzu', 'scvtf', 'ucvtf']:
            ops.append(f'{op} {reg}2, {reg}0, #{bits // 2 + 1}')
    for op in ['fmaxv', 'fminv', 'fmaxnmv', 'fminnmv']:
        ops.append(f'{op} s2, v0.4s')
    for shape in ['8b', '16b', '4h', '8h', '2s', '4s', '2d']:
        names = ['sshl', 'ushl', 'srshl', 'urshl', 'sqshl', 'uqshl', 'sqrshl', 'uqrshl']
        if shape != '2d':
            names += ['shadd', 'uhadd', 'srhadd', 'urhadd', 'shsub', 'uhsub', 'smax', 'umax', 'smin', 'umin',
                      'sabd', 'uabd', 'saba', 'uaba', 'mla', 'mls', 'mul']
        if shape in ('8b', '16b'):
            names.append('pmul')
        if shape in ('4h', '8h', '2s', '4s'):
            names += ['sqdmulh', 'sqrdmulh']
        ops += [f'{op} v2.{shape}, v0.{shape}, v1.{shape}' for op in names]
    ops += [f'{op} d2, d0, d1' for op in ['sshl', 'ushl', 'srshl', 'urshl']]
    ops += [f'{op} {reg}2, {reg}0, {reg}1' for op in ['sqshl', 'uqshl', 'sqrshl', 'uqrshl'] for reg in 'bhsd']
    ops += [f'{op} {reg}2, {reg}0, {reg}1' for op in ['sqdmulh', 'sqrdmulh'] for reg in 'hs']
    for small, large, half in [('8b', '8h', 'b'), ('4h', '4s', 'h'), ('2s', '2d', 's')]:
        two = {'8b': '16b', '4h': '8h', '2s': '4s'}[small]
        names = ['sabal', 'uabal', 'sabdl', 'uabdl', 'smlal', 'umlal', 'smlsl', 'umlsl', 'smull', 'umull']
        if half != 'b':
            names += ['sqdmlal', 'sqdmlsl', 'sqdmull']
        ops += [f'{op} v2.{large}, v0.{small}, v1.{small}' for op in names]
        ops += [f'{op}2 v2.{large}, v0.{two}, v1.{two}' for op in names]
        for op in ['addhn', 'raddhn', 'subhn', 'rsubhn']:
            ops += [f'{op} v2.{small}, v0.{large}, v1.{large}', f'{op}2 v2.{two}, v0.{large}, v1.{large}']
        bits = {'b': 8, 'h': 16, 's': 32}[half]
        for shift in [1, bits]:
            for op in ['shrn', 'rshrn', 'sqshrn', 'uqshrn', 'sqrshrn', 'uqrshrn', 'sqshrun', 'sqrshrun']:
                ops += [f'{op} v2.{small}, v0.{large}, #{shift}', f'{op}2 v2.{two}, v0.{large}, #{shift}']
    ops += ['pmull v2.8h, v0.8b, v1.8b', 'pmull2 v2.8h, v0.16b, v1.16b']
    for shape, bits in [('8b', 8), ('16b', 8), ('4h', 16), ('8h', 16), ('2s', 32), ('4s', 32), ('2d', 64)]:
        for op in ['srshr', 'urshr', 'srsra', 'ursra']:
            ops += [f'{op} v2.{shape}, v0.{shape}, #{shift}' for shift in [1, bits]]
        for op in ['sqshl', 'uqshl', 'sqshlu']:
            ops += [f'{op} v2.{shape}, v0.{shape}, #{shift}' for shift in [0, bits - 1]]
    for shape, index in [('4h', 'h[7]'), ('8h', 'h[3]'), ('2s', 's[3]'), ('4s', 's[0]')]:
        ops += [f'{op} v2.{shape}, v0.{shape}, v1.{index}' for op in ['mul', 'mla', 'mls', 'sqdmulh', 'sqrdmulh']]
    for small, large, index in [('4h', '4s', 'h[5]'), ('2s', '2d', 's[1]')]:
        two = {'4h': '8h', '2s': '4s'}[small]
        for op in ['smlal', 'umlal', 'smlsl', 'umlsl', 'smull', 'umull', 'sqdmlal', 'sqdmlsl', 'sqdmull']:
            ops += [f'{op} v2.{large}, v0.{small}, v1.{index}', f'{op}2 v2.{large}, v0.{two}, v1.{index}']
    for shape in ['8b', '16b', '4h', '8h', '2s', '4s', '2d']:
        ops += [f'{op} v2.{shape}, v0.{shape}' for op in ['suqadd', 'usqadd']]
        if shape != '2d':
            wide = {'8b': '4h', '16b': '8h', '4h': '2s', '8h': '4s', '2s': '1d', '4s': '2d'}[shape]
            ops += [f'{op} v2.{wide}, v0.{shape}' for op in ['saddlp', 'uaddlp', 'sadalp', 'uadalp']]
    for shape, reg in [('8b', 'h'), ('16b', 'h'), ('4h', 's'), ('8h', 's'), ('4s', 'd')]:
        ops += [f'{op} {reg}2, v0.{shape}' for op in ['saddlv', 'uaddlv']]
    ops += [f'{op} d2, d0, d1' for op in ['cmgt', 'cmhi', 'cmge', 'cmhs', 'cmtst', 'cmeq']]
    ops += ['suqadd b2, b0', 'usqadd d2, d0', 'fnmul s2, s0, s1', 'fnmul d2, d0, d1']
    # General-register results are copied into d2 to be recorded.
    ops += [f'{op}\nfmov d2, x2' for op in ['smov w2, v0.b[13]', 'smov x2, v1.h[7]', 'smov x2, v0.s[3]',
                                           'fcvtzs w2, s0, #7', 'fcvtzu x2, d0, #33', 'fcvtzs x2, s0, #64', 'fcvtzu w2, d0, #1']]
    ops += ['sqdmlal s2, h0, h1', 'sqdmull d2, s0, s1', 'sqdmulh s2, s0, v1.s[2]', 'sqshrn h2, s0, #3', 'uqrshrn b2, h0, #1',
            'sqshlu d2, d0, #5', 'srshr d2, d0, #64', 'ursra d2, d0, #3']
    ops += ['fcvtl v2.4s, v0.4h', 'fcvtl2 v2.4s, v0.8h', 'fcvtl v2.2d, v0.2s', 'fcvtl2 v2.2d, v0.4s',
            'fcvtn v2.4h, v0.4s', 'fcvtn2 v2.8h, v0.4s', 'fcvtn v2.2s, v0.2d', 'fcvtn2 v2.4s, v0.2d']
    return ops


def main():
    runner, output = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()
    output.mkdir(parents=True, exist_ok=True)
    cases = records()
    data = b''.join(a.to_bytes(16, 'little') + b.to_bytes(16, 'little') + c.to_bytes(16, 'little') + struct.pack('<QQ', fpcr, 0)
                    for a, b, c, fpcr in cases)
    (output / 'simd-input.bin').write_bytes(data)
    ops = instructions()
    body = '\n'.join(f'ldp q0, q1, [x19]\nldr q2, [x19, #32]\nmsr fpcr, x22\nmsr fpsr, xzr\n{op}\nmrs x3, fpsr\nstr q2, [x20], #16\nstp x3, xzr, [x20], #16'
                     for op in ops)
    source = f'''.global _start
.text
_start:
adr x19, inputs
adr x20, output
adr x21, inputs_end
1:
ldr x22, [x19, #48]
{body}
add x19, x19, #64
cmp x19, x21
b.lo 1b
msr fpcr, xzr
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
.incbin "simd-input.bin"
inputs_end:
.bss
.balign 16
output: .skip {len(cases) * len(ops) * 32}
'''
    asm, obj, elf = [output / ('simd.' + ext) for ext in ['S', 'o', 'elf']]
    asm.write_text(source)
    subprocess.run([os.environ.get('SENKO_RUNTIME_CLANG', 'clang'), '--target=aarch64-linux-gnu', '-c', str(asm), '-I', str(output), '-o', str(obj)], check=True)
    subprocess.run([os.environ.get('SENKO_RUNTIME_LD', 'ld.lld'), '-m', 'aarch64elf', '-static', '--build-id=none', '-e', '_start', '-o', str(elf), str(obj)], check=True)
    guest = subprocess.run([str(runner), '--instructions', '100000000', '--output-mib', '8', str(elf)], capture_output=True, timeout=60)
    assert guest.returncode == 0 and not guest.stderr, (guest.returncode, guest.stderr)
    assert len(guest.stdout) == len(cases) * len(ops) * 32
    qemu = os.environ.get('SENKO_RUNTIME_QEMU') or shutil.which('qemu-aarch64')
    reference = json.loads(os.environ['SENKO_RUNTIME_REFERENCE_JSON']) if 'SENKO_RUNTIME_REFERENCE_JSON' in os.environ else ([qemu] if qemu else [])
    if reference:
        native = subprocess.run([*reference, str(elf)], capture_output=True, timeout=60)
        assert native.returncode == 0 and not native.stderr, (native.returncode, native.stderr)
        (output / 'simd-native.bin').write_bytes(native.stdout)
        (output / 'simd-rust.bin').write_bytes(guest.stdout)
        mismatches = []
        for at in range(0, len(guest.stdout), 32):
            if guest.stdout[at:at + 32] != native.stdout[at:at + 32]:
                case, op = divmod(at // 32, len(ops))
                mismatches.append((ops[op], case, [hex(v) for v in cases[case]], 'rust', guest.stdout[at:at + 24].hex(), 'native', native.stdout[at:at + 24].hex()))
        for mismatch in mismatches[:40]:
            print('Mismatch', *mismatch)
        assert not mismatches, f'{len(mismatches)} SIMD reference mismatches'
    digest = hashlib.sha256(guest.stdout).hexdigest()
    expected_path = Path(__file__).parent / 'fixtures/simd.sha256'
    if expected_path.exists():
        assert digest == expected_path.read_text().strip(), digest
    elif reference:
        expected_path.write_text(digest + '\n')
    else:
        raise AssertionError('no golden digest and no reference runner')
    report = {'status': 'pass', 'observations': len(cases) * len(ops), 'operations': ops,
              'input_sha256': hashlib.sha256(data).hexdigest(), 'output_sha256': digest, 'reference': reference or 'not run'}
    (output / 'simd-report.json').write_text(json.dumps(report, indent=2) + '\n')
    print(f'PASS {len(cases) * len(ops)} SIMD result/FPSR comparisons; reference: {reference or "golden digest only"}')


if __name__ == '__main__':
    main()
