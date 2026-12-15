.global _start
.text
_start:
    adr x19, inputs
    adr x20, output
    adr x21, inputs_end
1:
    ldp x0, x1, [x19], #16
    ldr x2, [x19], #8
    msr fpcr, x2
    fmov d0, x0
    fmov d1, x1
    msr fpsr, xzr
    fmul d2, d0, d1
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fcmp d0, d1
    mrs x3, nzcv
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fcmpe d0, d1
    mrs x3, nzcv
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    scvtf d2, x0, #2
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    ucvtf s2, x0, #17
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    fmov s0, w0
    fmov s1, w1
    msr fpsr, xzr
    fmul s2, s0, s1
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fcmp s0, s1
    mrs x3, nzcv
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    scvtf s2, w0, #3
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    fmov d0, x0
    fmov d1, x1
    msr fpsr, xzr
    fadd d2, d0, d1
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fsub d2, d0, d1
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fdiv d2, d0, d1
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fmadd d2, d0, d1, d0
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    scvtf d2, d0
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    ucvtf d2, d0
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    frintn d2, d0
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    frintp d2, d0
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    frintm d2, d0
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    frintz d2, d0
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    frinta d2, d0
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    frintx d2, d0
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    frinti d2, d0
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    fmov s0, w0
    fmov s1, w1
    msr fpsr, xzr
    fadd s2, s0, s1
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fsub s2, s0, s1
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fdiv s2, s0, s1
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fmadd s2, s0, s1, s0
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    scvtf s2, s0
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    ucvtf s2, s0
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    frintn s2, s0
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    frintp s2, s0
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    frintm s2, s0
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    frintz s2, s0
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    frinta s2, s0
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    frintx s2, s0
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    frinti s2, s0
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    fmov d0, x0
    msr fpsr, xzr
    fcvtns x3, d0
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fcvtnu x3, d0
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fcvtps x3, d0
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fcvtpu x3, d0
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fcvtms x3, d0
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fcvtmu x3, d0
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fcvtzs x3, d0
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fcvtzu x3, d0
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fabs d2, d0
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fneg d2, d0
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fcvt s2, d0
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    fmov s0, w0
    msr fpsr, xzr
    fcvtns w3, s0
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fcvtnu w3, s0
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fcvtps w3, s0
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fcvtpu w3, s0
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fcvtms w3, s0
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fcvtmu w3, s0
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fcvtzs w3, s0
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fcvtzu w3, s0
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fabs s2, s0
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fneg s2, s0
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fcvt d2, s0
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    fmov s0, w0
    fmov s1, w1
    msr fpsr, xzr
    fsqrt s2, s0
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fmsub s2, s0, s1, s0
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fnmadd s2, s0, s1, s0
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fnmsub s2, s0, s1, s0
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    ucvtf s2, s0, #20
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    scvtf s2, s0, #20
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    fmov d0, x0
    fmov d1, x1
    msr fpsr, xzr
    fsqrt d2, d0
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fmsub d2, d0, d1, d0
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fnmadd d2, d0, d1, d0
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fnmsub d2, d0, d1, d0
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    ucvtf d2, d0, #20
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    scvtf d2, d0, #20
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    fmov s0, w0
    fmov s1, w1
    msr fpsr, xzr
    fmin s2, s0, s1
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fmax s2, s0, s1
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fminnm s2, s0, s1
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fmaxnm s2, s0, s1
    fmov w3, s2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    cmp x0, x1
    fccmp s0, s1, #4, eq
    mrs x3, nzcv
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    cmp x0, x1
    fccmpe s0, s1, #4, eq
    mrs x3, nzcv
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    cmp x0, x1
    fccmp s0, s1, #4, ne
    mrs x3, nzcv
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    cmp x0, x1
    fccmpe s0, s1, #4, ne
    mrs x3, nzcv
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    fmov d0, x0
    fmov d1, x1
    msr fpsr, xzr
    fmin d2, d0, d1
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fmax d2, d0, d1
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fminnm d2, d0, d1
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fmaxnm d2, d0, d1
    fmov x3, d2
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    cmp x0, x1
    fccmp d0, d1, #4, eq
    mrs x3, nzcv
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    cmp x0, x1
    fccmpe d0, d1, #4, eq
    mrs x3, nzcv
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    cmp x0, x1
    fccmp d0, d1, #4, ne
    mrs x3, nzcv
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    cmp x0, x1
    fccmpe d0, d1, #4, ne
    mrs x3, nzcv
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    fmov s0, w0
    msr fpsr, xzr
    fcvtas w3, s0
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fcvtau w3, s0
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    fmov d0, x0
    msr fpsr, xzr
    fcvtas x3, d0
    mrs x4, fpsr
    stp x3, x4, [x20], #16
    msr fpsr, xzr
    fcvtau x3, d0
    mrs x4, fpsr
    stp x3, x4, [x20], #16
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
.incbin "float-input.bin"
inputs_end:
.bss
.balign 16
output: .skip 2097152
