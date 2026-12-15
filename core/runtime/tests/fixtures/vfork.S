.global _start
.text
_start:
    mov x0, #0x4111
    mov x1, #0
    mov x8, #220
    svc #0
    cbz x0, child_exit
    tbnz x0, #63, fail
    mov x19, x0
    adr x20, shared
    ldr x1, [x20]
    cmp x1, #1
    b.ne fail
    bl wait_zero
    mov x0, #0x4111
    mov x1, #0
    mov x8, #220
    svc #0
    cbz x0, child_exec
    tbnz x0, #63, fail
    mov x19, x0
    ldr x1, [x20]
    cmp x1, #2
    b.ne fail
    mov x0, x19
    adr x1, status
    mov x2, #0
    mov x3, #0
    mov x8, #260
    svc #0
    cmp x0, x19
    b.ne fail
    adr x1, status
    ldr w1, [x1]
    cmp w1, #0x700
    b.ne fail
    mov x0, #1
    adr x1, message
    mov x2, #13
    mov x8, #64
    svc #0
    mov x0, #0
    mov x8, #93
    svc #0
child_exit:
    // Failed exec must leave the parent suspended and keep the shared space.
    adr x0, missing
    mov x1, #0
    mov x2, #0
    mov x8, #221
    svc #0
    cmn x0, #2
    b.ne fail
    adr x0, shared
    mov x1, #1
    str x1, [x0]
    mov x0, #0
    mov x8, #93
    svc #0
child_exec:
    adr x0, shared
    mov x1, #2
    str x1, [x0]
    adr x0, shell
    adr x1, arguments
    mov x2, #0
    mov x8, #221
    svc #0
    b fail
wait_zero:
    mov x0, x19
    adr x1, status
    mov x2, #0
    mov x3, #0
    mov x8, #260
    svc #0
    cmp x0, x19
    b.ne fail
    adr x1, status
    ldr w1, [x1]
    cbnz w1, fail
    ret
fail:
    mov x0, #99
    mov x8, #93
    svc #0
.data
.balign 8
shared: .quad 0
status: .quad 0
arguments: .quad shell, flag, script, 0
shell: .asciz "/bin/sh"
flag: .asciz "-c"
script: .asciz "printf vfork-child; exit 7"
missing: .asciz "/senko-vfork-missing-program"
message: .ascii "vfork-parent\n"
