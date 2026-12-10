/* Sunbeam kernel image layout (AArch64, QEMU virt). RAM starts at 1 GiB;
 * the firmware's device tree sits at its base, so the kernel starts 2 MiB in. */
ENTRY(_start)

SECTIONS
{
    . = 0x40200000;
    __kernel_start = .;

    .text : { KEEP(*(.text.boot)) *(.text .text.*) }
    .rodata ALIGN(16) : { *(.rodata .rodata.*) }
    .data ALIGN(16) : { *(.data .data.*) *(.got .got.*) }

    .bss ALIGN(4K) (NOLOAD) : {
        __bss_start = .;
        *(.bss .bss.*) *(COMMON)
        . = ALIGN(16);
        __bss_end = .;
    }

    . = ALIGN(4K);
    __kernel_end = .;

    /DISCARD/ : { *(.eh_frame*) *(.note*) *(.comment) }
}
