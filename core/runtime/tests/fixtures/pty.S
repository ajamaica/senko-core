// A pseudo-terminal pair through raw syscalls: musl's openpty/forkpty/login_tty do
// exactly these steps. Runs unchanged on Linux (and qemu-user) as the reference.
.global _start
.text
_start:
    // master = openat(AT_FDCWD, "/dev/ptmx", O_RDWR|O_NOCTTY)
    mov x0, #-100
    adr x1, ptmx
    mov x2, #0x102
    mov x3, #0
    mov x8, #56
    svc #0
    tbnz x0, #63, fail
    mov x19, x0
    // ioctl(master, TIOCSPTLCK, &zero)
    mov x0, x19
    mov x1, #0x5431
    movk x1, #0x4004, lsl #16
    adr x2, zero
    mov x8, #29
    svc #0
    cbnz x0, fail
    // ioctl(master, TIOCGPTN, &number)
    mov x0, x19
    mov x1, #0x5430
    movk x1, #0x8004, lsl #16
    adr x2, number
    mov x8, #29
    svc #0
    cbnz x0, fail
    // Append the decimal slave number to "/dev/pts/".
    adr x1, number
    ldr w2, [x1]
    adr x3, digits_end
    mov w5, #10
to_digits:
    sub x3, x3, #1
    udiv w4, w2, w5
    msub w6, w4, w5, w2
    add w6, w6, #'0'
    strb w6, [x3]
    mov w2, w4
    cbnz w2, to_digits
    adr x4, path_end
    adr x1, digits_end
copy_digits:
    cmp x3, x1
    b.eq copied
    ldrb w6, [x3], #1
    strb w6, [x4], #1
    b copy_digits
copied:
    strb wzr, [x4]
    // slave = openat(AT_FDCWD, path, O_RDWR|O_NOCTTY)
    mov x0, #-100
    adr x1, path
    mov x2, #0x102
    mov x3, #0
    mov x8, #56
    svc #0
    tbnz x0, #63, fail
    mov x20, x0
    // Slave output reaches the master with ONLCR.
    mov x0, x20
    adr x1, out_text
    mov x2, #4
    mov x8, #64
    svc #0
    cmp x0, #4
    b.ne fail
    mov x0, x19
    adr x1, buffer
    mov x2, #16
    mov x8, #63
    svc #0
    cmp x0, #5
    b.ne fail
    adr x0, buffer
    adr x1, out_expected
    mov x2, #5
    bl compare
    // Master input is one canonical line for the slave, echoed back to the master.
    mov x0, x19
    adr x1, in_text
    mov x2, #3
    mov x8, #64
    svc #0
    cmp x0, #3
    b.ne fail
    mov x0, x20
    adr x1, buffer
    mov x2, #16
    mov x8, #63
    svc #0
    cmp x0, #3
    b.ne fail
    adr x0, buffer
    adr x1, in_text
    mov x2, #3
    bl compare
    mov x0, x19
    adr x1, buffer
    mov x2, #16
    mov x8, #63
    svc #0
    cmp x0, #4
    b.ne fail
    adr x0, buffer
    adr x1, in_expected
    mov x2, #4
    bl compare
    // A child in a new session takes the slave as its controlling terminal.
    mov x0, #17
    mov x1, #0
    mov x2, #0
    mov x3, #0
    mov x4, #0
    mov x8, #220
    svc #0
    tbnz x0, #63, fail
    cbz x0, child
    mov x21, x0
    mov x0, x19
    adr x1, buffer
    mov x2, #16
    mov x8, #63
    svc #0
    cmp x0, #5
    b.ne fail
    adr x0, buffer
    adr x1, tty_expected
    mov x2, #5
    bl compare
    // wait4(child, &status, 0, 0) and the child exited with 0.
    mov x0, x21
    adr x1, status
    mov x2, #0
    mov x3, #0
    mov x8, #260
    svc #0
    cmp x0, x21
    b.ne fail
    adr x1, status
    ldr w1, [x1]
    cbnz w1, fail
    // Closing the last slave hangs up the master: read fails with EIO.
    mov x0, x20
    mov x8, #57
    svc #0
    cbnz x0, fail
    mov x0, x19
    adr x1, buffer
    mov x2, #16
    mov x8, #63
    svc #0
    cmn x0, #5
    b.ne fail
    mov x0, #1
    adr x1, message
    mov x2, #7
    mov x8, #64
    svc #0
    mov x0, #0
    mov x8, #93
    svc #0
child:
    mov x8, #157
    svc #0
    tbnz x0, #63, fail
    mov x0, x20
    mov x1, #0x540e
    mov x2, #0
    mov x8, #29
    svc #0
    cbnz x0, fail
    mov x0, #-100
    adr x1, dev_tty
    mov x2, #2
    mov x3, #0
    mov x8, #56
    svc #0
    tbnz x0, #63, fail
    adr x1, tty_text
    mov x2, #4
    mov x8, #64
    svc #0
    cmp x0, #4
    b.ne fail
    mov x0, #0
    mov x8, #93
    svc #0
// compare(x0 = actual, x1 = expected, x2 = length): falls through on a match.
compare:
    cbz x2, matched
    ldrb w3, [x0], #1
    ldrb w4, [x1], #1
    cmp w3, w4
    b.ne fail
    sub x2, x2, #1
    b compare
matched:
    ret
fail:
    mov x0, #99
    mov x8, #93
    svc #0
.data
.balign 8
zero: .word 0
number: .word 0
status: .quad 0
buffer: .space 16
digits: .space 12
digits_end:
path: .ascii "/dev/pts/"
path_end: .space 12
ptmx: .asciz "/dev/ptmx"
dev_tty: .asciz "/dev/tty"
out_text: .ascii "pty\n"
out_expected: .ascii "pty\r\n"
in_text: .ascii "in\n"
in_expected: .ascii "in\r\n"
tty_text: .ascii "tty\n"
tty_expected: .ascii "tty\r\n"
message: .ascii "pty ok\n"
