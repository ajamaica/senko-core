// SA_SIGINFO, writable ucontext, FPSIMD restoration and rt_sigreturn.
.global _start
.text
_start:
    mov x0, #10
    adr x1, action
    mov x2, #0
    mov x3, #8
    mov x8, #134
    svc #0
    cbnz x0, fail
    mov x8, #172
    svc #0
    mov x1, #10
    mov x19, #7
    mov x3, #0x55
    dup v3.16b, w3
    mov x3, #0xc00000
    msr fpcr, x3
    mov x3, #16
    msr fpsr, x3
    mov x8, #129
    svc #0
    cbnz x0, fail
    cmp x19, #42
    b.ne fail
    mrs x3, fpcr
    mov x4, #0xc00000
    cmp x3, x4
    b.ne fail
    mrs x3, fpsr
    cmp x3, #16
    b.ne fail
    umov w3, v3.b[15]
    cmp w3, #0x55
    b.ne fail
    mov x0, #1
    adr x1, message
    mov x2, #10
    mov x8, #64
    svc #0
    mov x0, #0
    b exit
fail:
    mov x0, #1
exit:
    mov x8, #93
    svc #0
handler:
    cmp x0, #10
    b.ne fail
    ldr w3, [x1]
    cmp w3, #10
    b.ne fail
    mov x3, #42
    str x3, [x2, #336] // uc_mcontext.regs[19]
    msr fpcr, xzr
    msr fpsr, xzr
    movi v3.16b, #0
    ret
restore:
    mov x8, #139
    svc #0
message: .ascii "signal ok\n"
.data
.balign 8
action: .quad handler, 0x04000004, restore, 0
