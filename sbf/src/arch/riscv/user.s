# User-mode (U-mode) entry and exit (TRUSTED, arch backend). One source for
# RV64 (from S-mode, Sv39) and RV32 (from M-mode, PMP); the mode header
# defines the CSR numbers and the ULD/UST slot accessors.
#
# sbf_user_enter(regs) returns to U-mode and comes back with the reason
# (1 = ecall, 2 = exception) once user code makes a system call or faults.
# While user code runs, xtvec points at sbf_rv_user_trap (direct mode) and
# xscratch holds the UserRegs pointer, so a trap from U-mode saves the user
# registers without touching the user stack. Kernel traps keep using
# sbf_rv_vectors with xscratch = 0. Interrupts are off between the xtvec
# switch and the xret, and after the trap until xtvec is restored.
#
# UserRegs layout (user.rs): 8-byte slots, x0..x31 at slots 0..31 (x0
# unused), pc slot 32, cause slot 33, tval slot 34.

.section .bss
.balign 8
.global sbf_user_resume_sp
sbf_user_resume_sp: .skip 8
.global sbf_user_ctx
sbf_user_ctx:       .skip 8

.section .text
.global sbf_user_enter
sbf_user_enter:
    addi sp, sp, -16*REGBYTES
    STX ra, 0, sp
    STX s0, 1, sp
    STX s1, 2, sp
    STX s2, 3, sp
    STX s3, 4, sp
    STX s4, 5, sp
    STX s5, 6, sp
    STX s6, 7, sp
    STX s7, 8, sp
    STX s8, 9, sp
    STX s9, 10, sp
    STX s10, 11, sp
    STX s11, 12, sp
    la t0, sbf_user_resume_sp       # U-mode traps run below this frame
    STX sp, 0, t0
    la t0, sbf_user_ctx
    STX a0, 0, t0
.Luser_resume:                      # a0 = regs, interrupts off
    li t0, XSTATUS_IE
    csrc CSR_XSTATUS, t0
    csrw CSR_XSCRATCH, a0
    la t0, sbf_rv_user_trap
    csrw CSR_XTVEC, t0
    ULD t0, 32, a0
    csrw CSR_XEPC, t0
    li t0, XSTATUS_PP               # previous privilege = U
    csrc CSR_XSTATUS, t0
    li t0, XSTATUS_PIE              # interrupts on in U-mode
    csrs CSR_XSTATUS, t0
.irp n, 1,2,3,4,5,6,7,8,9,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    ULD x\n, \n, a0
.endr
    ULD a0, 10, a0
    XRET

.balign 4
sbf_rv_user_trap:
    csrrw a0, CSR_XSCRATCH, a0      # a0 = regs, xscratch = user a0
.irp n, 1,2,3,4,5,6,7,8,9,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    UST x\n, \n, a0
.endr
    csrr t0, CSR_XSCRATCH
    UST t0, 10, a0
    csrr t0, CSR_XEPC
    UST t0, 32, a0
    csrr t0, CSR_XCAUSE
    UST t0, 33, a0
    csrr t0, CSR_XTVAL
    UST t0, 34, a0
    csrw CSR_XSCRATCH, zero
    la t0, sbf_rv_vectors
    ori t0, t0, 1
    csrw CSR_XTVEC, t0
    la t0, sbf_user_resume_sp
    LDX sp, 0, t0
    call sbf_rv_user_trap_rust      # 0: resume user code, else a reason
    bnez a0, sbf_user_return
    la t0, sbf_user_ctx
    LDX a0, 0, t0
    j .Luser_resume

# Back to the caller of sbf_user_enter with the reason in a0.
.global sbf_user_return
sbf_user_return:
    la t0, sbf_user_resume_sp
    LDX sp, 0, t0
    LDX ra, 0, sp
    LDX s0, 1, sp
    LDX s1, 2, sp
    LDX s2, 3, sp
    LDX s3, 4, sp
    LDX s4, 5, sp
    LDX s5, 6, sp
    LDX s6, 7, sp
    LDX s7, 8, sp
    LDX s8, 9, sp
    LDX s9, 10, sp
    LDX s10, 11, sp
    LDX s11, 12, sp
    addi sp, sp, 16*REGBYTES
    ret
