# RISC-V trap entry (TRUSTED). Kernel-only traps: sp is always a valid
# task stack, so the frame goes there and oxf_rv_trap may switch tasks
# (preemption). Frame: x0..x31, epc, status (see Frame in mod.rs).
.section .text
# Vector table: exceptions enter at entry 0, interrupt n at entry n. All
# go to one handler that reads the cause. Uncompressed so each slot is 4 bytes.
.balign 256
.global oxf_rv_vectors
oxf_rv_vectors:
.option push
.option norvc
.option norelax
.rept 32
    j oxf_rv_trap_entry
.endr
.option pop

.balign 4
.global oxf_rv_trap_entry
oxf_rv_trap_entry:
    addi sp, sp, -FRAME_SLOTS*REGBYTES
    STX x1, 1, sp
.irp n, 3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    STX x\n, \n, sp
.endr
    addi t0, sp, FRAME_SLOTS*REGBYTES
    STX t0, 2, sp                   # interrupted sp
    CSRR_EPC t0
    STX t0, 32, sp
    CSRR_STATUS t0
    STX t0, 33, sp
    mv a0, sp
    call oxf_rv_trap
    LDX t0, 32, sp
    CSRW_EPC t0
    LDX t0, 33, sp
    CSRW_STATUS t0
    LDX x1, 1, sp
.irp n, 3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    LDX x\n, \n, sp
.endr
    addi sp, sp, FRAME_SLOTS*REGBYTES
    XRET
