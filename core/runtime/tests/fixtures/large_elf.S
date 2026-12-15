// A program far larger than its memory budget: it must be demand paged. Its data
// segment is private file memory, so MADV_DONTNEED reverts pages to the file.
.set SIZE, 200 << 20
.set MADV_DONTNEED, 4

.data
.balign 4096
start_of_data:
    .byte 0x11
.balign 4096
dirtied:
    .byte 0x33
.balign 4096
    .space SIZE
.balign 4096
end_of_data:
    .byte 0x22

.section .rodata
message:
    .ascii "large ok\n"

.text
.globl _start
_start:
    // Both ends of the file read back, however far apart.
    adrp x19, start_of_data
    ldrb w0, [x19]
    cmp w0, #0x11
    mov x20, #1
    b.ne fail
    adrp x21, end_of_data
    ldrb w0, [x21]
    cmp w0, #0x22
    mov x20, #2
    b.ne fail
    // Discarding a clean page refills it from the file, not with zeros.
    mov x0, x21
    mov x1, #4096
    mov x2, #MADV_DONTNEED
    mov x8, #233
    svc #0
    mov x20, #3
    cbnz x0, fail
    ldrb w0, [x21]
    cmp w0, #0x22
    mov x20, #4
    b.ne fail
    // So does discarding a written one.
    adrp x22, dirtied
    mov w0, #0x44
    strb w0, [x22]
    ldrb w0, [x22]
    cmp w0, #0x44
    mov x20, #5
    b.ne fail
    mov x0, x22
    mov x1, #4096
    mov x2, #MADV_DONTNEED
    mov x8, #233
    svc #0
    mov x20, #6
    cbnz x0, fail
    ldrb w0, [x22]
    cmp w0, #0x33
    mov x20, #7
    b.ne fail

    mov x0, #1
    adrp x1, message
    add x1, x1, :lo12:message
    mov x2, #9
    mov x8, #64
    svc #0
    mov x20, #0
fail:
    mov x0, x20
    mov x8, #93
    svc #0
