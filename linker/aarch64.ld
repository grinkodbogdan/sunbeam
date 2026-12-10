/* Sunbeam kernel image layout (AArch64, QEMU virt). RAM starts at 1 GiB;
 * the firmware's device tree sits at its base, so the kernel starts 2 MiB in.
 * Boot code and boot tables run at their physical addresses; the kernel
 * proper runs in the TTBR1 direct map (KERNEL_VMA + physical). */
ENTRY(_start)
KERNEL_VMA = 0xFFFFFF8000000000;

SECTIONS
{
    . = 0x40200000;
    __kernel_start = .;                         /* physical */

    .boot : { KEEP(*(.text.boot)) }
    .boot.bss (NOLOAD) : ALIGN(4K) {
        __boot_bss_start = .;
        *(.boot.bss)
        . = ALIGN(16);
        __boot_bss_end = .;
    }

    . = ALIGN(4K);
    . += KERNEL_VMA;

    .text : AT(ADDR(.text) - KERNEL_VMA) { *(.text .text.*) }
    .rodata ALIGN(16) : AT(ADDR(.rodata) - KERNEL_VMA) { *(.rodata .rodata.*) }
    .data ALIGN(16) : AT(ADDR(.data) - KERNEL_VMA) { *(.data .data.*) *(.got .got.*) }

    .bss ALIGN(4K) (NOLOAD) : AT(ADDR(.bss) - KERNEL_VMA) {
        __bss_start = .;
        *(.bss .bss.*) *(COMMON)
        . = ALIGN(16);
        __bss_end = .;
    }

    . = ALIGN(4K);
    __kernel_end = . - KERNEL_VMA;              /* physical */

    /DISCARD/ : { *(.eh_frame*) *(.note*) *(.comment) }
}
