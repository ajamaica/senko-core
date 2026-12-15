.global _start
.text
_start:
    adr x1, _start
    str x0, [x1]
