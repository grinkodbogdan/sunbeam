# RV64, supervisor mode under OpenSBI (Sunbeam full profile).
.equ REGBYTES, 8
.equ FRAME_SLOTS, 34
.equ BOOT_STACK, 16384
.macro LDX rd, n, base
    ld \rd, \n*REGBYTES(\base)
.endm
.macro STX rs, n, base
    sd \rs, \n*REGBYTES(\base)
.endm
.macro CSRR_EPC rd
    csrr \rd, sepc
.endm
.macro CSRW_EPC rs
    csrw sepc, \rs
.endm
.macro CSRR_STATUS rd
    csrr \rd, sstatus
.endm
.macro CSRW_STATUS rs
    csrw sstatus, \rs
.endm
.macro CSRW_TVEC rs
    csrw stvec, \rs
.endm
.macro XRET
    sret
.endm
.macro ENTRY_PROLOGUE
    rdtime t2
    bnez a0, .Lpark
.endm
