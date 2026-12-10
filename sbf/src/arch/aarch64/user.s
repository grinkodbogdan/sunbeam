// User-mode (EL0) entry and exit (TRUSTED, arch backend).
//
// sbf_user_enter(regs) erets to EL0 and returns the reason (1 = SVC,
// 2 = exception) when user code makes a system call or faults; the trap
// path (vectors.s + mod.rs) copies the registers into *regs and jumps to
// sbf_user_return. UserRegs layout (user.rs): x0..x30 at 0..240, sp 248,
// pc 256, pstate 264, tls 272.

.section .bss
.balign 8
.global sbf_user_resume_sp
sbf_user_resume_sp: .skip 8
.global sbf_user_ctx
sbf_user_ctx:       .skip 8

.section .text
.global sbf_user_enter
sbf_user_enter:
    stp     x19, x20, [sp, #-96]!
    stp     x21, x22, [sp, #16]
    stp     x23, x24, [sp, #32]
    stp     x25, x26, [sp, #48]
    stp     x27, x28, [sp, #64]
    stp     x29, x30, [sp, #80]
    mov     x9, sp                      // EL0 exceptions land below this frame
    adrp    x10, sbf_user_resume_sp
    str     x9, [x10, :lo12:sbf_user_resume_sp]
    adrp    x10, sbf_user_ctx
    str     x0, [x10, :lo12:sbf_user_ctx]
    ldr     x9, [x0, #256]
    msr     elr_el1, x9
    ldr     x9, [x0, #264]
    msr     spsr_el1, x9
    ldr     x9, [x0, #248]
    msr     sp_el0, x9
    ldp     x2, x3, [x0, #16]
    ldp     x4, x5, [x0, #32]
    ldp     x6, x7, [x0, #48]
    ldp     x8, x9, [x0, #64]
    ldp     x10, x11, [x0, #80]
    ldp     x12, x13, [x0, #96]
    ldp     x14, x15, [x0, #112]
    ldp     x16, x17, [x0, #128]
    ldp     x18, x19, [x0, #144]
    ldp     x20, x21, [x0, #160]
    ldp     x22, x23, [x0, #176]
    ldp     x24, x25, [x0, #192]
    ldp     x26, x27, [x0, #208]
    ldp     x28, x29, [x0, #224]
    ldr     x30, [x0, #240]
    ldp     x0, x1, [x0, #0]
    eret

// Back to the caller of sbf_user_enter with the reason in x0.
.global sbf_user_return
sbf_user_return:
    adrp    x10, sbf_user_resume_sp
    ldr     x9, [x10, :lo12:sbf_user_resume_sp]
    mov     sp, x9
    ldp     x21, x22, [sp, #16]
    ldp     x23, x24, [sp, #32]
    ldp     x25, x26, [sp, #48]
    ldp     x27, x28, [sp, #64]
    ldp     x29, x30, [sp, #80]
    ldp     x19, x20, [sp], #96
    ret

// FP/SIMD state: q0-q31 at 0..512, fpcr 512, fpsr 520. The kernel itself
// is built soft-float, so only user code ever changes these registers.
.arch_extension fp
.arch_extension simd
.global sbf_fp_save
sbf_fp_save:
    stp     q0, q1, [x0, #0]
    stp     q2, q3, [x0, #32]
    stp     q4, q5, [x0, #64]
    stp     q6, q7, [x0, #96]
    stp     q8, q9, [x0, #128]
    stp     q10, q11, [x0, #160]
    stp     q12, q13, [x0, #192]
    stp     q14, q15, [x0, #224]
    stp     q16, q17, [x0, #256]
    stp     q18, q19, [x0, #288]
    stp     q20, q21, [x0, #320]
    stp     q22, q23, [x0, #352]
    stp     q24, q25, [x0, #384]
    stp     q26, q27, [x0, #416]
    stp     q28, q29, [x0, #448]
    stp     q30, q31, [x0, #480]
    mrs     x1, fpcr
    str     x1, [x0, #512]
    mrs     x1, fpsr
    str     x1, [x0, #520]
    ret

.global sbf_fp_restore
sbf_fp_restore:
    ldp     q0, q1, [x0, #0]
    ldp     q2, q3, [x0, #32]
    ldp     q4, q5, [x0, #64]
    ldp     q6, q7, [x0, #96]
    ldp     q8, q9, [x0, #128]
    ldp     q10, q11, [x0, #160]
    ldp     q12, q13, [x0, #192]
    ldp     q14, q15, [x0, #224]
    ldp     q16, q17, [x0, #256]
    ldp     q18, q19, [x0, #288]
    ldp     q20, q21, [x0, #320]
    ldp     q22, q23, [x0, #352]
    ldp     q24, q25, [x0, #384]
    ldp     q26, q27, [x0, #416]
    ldp     q28, q29, [x0, #448]
    ldp     q30, q31, [x0, #480]
    ldr     x1, [x0, #512]
    msr     fpcr, x1
    ldr     x1, [x0, #520]
    msr     fpsr, x1
    ret
