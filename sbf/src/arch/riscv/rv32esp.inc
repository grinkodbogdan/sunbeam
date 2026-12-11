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

# No MMU, no user mode: the trap stack is always the interrupted stack.
.macro MMU_ON
.endm
.macro TRAP_SP_IN
.endm
.macro TRAP_SAVED_SP rd
    addi \rd, sp, FRAME_SLOTS*REGBYTES
.endm
.macro TRAP_SP_OUT rs
.endm
.macro BOOT_ROOT
.endm
