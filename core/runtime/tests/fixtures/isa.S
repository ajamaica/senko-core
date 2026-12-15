// Integer, memory, TLS, SIMD and exclusive access differential fixture.
// Expected bytes in isa.hex were produced by native ARM64 Linux.
.global _start
.text
.macro record reg
    str \reg, [x20], #8
.endm
_start:
    adr x20, output
    ldr x1, source_a
    ldr x2, source_b
    mov x3, #13
    and x0, x1, #0xff00ff00ff00ff00
    record x0
    orr w0, w1, #0xff00ff
    record x0
    eor x0, x1, x2, ror #17
    record x0
    bic x0, x1, x2, lsr #4
    record x0
    ubfx x0, x1, #7, #31
    record x0
    sbfx x0, x1, #40, #16
    record x0
    mov x0, x1
    bfi x0, x2, #9, #27
    record x0
    extr x0, x1, x2, #23
    record x0
    add x0, x1, w2, sxtw #3
    record x0
    sub w0, w1, w2, uxth #2
    record x0
    lsl x0, x1, x3
    record x0
    lsr w0, w1, w3
    record x0
    asr x0, x1, x3
    record x0
    ror w0, w1, w3
    record x0
    udiv x0, x1, x2
    record x0
    sdiv x0, x1, x2
    record x0
    sdiv w0, w1, w2
    record x0
    udiv x0, x1, xzr
    record x0
    madd x0, x1, x2, x3
    record x0
    msub w0, w1, w2, w3
    record x0
    smaddl x0, w1, w2, x3
    record x0
    umaddl x0, w1, w2, x3
    record x0
    smulh x0, x1, x2
    record x0
    umulh x0, x1, x2
    record x0
    rbit x0, x1
    record x0
    rev16 x0, x1
    record x0
    rev32 x0, x1
    record x0
    rev x0, x1
    record x0
    clz x0, x1
    record x0
    clz w0, wzr
    record x0
    cmp x1, x2
    csel x0, x1, x2, hi
    record x0
    csinc x0, x1, x2, ls
    record x0
    csinv x0, x1, x2, eq
    record x0
    csneg x0, x1, x2, ne
    record x0
    ccmp x1, x2, #4, eq
    cset x0, eq
    record x0
    ccmp x1, #1, #0, eq
    cset x0, hi
    record x0
    cmn x1, x2
    cset x0, cs
    record x0
    cset x0, vs
    record x0
    mov x4, sp
    stp x1, x2, [sp, #-16]!
    ldp x0, x5, [sp], #16
    record x0
    record x5
    sub x0, sp, x4
    record x0
    str x1, [sp, #-16]!
    ldrsb x0, [sp, #7]
    record x0
    ldrsh w0, [sp, #6]
    record x0
    ldrsw x0, [sp], #16
    record x0
    msr tpidr_el0, x2
    mrs x0, tpidr_el0
    record x0
    dup v0.16b, w1
    str q0, [x20], #16
    movi v1.4s, #0x81, lsl #16
    str q1, [x20], #16
    mvni v2.8h, #0xaa, lsl #8
    str q2, [x20], #16
    umov x0, v2.d[1]
    record x0
    adr x4, source_a
    ld1 {v30.16b, v31.16b}, [x4]
    st1 {v30.16b, v31.16b}, [x20], #32
    adr x4, atomic_word
1:  ldaxr w5, [x4]
    stlxr w0, w1, [x4]
    cbnz w0, 1b
    record x5
    record x0
    ldar w0, [x4]
    record x0
    stlr w2, [x4]
2:  ldxr w5, [x4]
    stxr w0, w1, [x4]
    cbnz w0, 2b
    record x5
    record x0
    mov x0, #1
    adr x1, output
    sub x2, x20, x1
    mov x8, #64
    svc #0
    mov x0, #0
    mov x8, #93
    svc #0
.balign 16
source_a: .quad 0xfedcba9876543210
source_b: .quad 0x81234567f0e1d2c3
          .quad 0x0123456789abcdef, 0xff00ff00ff00ff00
.data
.balign 16
atomic_word: .word 0x12345678
.bss
.balign 16
output: .skip 4096
