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

.equ KERNEL_VMA, 0xFFFFFFC000000000
# Sv39 boot map in sbf_rv_root: an identity gigapage for the kernel's own
# gigabyte (dropped in init_cpu) and the direct map of 0-4 GiB at
# KERNEL_VMA (entries 256-259). Then jump into the direct map.
# Keeps a1 (device tree) and t2 (entry time).
.macro MMU_ON
    la t0, sbf_rv_root
    auipc t1, 0
    srli t4, t1, 30
    slli t5, t4, 3
    add t5, t0, t5
    slli t6, t4, 28
    ori t6, t6, 0xEF                # V R W X G A D
    sd t6, 0(t5)
    li t4, 0
1:
    slli t6, t4, 28
    ori t6, t6, 0xEF
    addi t5, t4, 256
    slli t5, t5, 3
    add t5, t0, t5
    sd t6, 0(t5)
    addi t4, t4, 1
    li t5, 4
    blt t4, t5, 1b
    srli t0, t0, 12
    li t1, 8
    slli t1, t1, 60                 # mode Sv39
    or t0, t0, t1
    sfence.vma
    csrw satp, t0
    sfence.vma
    li t1, KERNEL_VMA
    la t0, 2f
    add t0, t0, t1
    jr t0
2:
    add sp, sp, t1
    la t0, sbf_rv_vectors           # PC-relative: now the high address
    ori t0, t0, 1
    csrw stvec, t0
.endm

# Traps from U-mode: sscratch holds the kernel stack while user code runs
# and 0 while the kernel runs.
.macro TRAP_SP_IN
    csrrw sp, sscratch, sp
    bnez sp, 1f
    csrrw sp, sscratch, sp
1:
.endm
.macro TRAP_SAVED_SP rd
    csrrw \rd, sscratch, zero
    bnez \rd, 2f
    addi \rd, sp, FRAME_SLOTS*REGBYTES
2:
.endm
# \rs holds the sstatus being restored: back to U-mode (SPP = 0) needs the
# kernel stack in sscratch again.
.macro TRAP_SP_OUT rs
    andi \rs, \rs, 0x100
    bnez \rs, 3f
    addi \rs, sp, FRAME_SLOTS*REGBYTES
    csrw sscratch, \rs
3:
.endm
.macro BOOT_ROOT
.balign 4096
.global sbf_rv_root
sbf_rv_root:                        # Sv39 kernel root
    .skip 4096
.endm
