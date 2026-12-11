# RISC-V entry (TRUSTED). a0 = hart id, a1 = device tree. On RV64 the
# code from ENABLE_MMU on runs in the higher half (.text).
.section .text.boot, "ax"
.global _start
_start:
    .option push
    .option norelax
    ENTRY_PROLOGUE                  # t2 = entry timer value; park other harts
    ENABLE_MMU                      # RV64: higher half (rv64s.inc); else nothing
    la t0, sbf_rv_vectors           # vectored mode: works on every chip
    ori t0, t0, 1
    CSRW_TVEC t0
    la sp, sbf_boot_stack_top
    la t0, __bss_start
    la t1, __bss_end
.Lzero:
    bgeu t0, t1, .Lzeroed
    STX zero, 0, t0
    addi t0, t0, REGBYTES
    j .Lzero
.Lzeroed:
    mv a0, a1
    mv a1, t2
    call sbf_rv_entry
.Lpark:
    wfi
    j .Lpark
    .option pop

.section .bss.boot, "aw", @nobits
.balign 16
sbf_boot_stack:
    .skip BOOT_STACK
.global sbf_boot_stack_top
sbf_boot_stack_top:
