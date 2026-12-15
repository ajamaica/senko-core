.global _start
.text
_start:
    mov x8, #9000
    svc #0
    cmn x0, #38                 // ENOSYS
    b.ne fail
    mov x8, #64
    mov x0, #99
    mov x2, #0
    svc #0
    cmn x0, #9                  // EBADF
    b.ne fail
    mov x0, #1
    mov x1, #0
    mov x2, #1
    svc #0
    cmn x0, #14                 // EFAULT
    b.ne fail
    mov x0, #0
    b exit
fail:
    mov x0, #1
exit:
    mov x8, #93
    svc #0
