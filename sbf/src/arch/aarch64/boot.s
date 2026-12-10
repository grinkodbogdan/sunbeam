// AArch64 entry (TRUSTED). QEMU virt starts us at EL1 with the MMU off;
// x0 may hold the device tree address (else it sits at the base of RAM).
//
// Address space (39-bit VAs, 4 KiB granule, level-1 blocks of 1 GiB):
//   TTBR1  0xFFFF_FF80_0000_0000 + phys   direct map of 0-4 GiB (PHYS_OFFSET);
//                                        the kernel image runs here too
//   TTBR0  identity map while booting; afterwards user address spaces
//          (init_cpu installs an empty table)
// 0-1 GiB is device memory, 1-4 GiB normal write-back RAM.
//
// This low part runs at its physical address; it touches only .boot.*
// data, then jumps to the high half.

.section .text.boot, "ax"
.global _start
_start:
    mrs     x20, cntvct_el0
    mov     x19, x0
    mrs     x1, mpidr_el1
    and     x1, x1, #0xff
    cbnz    x1, .Lpark

    adrp    x1, __boot_bss_start
    add     x1, x1, :lo12:__boot_bss_start
    adrp    x2, __boot_bss_end
    add     x2, x2, :lo12:__boot_bss_end
.Lzero_boot:
    cmp     x1, x2
    b.hs    .Lzeroed_boot
    str     xzr, [x1], #8
    b       .Lzero_boot
.Lzeroed_boot:
    adrp    x1, boot_stack_low_top
    add     x1, x1, :lo12:boot_stack_low_top
    mov     sp, x1

    // one level-1 table serves both halves (same index bits)
    adrp    x1, sbf_boot_l1
    add     x1, x1, :lo12:sbf_boot_l1
    ldr     x2, =0x0060000000000401       // 0 GiB: device nGnRnE, AF, PXN|UXN
    str     x2, [x1, #0]
    ldr     x2, =0x0040000040000705       // 1 GiB: normal WB, inner sh., AF, UXN
    str     x2, [x1, #8]
    ldr     x2, =0x0040000080000705
    str     x2, [x1, #16]
    ldr     x2, =0x00400000C0000705
    str     x2, [x1, #24]

    ldr     x2, =0xFF00                   // MAIR: attr0 device, attr1 normal WB
    msr     mair_el1, x2
    // TCR: T0SZ=T1SZ=25, WB/WB inner-shareable walks, TG0=4K, TG1=4K, IPS=40 bit
    ldr     x2, =((25) | (1 << 8) | (1 << 10) | (3 << 12) | (25 << 16) | (1 << 24) | (1 << 26) | (3 << 28) | (2 << 30) | (2 << 32))
    msr     tcr_el1, x2
    msr     ttbr0_el1, x1
    msr     ttbr1_el1, x1
    dsb     ish
    isb
    tlbi    vmalle1
    dsb     ish
    isb
    mov     x2, #(3 << 20)                // CPACR.FPEN: FP/SIMD for EL0 (kernel is soft-float)
    msr     cpacr_el1, x2
    mrs     x2, sctlr_el1
    orr     x2, x2, #(1 << 0)             // M: MMU on
    orr     x2, x2, #(1 << 2)             // C: data cache
    orr     x2, x2, #(1 << 12)            // I: instruction cache
    bic     x2, x2, #(1 << 1)             // A: no alignment faults
    bic     x2, x2, #(1 << 19)            // WXN off (user W^X is handled per page)
    msr     sctlr_el1, x2
    isb

    ldr     x9, =.Lhigh_entry
    br      x9
.Lpark:
    wfe
    b       .Lpark
.ltorg

.section .text
.Lhigh_entry:
    adrp    x1, __bss_start
    add     x1, x1, :lo12:__bss_start
    adrp    x2, __bss_end
    add     x2, x2, :lo12:__bss_end
.Lzero:
    cmp     x1, x2
    b.hs    .Lzeroed
    str     xzr, [x1], #8
    b       .Lzero
.Lzeroed:
    adrp    x1, sbf_boot_stack_top
    add     x1, x1, :lo12:sbf_boot_stack_top
    mov     sp, x1
    adrp    x1, sbf_a64_vectors
    add     x1, x1, :lo12:sbf_a64_vectors
    msr     vbar_el1, x1
    isb
    mov     x0, x19
    mov     x1, x20
    bl      sbf_a64_entry
1:  wfe
    b       1b

.section .boot.bss, "aw", @nobits
.balign 4096
.global sbf_boot_l1
sbf_boot_l1:
    .skip 4096
.global sbf_empty_l1
sbf_empty_l1:
    .skip 4096
boot_stack_low:
    .skip 1024
boot_stack_low_top:

.section .bss.boot, "aw", @nobits
.balign 16
sbf_boot_stack:
    .skip 16384
.global sbf_boot_stack_top
sbf_boot_stack_top:
