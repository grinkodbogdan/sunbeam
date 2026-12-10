# RV32, machine mode, no firmware (Sunbeam-M micro profile).
.equ REGBYTES, 4
.equ FRAME_SLOTS, 36      # 34 used, padded to keep sp 16-byte aligned
.equ BOOT_STACK, 8192
.macro LDX rd, n, base
    lw \rd, \n*REGBYTES(\base)
.endm
.macro STX rs, n, base
    sw \rs, \n*REGBYTES(\base)
.endm
.macro CSRR_EPC rd
    csrr \rd, mepc
.endm
.macro CSRW_EPC rs
    csrw mepc, \rs
.endm
.macro CSRR_STATUS rd
    csrr \rd, mstatus
.endm
.macro CSRW_STATUS rs
    csrw mstatus, \rs
.endm
.macro CSRW_TVEC rs
    csrw mtvec, \rs
.endm
.macro XRET
    mret
.endm
.macro ENTRY_PROLOGUE
    rdtime t2
    bnez a0, .Lpark
.endm
