@ Cortex-M (ARMv7-M) vectors, reset, PendSV switching (TRUSTED).
@
@ Handlers run on MSP; every task (including idle) runs in thread mode on
@ PSP. All context switches happen in PendSV: a cooperative switch stores
@ (save, load) and pends PendSV; a preemption (SysTick or a device IRQ
@ waking a task) just pends PendSV and lets oxf_m_preempt decide.

.syntax unified
.thumb

.section .vectors, "a"
.global oxf_m_vectors
oxf_m_vectors:
    .word __msp_top
    .word oxf_m_reset
    .word oxf_m_fault           @ NMI
    .word oxf_m_fault           @ HardFault
    .word oxf_m_fault           @ MemManage
    .word oxf_m_fault           @ BusFault
    .word oxf_m_fault           @ UsageFault
    .word 0, 0, 0, 0
    .word oxf_m_svc             @ SVCall
    .word oxf_m_fault           @ DebugMonitor
    .word 0
    .word oxf_m_pendsv          @ PendSV
    .word oxf_m_systick         @ SysTick
    .rept 32
    .word oxf_m_irq             @ external IRQ 0..31
    .endr

.section .text.reset, "ax"
.global oxf_m_reset
.type oxf_m_reset, %function
.thumb_func
oxf_m_reset:
    cpsid   i
    ldr     r0, =__data_start
    ldr     r1, =__data_end
    ldr     r2, =__data_load
1:  cmp     r0, r1
    bhs     2f
    ldr     r3, [r2], #4
    str     r3, [r0], #4
    b       1b
2:  ldr     r0, =__bss_start
    ldr     r1, =__bss_end
    movs    r3, #0
3:  cmp     r0, r1
    bhs     4f
    str     r3, [r0], #4
    b       3b
4:  ldr     r0, =oxf_boot_stack_top
    msr     psp, r0
    movs    r0, #2                  @ thread mode uses PSP
    msr     control, r0
    isb
    bl      oxf_m_entry
5:  b       5b
.ltorg

.section .text
.global oxf_m_pendsv
.type oxf_m_pendsv, %function
.thumb_func
oxf_m_pendsv:
    cpsid   i
    mrs     r0, psp
    stmdb   r0!, {{r4-r11}}
    ldr     r1, =oxf_m_load
    ldr     r2, [r1]
    cbz     r2, 1f
    ldr     r3, =oxf_m_save         @ cooperative switch requested
    ldr     r3, [r3]
    str     r0, [r3]
    movs    r3, #0
    str     r3, [r1]
    mov     r0, r2
    b       2f
1:  push    {{r4, lr}}                @ preemption: let the scheduler decide
    bl      oxf_m_preempt
    pop     {{r4, lr}}
2:  ldmia   r0!, {{r4-r11}}
    msr     psp, r0
    cpsie   i
    bx      lr

@ oxf_switch(r0 = save_sp ptr, r1 = load_sp), called with PRIMASK set.
.global oxf_switch
.type oxf_switch, %function
.thumb_func
oxf_switch:
    ldr     r2, =oxf_m_save
    str     r0, [r2]
    ldr     r2, =oxf_m_load
    str     r1, [r2]
    ldr     r2, =0xE000ED04         @ ICSR
    ldr     r3, =0x10000000         @ PENDSVSET
    str     r3, [r2]
    dsb
    isb
    cpsie   i                       @ PendSV is taken here
    isb
    nop
    cpsid   i                       @ ...and we resume here when switched back
    bx      lr

.global oxf_task_trampoline
.type oxf_task_trampoline, %function
.thumb_func
oxf_task_trampoline:
    bl      oxf_task_start          @ r0 = entry closure (from the initial frame)
    udf     #0

.global oxf_m_fault
.type oxf_m_fault, %function
.thumb_func
oxf_m_fault:
    tst     lr, #4
    ite     eq
    mrseq   r0, msp
    mrsne   r0, psp
    mrs     r1, ipsr
    b       oxf_m_fault_rust
.ltorg

.section .bss
.balign 4
.global oxf_m_save
oxf_m_save: .skip 4
.global oxf_m_load
oxf_m_load: .skip 4
.balign 8
oxf_boot_stack: .skip 4096
.global oxf_boot_stack_top
oxf_boot_stack_top:
