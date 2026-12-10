# RV32IMC, machine mode, entered from the ESP-IDF 2nd-stage bootloader
# (Sunbeam-M on ESP32-C3). No time CSR, no device tree, a0/a1 undefined.
.equ REGBYTES, 4
.equ FRAME_SLOTS, 36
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
    csrw mie, zero
    li t2, 0
    li a1, 0
    csrr t0, mhartid
    bnez t0, .Lpark
.endm
.macro ENABLE_MMU
.endm

# User-mode entry/exit (user.s): machine CSRs; UserRegs keeps 8-byte slots
# on every width, RV32 uses the low word.
.equ CSR_XSTATUS, 0x300
.equ CSR_XTVEC, 0x305
.equ CSR_XSCRATCH, 0x340
.equ CSR_XEPC, 0x341
.equ CSR_XCAUSE, 0x342
.equ CSR_XTVAL, 0x343
.equ XSTATUS_IE, 1 << 3             # MIE
.equ XSTATUS_PIE, 1 << 7            # MPIE
.equ XSTATUS_PP, 3 << 11            # MPP (clear = U)
.macro ULD rd, n, base
    lw \rd, \n*8(\base)
.endm
.macro UST rs, n, base
    sw \rs, \n*8(\base)
.endm
