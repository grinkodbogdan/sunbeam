/* Kernel task context switch (TRUSTED, arch backend).
 *
 * oxf_switch(save_sp: *mut usize, load_sp: usize)
 * Saves callee-saved registers and RFLAGS on the current stack, stores the
 * stack pointer to *save_sp, then resumes the task whose saved stack
 * pointer is load_sp. Caller-saved registers (including all XMM) are
 * already dead across a call, so they need no saving.
 */

.section .text
.global oxf_switch
oxf_switch:
    pushfq
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    mov [rdi], rsp
    mov rsp, rsi
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    popfq
    ret

/* First instruction of every new task. spawn() leaves the boxed entry
 * closure pointer in r15. */
.global oxf_task_trampoline
oxf_task_trampoline:
    mov rdi, r15
    and rsp, -16
    call oxf_task_start
    ud2
