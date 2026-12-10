# RISC-V context switch (TRUSTED).
# oxf_switch(a0 = save_sp ptr, a1 = load_sp): callee-saved ra, s0-s11.
.section .text
.global oxf_switch
oxf_switch:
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
    STX sp, 0, a0
    mv sp, a1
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

# First instruction of a new task: entry closure pointer in s0.
.global oxf_task_trampoline
oxf_task_trampoline:
    mv a0, s0
    andi sp, sp, -16
    call oxf_task_start
    unimp
