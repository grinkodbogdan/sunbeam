/* Sunbeam kernel image layout (riscv64, QEMU virt). OpenSBI enters at
 * 0x80200000 with translation off. The entry code and the boot root table
 * run at their physical addresses; the kernel proper runs in the Sv39
 * direct map (KERNEL_VMA + physical). */
OUTPUT_ARCH(riscv)
ENTRY(_start)
KERNEL_VMA = 0xFFFFFFC000000000;

SECTIONS
{
    . = 0x80200000;
    __kernel_start = .;                         /* physical */

    .boot : { KEEP(*(.text.boot)) }
    .boot.data : ALIGN(4K) { KEEP(*(.boot.data)) }

    . = ALIGN(4K);
    . += KERNEL_VMA;

    .text : AT(ADDR(.text) - KERNEL_VMA) { *(.text .text.*) }
    .rodata ALIGN(16) : AT(ADDR(.rodata) - KERNEL_VMA) { *(.srodata .srodata.*) *(.rodata .rodata.*) }
    .data ALIGN(16) : AT(ADDR(.data) - KERNEL_VMA) { *(.sdata .sdata.*) *(.data .data.*) *(.got .got.*) }

    .bss ALIGN(16) (NOLOAD) : AT(ADDR(.bss) - KERNEL_VMA) {
        __bss_start = .;
        *(.sbss .sbss.*) *(.bss .bss.*) *(COMMON)
        . = ALIGN(16);
        __bss_end = .;
    }

    . = ALIGN(4K);
    __kernel_end = . - KERNEL_VMA;              /* physical */

    /DISCARD/ : { *(.eh_frame*) *(.note*) *(.comment) *(.riscv.attributes) }
}
