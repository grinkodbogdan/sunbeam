# RISC-V U-mode entry and exit (TRUSTED, RV64). UserRegs: x0..x31 at
# 0..255 (x0 slot unused), pc at 256.
.section .text
.global sbf_user_enter
sbf_user_enter:                     # a0 = &mut UserRegs; returns the exit reason
    addi sp, sp, -112
    sd ra, 0(sp)
    sd s0, 8(sp)
    sd s1, 16(sp)
    sd s2, 24(sp)
    sd s3, 32(sp)
    sd s4, 40(sp)
    sd s5, 48(sp)
    sd s6, 56(sp)
    sd s7, 64(sp)
    sd s8, 72(sp)
    sd s9, 80(sp)
    sd s10, 88(sp)
    sd s11, 96(sp)
    la t0, sbf_user_resume_sp
    sd sp, 0(t0)
    la t0, sbf_user_ctx
    sd a0, 0(t0)
    csrw sscratch, sp               # kernel stack for traps from U-mode
    ld t0, 256(a0)
    csrw sepc, t0
    li t0, 0x100
    csrc sstatus, t0                # SPP = U
    li t0, 0x20
    csrs sstatus, t0                # SPIE: interrupts on in U-mode
.irp n, 1,2,3,4,5,6,7,8,9,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    ld x\n, \n*8(a0)
.endr
    ld a0, 80(a0)
    sret

.global sbf_user_return
sbf_user_return:                    # a0 = reason; resumes sbf_user_enter's caller
    la t0, sbf_user_resume_sp
    ld sp, 0(t0)
    csrw sscratch, zero
    ld ra, 0(sp)
    ld s0, 8(sp)
    ld s1, 16(sp)
    ld s2, 24(sp)
    ld s3, 32(sp)
    ld s4, 40(sp)
    ld s5, 48(sp)
    ld s6, 56(sp)
    ld s7, 64(sp)
    ld s8, 72(sp)
    ld s9, 80(sp)
    ld s10, 88(sp)
    ld s11, 96(sp)
    addi sp, sp, 112
    ret

# FP state: f0-f31 at 0..255, fcsr at 256. The kernel itself never uses FP.
.option push
.option arch, +d
.global sbf_fp_save
sbf_fp_save:
.irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    fsd f\n, \n*8(a0)
.endr
    frcsr t0
    sd t0, 256(a0)
    ret

.global sbf_fp_restore
sbf_fp_restore:
.irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    fld f\n, \n*8(a0)
.endr
    ld t0, 256(a0)
    fscsr t0
    ret
.option pop

.section .bss
.balign 8
.global sbf_user_resume_sp
sbf_user_resume_sp: .skip 8
.global sbf_user_ctx
sbf_user_ctx: .skip 8
