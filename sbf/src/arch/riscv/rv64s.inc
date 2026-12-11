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
# Parks secondary harts here: .Lpark in boot.s lies in the high half,
# out of branch range from the physical entry code.
.macro ENTRY_PROLOGUE
    rdtime t2
    beqz a0, 2f
1:  wfi
    j 1b
2:
.endm

# Sv39 on, then continue in the higher half. Runs at the physical load
# address; a0/a1 (hart id, device tree) are preserved.
.macro ENABLE_MMU
    lla t0, sbf_rv_boot_root
    srli t0, t0, 12
    li t1, 8 << 60                  # MODE = Sv39, ASID 0
    or t0, t0, t1
    sfence.vma
    csrw satp, t0
    sfence.vma
    lla t0, 3f
    ld t0, 0(t0)
    jr t0
    .balign 8
3:  .quad 4f
    .section .text
4:
.endm

# Boot root table (Sv39, level 2): 1 GiB global RWX gigapages mapping
# physical 0-4 GiB twice, at 0 (identity, used only until the jump above;
# init_cpu clears it) and at PHYS_OFFSET 0xFFFF_FFC0_0000_0000 (entries
# 256-259, the direct map the kernel runs in). Entry for GiB i:
# PPN (i << 18) << 10 | D A G X W R V.
.section .boot.data, "aw"
.balign 4096
.global sbf_rv_boot_root
sbf_rv_boot_root:
    .quad 0x000000EF, 0x100000EF, 0x200000EF, 0x300000EF
    .skip (256 - 4) * 8
    .quad 0x000000EF, 0x100000EF, 0x200000EF, 0x300000EF
    .skip (512 - 260) * 8

# User-mode entry/exit (user.s): supervisor CSRs, 8-byte UserRegs slots.
.equ CSR_XSTATUS, 0x100
.equ CSR_XTVEC, 0x105
.equ CSR_XSCRATCH, 0x140
.equ CSR_XEPC, 0x141
.equ CSR_XCAUSE, 0x142
.equ CSR_XTVAL, 0x143
.equ XSTATUS_IE, 1 << 1             # SIE
.equ XSTATUS_PIE, 1 << 5            # SPIE
.equ XSTATUS_PP, 1 << 8             # SPP (clear = U)
.macro ULD rd, n, base
    ld \rd, \n*8(\base)
.endm
.macro UST rs, n, base
    sd \rs, \n*8(\base)
.endm
