#!/usr/bin/env python3
"""Compare scalar FP results, NZCV and FPSR against a native ARM64 golden digest."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys


def cases():
    edges = [0, 1, 0x8000000000000000, 0x8000000000000001, 0x0010000000000000,
             0x000fffffffffffff, 0x3ff0000000000000, 0x3ff0000000000001,
             0x3fefffffffffffff, 0x7ff0000000000000, 0xfff0000000000000,
             0x7ff0000000000001, 0x7ff8000000000001, 0xfff8000000000002,
             0x7fefffffffffffff, 0x80000000, 0x7f800000, 0x7fc00001,
             0x7f800001, 0x7f7fffff, 0x800000, 0x7fffff, 0x3f800001]
    pairs = [(a, b) for a in edges for b in edges]
    # Stable xorshift inputs, independent of Python's random implementation.
    state = 0x123456789abcdef
    for _ in range(256):
        pair = []
        for _ in range(2):
            state ^= (state << 13) & ((1 << 64) - 1)
            state ^= state >> 7
            state ^= (state << 17) & ((1 << 64) - 1)
            pair.append(state)
        pairs.append(tuple(pair))
    # Exercise each pair under one mode; the edge pair grid spans all modes.
    return [(a, b, ((i % 4) << 22) | (((i // 4) % 4) << 24)) for i, (a, b) in enumerate(pairs)]


def main():
    runner, output = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()
    output.mkdir(parents=True, exist_ok=True)
    fixture = Path(__file__).parent / 'fixtures'
    operations = (fixture / 'float.S').read_text().count('stp x3, x4')
    data = b''.join(struct.pack('<QQQ', *case) for case in cases())
    (output / 'float-input.bin').write_bytes(data)
    obj, elf = output / 'float.o', output / 'float.elf'
    subprocess.run([os.environ.get('SENKO_RUNTIME_CLANG', 'clang'), '--target=aarch64-linux-gnu', '-c', str(fixture / 'float.S'), '-I', str(output), '-o', str(obj)], check=True)
    subprocess.run([os.environ.get('SENKO_RUNTIME_LD', 'ld.lld'), '-m', 'aarch64elf', '-static', '--build-id=none', '-e', '_start', '-o', str(elf), str(obj)], check=True)
    result = subprocess.run([str(runner), "--instructions", "2000000", "--output-mib", "2", str(elf)], capture_output=True, timeout=20)
    assert result.returncode == 0 and result.stderr == b'', (result.returncode, result.stderr)
    assert len(result.stdout) == len(cases()) * operations * 16
    digest = hashlib.sha256(result.stdout).hexdigest()
    qemu = os.environ.get('SENKO_RUNTIME_QEMU') or shutil.which('qemu-aarch64')
    reference = json.loads(os.environ['SENKO_RUNTIME_REFERENCE_JSON']) if 'SENKO_RUNTIME_REFERENCE_JSON' in os.environ else ([qemu] if qemu else [])
    if reference:
        native = subprocess.run([*reference, str(elf)], capture_output=True, timeout=20)
        assert native.returncode == 0 and native.stderr == b'', (native.returncode, native.stderr)
        (output / 'float-native.bin').write_bytes(native.stdout)
        (output / 'float-rust.bin').write_bytes(result.stdout)
        if result.stdout != native.stdout:
            for at in range(0, min(len(result.stdout), len(native.stdout)), 16):
                if result.stdout[at:at+16] != native.stdout[at:at+16]:
                    print('Mismatch case', at // (operations*16), cases()[at // (operations*16)], 'operation', (at % (operations*16)) // 16,
                          'rust', result.stdout[at:at+16].hex(), 'native', native.stdout[at:at+16].hex())
            raise AssertionError('floating-point reference mismatch')
    expected = (fixture / 'float.sha256').read_text().strip()
    assert digest == expected, (digest, expected)
    report = {'cases': len(cases()), 'operations_per_case': operations, 'input_sha256': hashlib.sha256(data).hexdigest(),
              'output_sha256': digest, 'reference': reference or 'not run', 'status': 'pass'}
    (output / 'float-report.json').write_text(json.dumps(report, indent=2) + '\n')
    print(f"PASS {len(cases()) * operations} FP result/flag comparisons; reference: {reference or 'golden digest only'}")


if __name__ == '__main__':
    main()
