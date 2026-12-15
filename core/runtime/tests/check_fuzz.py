#!/usr/bin/env python3
"""Differential fuzzing of instruction words against a reference runner.

SENKO_RUNTIME_FUZZ_KIND=data (default) draws from the integer, immediate and SIMD/FP
data-processing groups; =memory draws loads and stores, with half the registers and SP pointing
into a 4 KiB arena that is reset before each word and compared after it. Each word runs from a
fixed register, flag and vector state. SIGILL and SIGSEGV handlers skip a word and mark x27, so a
word matches the reference exactly, faults on both sides, or is reported as unsupported or
leniently decoded. Registers 28 (the harness base) and 30 are never encoded.
"""
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys

STATES = 8
SKIPPED = 0x5ca1ab1e
FAULTED = 0x5e9f0175
MISALIGNED = 0xb05a119e
ARENA = 4096


def xorshift(state):
    state ^= (state << 13) & ((1 << 64) - 1)
    state ^= state >> 7
    state ^= (state << 17) & ((1 << 64) - 1)
    return state


def words(count, seed, memory):
    state, result = seed, []
    while len(result) < count:
        state = xorshift(state)
        word = state & 0xffffffff
        group = (word >> 25) & 15
        # Loads and stores (x1x0); data processing: immediate (100x), register (x101), SIMD and FP (x111).
        if memory != (group & 5 == 4) or not memory and not (group in (8, 9) or group & 7 == 5 or group & 7 == 7):
            continue
        fields = [word & 31, (word >> 5) & 31, (word >> 10) & 31, (word >> 16) & 31]
        if 28 in fields or 30 in fields:
            continue
        result.append(word)
    return result


def states(memory):
    edges = [0, 1, (1 << 64) - 1, 1 << 63, (1 << 63) - 1, 0x80000000, 0x7fffffff, 0xffffffff, 2, 63, 64, 32]
    result, state = [], 0x0123456789abcdef
    for index in range(STATES):
        regs = []
        for reg in range(31):
            state = xorshift(state)
            if memory:
                # Arena offsets (the arena address is added at run time) or small signed indices.
                # -1 is avoided: qemu's cleared exclusive monitor uses it as its address sentinel.
                small = state % 128 - 64
                regs.append(ARENA // 4 + state % (ARENA // 2) & ~(7 if index % 2 else 0) if reg < 16 or reg == 29
                            else (small if small != -1 else -2) & ((1 << 64) - 1))
            else:
                regs.append(edges[(index * 5 + reg) % len(edges)] if (reg + index) % 3 == 0 else state)
        vectors = []
        for reg in range(32):
            state = xorshift(state)
            low = state
            state = xorshift(state)
            vectors.append(low | (state << 64))
        result.append((regs, vectors, (index % 16) << 28))
    return result


def address(reg, symbol):
    return f'adrp {reg}, {symbol}\nadd {reg}, {reg}, :lo12:{symbol}'


def main():
    runner, output = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()
    count = int(os.environ.get('SENKO_RUNTIME_FUZZ_WORDS', '6000'))
    memory = os.environ.get('SENKO_RUNTIME_FUZZ_KIND', 'data') == 'memory'
    seed = int(os.environ.get('SENKO_RUNTIME_FUZZ_SEED', '0x9e3779b97f4a7c15'), 0)
    output.mkdir(parents=True, exist_ok=True)
    tests = words(count, seed, memory)
    blocks = b''
    for regs, vectors, nzcv in states(memory):
        blocks += struct.pack('<31Q', *regs) + struct.pack('<Q', nzcv) + b''.join(v.to_bytes(16, 'little') for v in vectors)
    (output / 'fuzz-states.bin').write_bytes(blocks)
    (output / 'fuzz-pattern.bin').write_bytes(hashlib.shake_256(b'senko arena').digest(ARENA))
    state_size = 32 * 8 + 32 * 16
    # Per test: load a state, set SP to a fixed scratch address, run the word, dump everything.
    load = [f'ldp q{i}, q{i + 1}, [x28, #{256 + i * 16}]' for i in range(0, 32, 2)] + \
           ['ldr x10, [x28, #248]', 'msr nzcv, x10', 'msr fpsr, xzr', address('x10', 'stack_top'), 'mov sp, x10'] + \
           [f'ldp x{i}, x{i + 1}, [x28, #{i * 8}]' for i in range(0, 28, 2)] + ['ldr x29, [x28, #232]']
    if memory:
        reset = [address('x9', 'pattern'), address('x10', 'arena'), f'mov x11, #{ARENA // 32}',
                 '1:', 'ldp q0, q1, [x9], #32', 'stp q0, q1, [x10], #32', 'subs x11, x11, #1', 'b.ne 1b', 'clrex']
        load = reset + load + [address('x28', 'arena'), f'add sp, x28, #{ARENA // 2}'] + \
            [f'add x{i}, x{i}, x28' for i in list(range(16)) + [29]]
    dump = [address('x28', 'scratch')] + [f'stp x{i}, x{i + 1}, [x28, #{i * 8}]' for i in range(0, 28, 2)] + \
           ['str x29, [x28, #232]', 'mov x0, sp', 'str x0, [x28, #240]', 'mrs x0, nzcv', 'str x0, [x28, #248]',
            'mrs x0, fpsr', 'str x0, [x28, #224]'] + [f'stp q{i}, q{i + 1}, [x28, #{256 + i * 16}]' for i in range(0, 32, 2)] + \
           ['mov x0, #1', 'mov x1, x28', f'mov x2, #{state_size}', 'mov x8, #64', 'svc #0']
    if memory:
        dump += ['mov x0, #1', address('x1', 'arena'), f'mov x2, #{ARENA}', 'mov x8, #64', 'svc #0']
    record = state_size + (ARENA if memory else 0)
    def build(tests):
        body = []
        for index, word in enumerate(tests):
            body.append(address('x28', f'states + {(index % STATES) * state_size}'))
            body += load
            body.append(f'.inst {word:#010x}')
            body += dump
        source = f'''.global _start
.text
_start:
// Handlers run on an alternate stack: SP may point into the arena. The stack is mapped at run time,
// beyond the reach of PC-relative literal loads, whose results would differ with frame layout.
mov x0, #0
mov x1, #65536
mov x2, #3
mov x3, #0x22
mov x4, #-1
mov x5, #0
mov x8, #222
svc #0
{address('x1', 'altstack')}
str x0, [x1]
mov x0, x1
mov x8, #132
mov x1, #0
svc #0
{address('x1', 'action')}
mov x0, #4
mov x2, #0
mov x3, #8
mov x8, #134
svc #0
{address('x1', 'fault')}
mov x0, #11
mov x2, #0
mov x3, #8
mov x8, #134
svc #0
{address('x1', 'misaligned')}
mov x0, #7
mov x2, #0
mov x3, #8
mov x8, #134
svc #0
{chr(10).join(body)}
mov x0, #0
mov x8, #93
svc #0
skip:
// SIGILL: step over the word and mark x27 in the saved context.
ldr x9, [x2, #440]
add x9, x9, #4
str x9, [x2, #440]
mov x9, #{SKIPPED & 0xffff}
movk x9, #{SKIPPED >> 16}, lsl #16
str x9, [x2, #400]
ret
segv:
ldr x9, [x2, #440]
add x9, x9, #4
str x9, [x2, #440]
mov x9, #{FAULTED & 0xffff}
movk x9, #{FAULTED >> 16}, lsl #16
str x9, [x2, #400]
ret
bus:
ldr x9, [x2, #440]
add x9, x9, #4
str x9, [x2, #440]
mov x9, #{MISALIGNED & 0xffff}
movk x9, #{MISALIGNED >> 16}, lsl #16
str x9, [x2, #400]
ret
restore:
mov x8, #139
svc #0
.data
.balign 16
action: .quad skip, 0x0c000004, restore, 0
fault: .quad segv, 0x0c000004, restore, 0
misaligned: .quad bus, 0x0c000004, restore, 0
altstack: .quad 0, 0, 65536
states:
.incbin "fuzz-states.bin"
.balign 16
pattern:
.incbin "fuzz-pattern.bin"
.bss
.balign 16
scratch: .skip {state_size}
.balign 4096
arena: .skip {ARENA}
.balign 16
.skip 4096
stack_top: .skip 4096
'''
        asm, obj, elf = [output / ('fuzz.' + ext) for ext in ['S', 'o', 'elf']]
        asm.write_text(source)
        subprocess.run([os.environ.get('SENKO_RUNTIME_CLANG', 'clang'), '--target=aarch64-linux-gnu', '-c', str(asm), '-I', str(output), '-o', str(obj)], check=True)
        subprocess.run([os.environ.get('SENKO_RUNTIME_LD', 'ld.lld'), '-m', 'aarch64elf', '-static', '--build-id=none', '-e', '_start', '-o', str(elf), str(obj)], check=True)
        return elf

    qemu = os.environ.get('SENKO_RUNTIME_QEMU') or shutil.which('qemu-aarch64')
    reference = json.loads(os.environ['SENKO_RUNTIME_REFERENCE_JSON']) if 'SENKO_RUNTIME_REFERENCE_JSON' in os.environ else ([qemu] if qemu else [])
    crashed, native = [], None
    elf = build(tests)
    while reference:
        native = subprocess.run([*reference, str(elf)], capture_output=True, timeout=600)
        if native.returncode >= 0 or len(crashed) >= 64:
            break
        # A word that crashes the reference itself is excluded and reported.
        crashed.append(tests.pop(len(native.stdout) // record))
        elf = build(tests)
    # Rootfs mode provides signal delivery for the SIGILL handler.
    root = output / 'fuzz-root'
    root.mkdir(exist_ok=True)
    shutil.copyfile(elf, root / 'fuzz')
    (root / 'fuzz').chmod(0o755)
    guest = subprocess.run([str(runner), '--instructions', '1000000000', '--output-mib', '64', '--rootfs', str(root), '/fuzz'],
                           capture_output=True, timeout=600)
    assert guest.returncode == 0 and not guest.stderr, (guest.returncode, guest.stderr[-2000:])
    assert len(guest.stdout) == len(tests) * record, len(guest.stdout)
    unsupported, lenient, alignment, strict, wrong = [], [], [], [], []
    if reference:
        assert native.returncode == 0 and not native.stderr, (native.returncode, native.stderr[-2000:])
        for index, word in enumerate(tests):
            ours = guest.stdout[index * record:(index + 1) * record]
            theirs = native.stdout[index * record:(index + 1) * record]
            if ours == theirs:
                continue
            marker = lambda dump: struct.unpack_from('<Q', dump, 27 * 8)[0]
            if marker(ours) == marker(theirs) and marker(ours) in (FAULTED, MISALIGNED):
                continue  # Registers a faulting multi-register load wrote are UNKNOWN.
            if marker(theirs) == MISALIGNED:
                alignment.append(word)
                continue
            if marker(ours) == MISALIGNED:
                # Exclusive and acquire/release accesses must be aligned on hardware; qemu may not check.
                strict.append(word)
                continue
            skipped = lambda dump: marker(dump) == SKIPPED
            if skipped(ours) and not skipped(theirs):
                unsupported.append(word)
                continue
            if skipped(theirs) and not skipped(ours):
                lenient.append(word)
                continue
            # The dump: x0-x27, FPSR in x28's slot, x29, SP, NZCV, then q0-q31.
            names = [f'x{i}' for i in range(28)] + ['fpsr', 'x29', 'sp', 'nzcv'] + [f'q{i}' for i in range(32)]
            sizes = [8] * 32 + [16] * 32
            diffs, at = [], 0
            for name, size in zip(names, sizes):
                if ours[at:at + size] != theirs[at:at + size]:
                    diffs.append(f'{name}: {ours[at:at + size][::-1].hex()} != {theirs[at:at + size][::-1].hex()}')
                at += size
            for offset in range(state_size, record, 8):
                if ours[offset:offset + 8] != theirs[offset:offset + 8]:
                    diffs.append(f'arena+{offset - state_size:#x}: {ours[offset:offset + 8][::-1].hex()} != {theirs[offset:offset + 8][::-1].hex()}')
            wrong.append((word, index % STATES, diffs))
        report = output / 'fuzz-report.json'
        report.write_text(json.dumps({'words': len(tests), 'seed': seed, 'wrong': [[f'{w:#010x}', s, d] for w, s, d in wrong],
                                      'unsupported': [f'{w:#010x}' for w in unsupported],
                                      'lenient': [f'{w:#010x}' for w in lenient],
                                      'alignment': [f'{w:#010x}' for w in alignment],
                                      'alignment_here': [f'{w:#010x}' for w in strict],
                                      'reference_crashed': [f'{w:#010x}' for w in crashed]}, indent=1) + '\n')
        for word, state, diffs in wrong[:40]:
            print(f'WRONG {word:#010x} state {state}: ' + '; '.join(diffs[:4]))
        print(f'{len(tests)} words: {len(wrong)} wrong, {len(unsupported)} unsupported here but executed by the reference, '
              f'{len(lenient)} executed here but undefined in the reference, {len(alignment)} alignment faults only in the reference, {len(strict)} only here, '
              f'{len(crashed)} excluded for crashing the reference')
        assert not wrong, f'{len(wrong)} instruction words differ from the reference'
    else:
        print(f'SKIP fuzz comparison: no reference runner; {len(tests)} words executed')
    print('PASS', hashlib.sha256(guest.stdout).hexdigest())


if __name__ == '__main__':
    main()
