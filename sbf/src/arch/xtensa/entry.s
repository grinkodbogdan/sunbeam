# Xtensa LX7 (ESP32-S3) entry, vectors, exceptions, switching (TRUSTED).
#
# The kernel uses the CALL0 ABI (upstream LLVM has no windowed ABI): PS.WOE
# stays 0, so window overflow/underflow exceptions never happen and a
# context switch saves only a0 and a12-a15. Kernel-only traps: a1 is always
# a valid task stack, so the trap frame goes there and the handler may
# switch tasks (preemption), as on RISC-V.
#
# PS while running: UM=1 (level-1 exceptions use the User vector), EXCM=0,
# INTLEVEL 0 (interrupts on) or 3 (masked). All devices use level-1 lines.

.equ PS_RUN_MASKED, 0x23            # UM | INTLEVEL 3
.equ PS_EXCM, 0x10
.equ FRAME, 96                      # 24 words, see Frame in mod.rs

# ---------------------------------------------------------------------------
# Vector table (VECBASE). Offsets are the ESP32-S3 core configuration's.
.section .vectors, "ax"
.balign 1024
.global sbf_xt_vectors
sbf_xt_vectors:
.macro UNEXPECTED n
    rsil a0, 15
    movi a2, \n
    j sbf_xt_fatal_entry
.endm
.org 0x000
    UNEXPECTED 0x000                # WindowOverflow4 (WOE is never set)
.org 0x040
    UNEXPECTED 0x040                # WindowUnderflow4
.org 0x080
    UNEXPECTED 0x080                # WindowOverflow8
.org 0x0C0
    UNEXPECTED 0x0C0                # WindowUnderflow8
.org 0x100
    UNEXPECTED 0x100                # WindowOverflow12
.org 0x140
    UNEXPECTED 0x140                # WindowUnderflow12
.org 0x180
    UNEXPECTED 0x180                # Level 2 interrupt (no level-2 lines enabled)
.org 0x1C0
    UNEXPECTED 0x1C0                # Level 3
.org 0x200
    UNEXPECTED 0x200                # Level 4
.org 0x240
    UNEXPECTED 0x240                # Level 5
.org 0x280
    UNEXPECTED 0x280                # Debug
.org 0x2C0
    UNEXPECTED 0x2C0                # NMI
.org 0x300
    wsr a0, excsave1                # KernelException (PS.UM=0: not expected,
    j sbf_xt_exc_entry              # but handled the same way)
.org 0x340
    wsr a0, excsave1                # UserException: all level-1 exceptions
    j sbf_xt_exc_entry              # and level-1 interrupts
.org 0x3C0
    UNEXPECTED 0x3C0                # DoubleException (fault inside a handler)
.org 0x400

.balign 4
.Llit_exception:
    .long sbf_xt_exception
.Llit_fatal:
    .long sbf_xt_fatal

sbf_xt_exc_entry:
    addi a1, a1, -FRAME
    s32i a2, a1, 8
    s32i a3, a1, 12
    rsr a2, excsave1
    s32i a2, a1, 0                  # a0
    addi a2, a1, FRAME
    s32i a2, a1, 4                  # interrupted a1 (sp)
    s32i a4, a1, 16
    s32i a5, a1, 20
    s32i a6, a1, 24
    s32i a7, a1, 28
    s32i a8, a1, 32
    s32i a9, a1, 36
    s32i a10, a1, 40
    s32i a11, a1, 44
    s32i a12, a1, 48
    s32i a13, a1, 52
    s32i a14, a1, 56
    s32i a15, a1, 60
    rsr a2, epc1
    s32i a2, a1, 64
    rsr a2, ps
    s32i a2, a1, 68
    rsr a2, sar
    s32i a2, a1, 72
    rsr a2, lbeg
    s32i a2, a1, 76
    rsr a2, lend
    s32i a2, a1, 80
    rsr a2, lcount
    s32i a2, a1, 84
    rsr a2, exccause
    s32i a2, a1, 88
    rsr a2, excvaddr
    s32i a2, a1, 92
    movi a2, 0                      # no zero-overhead loop in the handler
    wsr a2, lcount
    movi a2, PS_RUN_MASKED          # leave exception mode, interrupts masked
    wsr a2, ps
    rsync
    mov a2, a1
    l32r a0, .Llit_exception
    callx0 a0                       # sbf_xt_exception(&mut Frame); may switch
    l32i a2, a1, 68
    movi a3, PS_EXCM                # EXCM back on while EPC1 is restored
    or a2, a2, a3
    wsr a2, ps
    rsync
    l32i a2, a1, 64
    wsr a2, epc1
    l32i a2, a1, 72
    wsr a2, sar
    l32i a2, a1, 76
    wsr a2, lbeg
    l32i a2, a1, 80
    wsr a2, lend
    l32i a2, a1, 84
    wsr a2, lcount
    isync
    l32i a0, a1, 0
    l32i a3, a1, 12
    l32i a4, a1, 16
    l32i a5, a1, 20
    l32i a6, a1, 24
    l32i a7, a1, 28
    l32i a8, a1, 32
    l32i a9, a1, 36
    l32i a10, a1, 40
    l32i a11, a1, 44
    l32i a12, a1, 48
    l32i a13, a1, 52
    l32i a14, a1, 56
    l32i a15, a1, 60
    l32i a2, a1, 8
    l32i a1, a1, 4
    rfe

# a2 = vector offset. Interrupts are masked; the stack may be unusable,
# but the panic path needs one, so this is best effort.
sbf_xt_fatal_entry:
    rsr a3, epc1
    rsr a4, exccause
    rsr a5, excvaddr
    l32r a0, .Llit_fatal
    callx0 a0                       # sbf_xt_fatal(vector, epc1, cause, vaddr): never returns
1:  j 1b

# ---------------------------------------------------------------------------
# Entry from the ESP-IDF 2nd-stage bootloader (or QEMU -kernel). The
# bootloader runs the windowed ABI and enters us with a windowed call; with
# PS.WOE=0 the current window is simply our 16 registers from here on.
.section .text.boot, "ax"
.balign 4
.Llit_vecbase:
    .long sbf_xt_vectors
.Llit_stack:
    .long sbf_boot_stack_top
.Llit_bss_start:
    .long __bss_start
.Llit_bss_end:
    .long __bss_end
.Llit_entry:
    .long sbf_xt_entry
.global _start
_start:
    movi a0, PS_RUN_MASKED
    wsr a0, ps
    rsync
    movi a0, 0
    wsr a0, intenable
    wsr a0, cpenable
    movi a0, 0x29                   # ATOMCTL: S32C1I on uncached (bypass)
    wsr a0, atomctl                 # memory such as internal SRAM does a
                                    # read-compare-write; reset value 0x28 traps
    rsr a0, prid                    # 0xCDCD on core 0, 0xABAB on core 1
    extui a0, a0, 13, 1
    bnez a0, .Lpark
    l32r a0, .Llit_vecbase
    wsr a0, vecbase
    rsync
    l32r a1, .Llit_stack
    l32r a2, .Llit_bss_start
    l32r a3, .Llit_bss_end
    movi a4, 0
.Lzero:
    bgeu a2, a3, .Lzeroed
    s32i a4, a2, 0
    addi a2, a2, 4
    j .Lzero
.Lzeroed:
    l32r a0, .Llit_entry
    callx0 a0                       # sbf_xt_entry(): never returns
.Lpark:
    waiti 15
    j .Lpark

.section .bss.boot, "aw", @nobits
.balign 16
sbf_boot_stack:
    .skip 8192
.global sbf_boot_stack_top
sbf_boot_stack_top:

# Never called: the ESP-IDF bootloader needs a non-empty IROM (flash) segment
# to map (see linker/esp32s3.ld).
.section .flash.text, "ax"
.balign 4
.global sbf_xt_flash_marker
sbf_xt_flash_marker:
    ret

# ---------------------------------------------------------------------------
.section .text
# sbf_switch(a2 = save_sp ptr, a3 = load_sp): CALL0 callee-saved a0, a12-a15.
.balign 4
.global sbf_switch
sbf_switch:
    addi a1, a1, -32
    s32i a0, a1, 0
    s32i a12, a1, 4
    s32i a13, a1, 8
    s32i a14, a1, 12
    s32i a15, a1, 16
    s32i a1, a2, 0
    mov a1, a3
    l32i a0, a1, 0
    l32i a12, a1, 4
    l32i a13, a1, 8
    l32i a14, a1, 12
    l32i a15, a1, 16
    addi a1, a1, 32
    ret

# First instruction of a new task: entry closure pointer in a12.
.balign 4
.Llit_task_start:
    .long sbf_task_start
.global sbf_task_trampoline
sbf_task_trampoline:
    mov a2, a12
    movi a3, -16
    and a1, a1, a3
    l32r a0, .Llit_task_start
    callx0 a0
    ill

# CPU primitives, as functions: rustc's Xtensa inline asm is experimental,
# and a call is a compiler barrier, which the IRQ primitives need anyway.
.balign 4
.global sbf_xt_rsil0
sbf_xt_rsil0:                       # unmask interrupts
    rsil a2, 0
    ret
.balign 4
.global sbf_xt_rsil3
sbf_xt_rsil3:                       # mask level 1-3 interrupts
    rsil a2, 3
    ret
.balign 4
.global sbf_xt_ps
sbf_xt_ps:
    rsr a2, ps
    ret
.balign 4
.global sbf_xt_wait
sbf_xt_wait:                        # sleep with interrupts on, return masked
    waiti 0
    rsil a2, 3
    ret
.balign 4
.global sbf_xt_halt
sbf_xt_halt:
    waiti 15
    j sbf_xt_halt
.balign 4
.global sbf_xt_syscall
sbf_xt_syscall:                     # resumable debug exception
    syscall
    ret
.balign 4
.global sbf_xt_prid
sbf_xt_prid:
    rsr a2, prid
    ret
.balign 4
.global sbf_xt_pending
sbf_xt_pending:                     # pending and enabled interrupt lines
    rsr a2, interrupt
    rsr a3, intenable
    and a2, a2, a3
    ret
.balign 4
.global sbf_xt_intenable_set
sbf_xt_intenable_set:               # a2 = lines to enable
    rsr a3, intenable
    or a3, a3, a2
    wsr a3, intenable
    rsync
    ret
.balign 4
.global sbf_xt_intenable_clear
sbf_xt_intenable_clear:             # a2 = lines to disable
    rsr a3, intenable
    movi a4, -1
    xor a2, a2, a4
    and a3, a3, a2
    wsr a3, intenable
    rsync
    ret
