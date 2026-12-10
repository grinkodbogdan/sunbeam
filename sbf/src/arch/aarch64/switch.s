// AArch64 context switch (TRUSTED).
// sbf_switch(x0 = save_sp ptr, x1 = load_sp): callee-saved x19-x30.

.section .text
.global sbf_switch
sbf_switch:
    sub     sp, sp, #96
    stp     x19, x20, [sp, #0]
    stp     x21, x22, [sp, #16]
    stp     x23, x24, [sp, #32]
    stp     x25, x26, [sp, #48]
    stp     x27, x28, [sp, #64]
    stp     x29, x30, [sp, #80]
    mov     x9, sp
    str     x9, [x0]
    mov     sp, x1
    ldp     x19, x20, [sp, #0]
    ldp     x21, x22, [sp, #16]
    ldp     x23, x24, [sp, #32]
    ldp     x25, x26, [sp, #48]
    ldp     x27, x28, [sp, #64]
    ldp     x29, x30, [sp, #80]
    add     sp, sp, #96
    ret

// First instruction of a new task: entry closure pointer in x19.
.global sbf_task_trampoline
sbf_task_trampoline:
    mov     x0, x19
    bl      sbf_task_start
    brk     #1
