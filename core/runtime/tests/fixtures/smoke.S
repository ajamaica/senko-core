// LLVM assembles this as a real Linux AArch64 executable, with no libc.
.global _start
.text
_start:
    ldr x9, [sp]                 // Linux argc and argv
    cmp x9, #1
    b.ne fail
    ldr x10, [sp, #8]
    ldrb w9, [x10]
    cbz w9, fail                // argv[0] varies by launcher but must be nonempty
    sub sp, sp, #16
    mov x9, #123
    str x9, [sp]
    ldr x10, [sp]
    cmp x10, x9
    b.ne fail
    add sp, sp, #16

    mov x9, #10
    mov x10, #0
sum:
    add x10, x10, x9
    subs x9, x9, #1
    b.ne sum
    cmp x10, #55
    b.ne fail
    cbnz x9, fail
    cbz x10, fail

    movn x9, #0
    mov w9, #7                 // W writes must clear the upper 32 bits
    cmp x9, #7
    b.ne fail
    movz x9, #1
    movk x9, #0x1234, lsl #16
    ldr x10, constant
    cmp x9, x10
    b.ne fail
    mov w9, #-1
    adds w9, w9, #1
    b.ne fail
    b.cc fail
    mov w9, #0x7fffffff
    adds w9, w9, #1
    b.vc fail
    b.pl fail
    add x10, xzr, x9, lsr #31
    cmp x10, #1
    b.ne fail

    adrp x10, slot
    add x10, x10, :lo12:slot
    ldr x9, [x10]              // BSS must be zero-filled
    cbnz x9, fail
    mov x9, #65
    str x9, [x10]
    ldrb w11, [x10]
    cmp x11, #65
    b.ne fail

    mov x0, #1
    adr x1, message
    mov x2, #19
    mov x8, #64
    svc #0
    cmp x0, #19
    b.ne fail
    mov x0, #2
    adr x1, diagnostic
    mov x2, #7
    svc #0
    bl result
    mov x8, #94
    svc #0
fail:
    mov x0, #1
    mov x8, #93
    svc #0
result:
    nop
    mov x0, #42
    ret
.balign 8
constant: .quad 0x12340001
.section .rodata
message: .ascii "senko rust runtime\n"
diagnostic: .ascii "stderr\n"
.bss
.balign 8
slot: .skip 8
