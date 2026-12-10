/* Trap entry stubs (TRUSTED, arch backend).
 *
 * Traps run on the interrupted task's stack (the kernel is built without
 * a red zone and without SSE), so sbf_trap may switch tasks before it
 * returns: that is how preemption works. Only #DF and NMI use IST stacks.
 *
 * Frame layout pushed here must match arch::x86_64::trap::TrapFrame.
 */

.section .text

.macro TRAP_NOERR num
sbf_trap_\num:
    push 0
    push \num
    jmp sbf_trap_common
.endm

.macro TRAP_ERR num
sbf_trap_\num:
    push \num
    jmp sbf_trap_common
.endm

.irp n, 0,1,2,3,4,5,6,7,9,15,16,18,19,20,22,23,24,25,26,27,28,31
TRAP_NOERR \n
.endr
.irp n, 8,10,11,12,13,14,17,21,29,30
TRAP_ERR \n
.endr
.irp n, 32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47
TRAP_NOERR \n
.endr

sbf_trap_common:
    push rax
    push rcx
    push rdx
    push rbx
    push rbp
    push rsi
    push rdi
    push r8
    push r9
    push r10
    push r11
    push r12
    push r13
    push r14
    push r15
    mov rbp, rsp                        /* rbp = &TrapFrame */
    and rsp, -16
    mov rdi, rbp
    cld
    call sbf_trap
    mov rsp, rbp
    pop r15
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdi
    pop rsi
    pop rbp
    pop rbx
    pop rdx
    pop rcx
    pop rax
    add rsp, 16                         /* vector + error code */
    iretq

.section .rodata
.balign 8
.global sbf_trap_stubs
sbf_trap_stubs:
.irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47
    .quad sbf_trap_\n
.endr
