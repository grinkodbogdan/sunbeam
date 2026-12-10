/* User-mode entry and exit (TRUSTED, arch backend).
 *
 * sbf_user_enter(regs) runs user code until it makes a system call or
 * takes an exception, then *returns* the reason, like a function call
 * (the framekernel model: user mode is something kernel code calls).
 *
 * UserRegs layout (see user.rs): rax rbx rcx rdx rsi rdi rbp r8..r15 at
 * 0..112, rip 120, rsp 128, rflags 136, fs_base 144, root 152, fpu 160.
 */

.section .bss
.balign 8
.global sbf_user_resume_sp
sbf_user_resume_sp: .skip 8         /* kernel rsp to return to (per CPU) */
.global sbf_user_ctx
sbf_user_ctx:       .skip 8         /* &UserRegs of the running user context */
sbf_user_scratch:   .skip 8

.section .text
/* u64 sbf_user_enter(UserRegs *regs); called with interrupts disabled */
.global sbf_user_enter
sbf_user_enter:
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    mov [rip + sbf_user_resume_sp], rsp
    mov [rip + sbf_user_ctx], rdi
    mov [rip + SBF_TSS + 4], rsp        /* interrupts from ring 3 land below this frame */
    mov rax, rdi
    push 0x1b                           /* SS: user data | 3 */
    push qword ptr [rax + 128]          /* RSP */
    push qword ptr [rax + 136]          /* RFLAGS (sanitized, IF set) */
    push 0x23                           /* CS: user code | 3 */
    push qword ptr [rax + 120]          /* RIP */
    mov rbx, [rax + 8]
    mov rcx, [rax + 16]
    mov rdx, [rax + 24]
    mov rsi, [rax + 32]
    mov rdi, [rax + 40]
    mov rbp, [rax + 48]
    mov r8,  [rax + 56]
    mov r9,  [rax + 64]
    mov r10, [rax + 72]
    mov r11, [rax + 80]
    mov r12, [rax + 88]
    mov r13, [rax + 96]
    mov r14, [rax + 104]
    mov r15, [rax + 112]
    mov rax, [rax + 0]
    iretq

/* SYSCALL lands here: rcx = user rip, r11 = user rflags, IF masked. */
.global sbf_syscall_entry
sbf_syscall_entry:
    mov [rip + sbf_user_scratch], rsp
    mov rsp, [rip + sbf_user_resume_sp]
    push rax
    mov rax, [rip + sbf_user_ctx]
    mov [rax + 8], rbx
    mov [rax + 24], rdx
    mov [rax + 32], rsi
    mov [rax + 40], rdi
    mov [rax + 48], rbp
    mov [rax + 56], r8
    mov [rax + 64], r9
    mov [rax + 72], r10
    mov [rax + 88], r12
    mov [rax + 96], r13
    mov [rax + 104], r14
    mov [rax + 112], r15
    mov [rax + 16], rcx                 /* rcx/r11 are clobbered by SYSCALL */
    mov [rax + 80], r11
    mov [rax + 120], rcx                /* RIP */
    mov [rax + 136], r11                /* RFLAGS */
    mov rcx, [rip + sbf_user_scratch]
    mov [rax + 128], rcx                /* RSP */
    pop rcx
    mov [rax + 0], rcx                  /* RAX: syscall number */
    mov edi, 1                          /* reason: system call */
    jmp sbf_user_return

/* Back to the caller of sbf_user_enter with reason in edi. */
.global sbf_user_return
sbf_user_return:
    mov rsp, [rip + sbf_user_resume_sp]
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    mov rax, rdi
    ret
