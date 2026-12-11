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
    // Linux arm64 Image header: boot loaders (Qualcomm's LK, U-Boot, QEMU
    // -kernel) recognise the image by it and enter at offset 0 at EL1.
    b       .Lcode                        // code0
    .word   0                             // code1
    .quad   0                             // text_offset
    .quad   __image_size                  // image_size
    .quad   0xa                           // flags: LE, 4K pages, 2 MiB-aligned base anywhere
    .quad   0, 0, 0                       // res2-4
    .ascii  "ARM\x64"                     // magic
    .word   0                             // res5
.Lcode:
    mrs     x20, cntvct_el0
    mov     x19, x0
    mrs     x1, mpidr_el1
    and     x1, x1, #0xff
    cbnz    x1, .Lpark

    // Loaded somewhere else than linked (boot loaders differ)? Copy the
    // image to its link address (MMU and caches are off) and go on there.
    adr     x1, _start                    // where we run
    ldr     x2, =__kernel_start           // where we are linked
    cmp     x1, x2
    b.eq    .Lplaced
    ldr     x3, =__image_size
    cmp     x2, x1
    b.hi    .Lcopy_down
.Lcopy_up:                                // destination below: forwards
    mov     x4, #0
1:  ldr     x5, [x1, x4]
    str     x5, [x2, x4]
    add     x4, x4, #8
    cmp     x4, x3
    b.lo    1b
    b       .Lcopied
.Lcopy_down:                              // destination above: backwards
    mov     x4, x3
1:  sub     x4, x4, #8
    ldr     x5, [x1, x4]
    str     x5, [x2, x4]
    cbnz    x4, 1b
.Lcopied:
    dsb     sy
    ic      iallu
    dsb     sy
    isb
    ldr     x9, =.Lplaced
    br      x9
.Lplaced:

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

    // one level-1 table serves both halves (same index bits): 1 GiB
    // device blocks below RAM, normal ones over it (the board's linker
    // script says where RAM is). sbf_a64_entry replaces the RAM part with
    // a finer map that leaves out firmware-owned memory.
    adrp    x1, sbf_boot_l1
    add     x1, x1, :lo12:sbf_boot_l1
    ldr     x3, =__ram_gib_start
    ldr     x4, =__ram_gib_end
    mov     x5, #0                        // GiB index
2:  lsl     x6, x5, #30
    cmp     x5, x3
    b.hs    3f
    ldr     x7, =0x0060000000000401       // device nGnRnE, AF, PXN|UXN
    b       4f
3:  ldr     x7, =0x0040000000000705       // normal WB, inner sh., AF, UXN
4:  orr     x6, x6, x7
    str     x6, [x1, x5, lsl #3]
    add     x5, x5, #1
    cmp     x5, x4
    b.lo    2b

    ldr     x2, =0x44FF00                 // MAIR: attr0 device, attr1 normal WB, attr2 normal NC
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
    orr     x2, x2, #(1 << 26)            // UCI: EL0 may clean/invalidate caches by address (driver hosts' DMA)
    orr     x2, x2, #(1 << 15)            // UCT: EL0 may read CTR_EL0 (cache line sizes)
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
.global sbf_kernel_l1
sbf_kernel_l1:
    .skip 4096
.global sbf_ram_l2
sbf_ram_l2:                               // direct map over RAM, up to 8 GiB
    .skip 4096 * 8
boot_stack_low:
    .skip 1024
boot_stack_low_top:

.section .bss.boot, "aw", @nobits
.balign 16
sbf_boot_stack:
    .skip 16384
.global sbf_boot_stack_top
sbf_boot_stack_top:
