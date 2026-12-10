/* Oxide kernel image layout (x86-64, phase 0).
 * Loaded at 1 MiB physical by a Multiboot loader; runs identity-mapped. */
ENTRY(_start)

SECTIONS
{
    . = 1M;
    __kernel_start = .;

    .boot : {
        KEEP(*(.multiboot))
        *(.boot.text)
        *(.boot.rodata)
    }

    .text ALIGN(4K) : { *(.text .text.*) }
    .rodata ALIGN(4K) : { *(.rodata .rodata.*) }
    .data ALIGN(4K) : { *(.data .data.*) *(.got .got.*) }

    .bss ALIGN(4K) (NOLOAD) : {
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(8);
        __bss_end = .;
    }

    . = ALIGN(4K);
    __kernel_end = .;

    /DISCARD/ : { *(.eh_frame*) *(.note*) *(.comment) *(.gcc_except_table*) }
    /* .bss holds the boot page tables and the boot/IST stacks */
}
