/* Program entry for static-PIE RV32 Linux programs (micro runtime).
 * The kernel enters with sp at argc (Linux ABI); there is no dynamic
 * linker, so the program applies its own relative relocations first,
 * the job musl's rcrt1 does. */
    .section .text._start, "ax"
    .global _start
    .option push
    .option norelax
_start:
    mv a0, sp
    andi sp, sp, -16
    call __start_c
1:  j 1b
    .option pop

/* vfork(): clone(CLONE_VM | CLONE_VFORK | SIGCHLD, 0). A leaf that never
 * touches the stack: the child runs on the parent's stack until it execs. */
    .text
    .global vfork
vfork:
    li a0, 0x4111
    li a1, 0
    li a2, 0
    li a3, 0
    li a4, 0
    li a7, 220
    ecall
    ret
