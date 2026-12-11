/* Sunbeam kernel image layout for the Xiaomi Mi 5 (Snapdragon 820): RAM
 * from 2 GiB (3 GB reach past 4 GiB), peripherals below. Qualcomm's boot
 * loader puts the kernel at 0x80008000 or 0x80080000; boot.s moves the
 * image to its link address if it landed elsewhere.
 * Boot code and boot tables run at their physical addresses; the kernel
 * proper runs in the TTBR1 direct map (KERNEL_VMA + physical). */
ENTRY(_start)
KERNEL_VMA = 0xFFFFFF8000000000;

SECTIONS
{
    . = 0x80080000;
    __kernel_start = .;                         /* physical */
    /* boot direct map: 1 GiB blocks, device below RAM, normal RAM up to 4 GiB */
    __ram_gib_start = 2;
    __ram_gib_end = 8;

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
    __image_size = __kernel_end - __kernel_start;

    /DISCARD/ : { *(.eh_frame*) *(.note*) *(.comment) }
}
