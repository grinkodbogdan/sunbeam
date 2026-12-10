/* Sunbeam kernel image layout (riscv32, QEMU virt). Runs on physical addresses. */
OUTPUT_ARCH(riscv)
ENTRY(_start)

SECTIONS
{
    . = 0x80000000;
    __kernel_start = .;

    .text : { KEEP(*(.text.boot)) *(.text .text.*) }
    .rodata ALIGN(16) : { *(.srodata .srodata.*) *(.rodata .rodata.*) }
    .data ALIGN(16) : { *(.sdata .sdata.*) *(.data .data.*) }

    .bss ALIGN(16) (NOLOAD) : {
        __bss_start = .;
        *(.sbss .sbss.*) *(.bss .bss.*) *(COMMON)
        . = ALIGN(16);
        __bss_end = .;
    }

    . = ALIGN(4K);
    __kernel_end = .;

    /DISCARD/ : { *(.eh_frame*) *(.note*) *(.comment) *(.riscv.attributes) }
}
