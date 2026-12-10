// AArch64 entry (TRUSTED). QEMU virt starts us at EL1 with the MMU off;
// x0 may hold the device tree address (else it sits at the base of RAM).
//
// We record the counter, zero .bss, build a 4 GiB identity map from 1 GiB
// blocks (0-1 GiB device memory, 1-4 GiB normal write-back RAM), turn on
// the MMU and caches, install the vector table and call
// oxf_a64_entry(dtb, entry_cycles).

.section .text.boot, "ax"
.global _start
_start:
    mrs     x20, cntvct_el0
    mov     x19, x0
    mrs     x1, mpidr_el1
    and     x1, x1, #0xff
    cbnz    x1, .Lpark

    adrp    x1, oxf_boot_stack_top
    add     x1, x1, :lo12:oxf_boot_stack_top
    mov     sp, x1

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

    // level-1 table: four 1 GiB block descriptors
    adrp    x1, oxf_boot_l1
    add     x1, x1, :lo12:oxf_boot_l1
    ldr     x2, =0x0060000000000401       // 0 GiB: device nGnRnE, AF, PXN|UXN
    str     x2, [x1, #0]
    ldr     x2, =0x0000000040000705       // 1 GiB: normal WB, inner shareable, AF
    str     x2, [x1, #8]
    ldr     x2, =0x0000000080000705
    str     x2, [x1, #16]
    ldr     x2, =0x00000000C0000705
    str     x2, [x1, #24]

    ldr     x2, =0xFF00                   // MAIR: attr0 device, attr1 normal WB
    msr     mair_el1, x2
    ldr     x2, =0x200803519              // TCR: T0SZ=25, WB/WB inner-sh, 4K, EPD1, IPS=40 bit
    msr     tcr_el1, x2
    msr     ttbr0_el1, x1
    dsb     ish
    isb
    tlbi    vmalle1
    dsb     ish
    isb
    mrs     x2, sctlr_el1
    orr     x2, x2, #(1 << 0)             // M: MMU on
    orr     x2, x2, #(1 << 2)             // C: data cache
    orr     x2, x2, #(1 << 12)            // I: instruction cache
    bic     x2, x2, #(1 << 1)             // A: no alignment faults
    msr     sctlr_el1, x2
    isb

    adrp    x1, oxf_a64_vectors
    add     x1, x1, :lo12:oxf_a64_vectors
    msr     vbar_el1, x1
    isb

    mov     x0, x19
    mov     x1, x20
    bl      oxf_a64_entry
.Lpark:
    wfe
    b       .Lpark
.ltorg

.section .bss.boot, "aw", @nobits
.balign 4096
.global oxf_boot_l1
oxf_boot_l1:
    .skip 4096
.balign 16
oxf_boot_stack:
    .skip 16384
.global oxf_boot_stack_top
oxf_boot_stack_top:
