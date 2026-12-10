/* Sunbeam kernel image layout (x86-64).
 * Boot code and boot page tables live at their physical addresses (from
 * 1 MiB); the kernel proper runs at KERNEL_VMA + physical (-2 GiB).
 * Packaged as a flat binary with a Multiboot a.out-kludge header. */
ENTRY(_start)
KERNEL_VMA = 0xFFFFFFFF80000000;

SECTIONS
{
    . = 1M;
    __kernel_start = .;                         /* physical */

    .boot : {
        KEEP(*(.multiboot))
        *(.boot.text)
        *(.boot.rodata)
    }
    .boot.bss (NOLOAD) : ALIGN(4K) {
        __boot_bss_start = .;
        *(.boot.bss)
        . = ALIGN(4);
        __boot_bss_end = .;
    }

    . = ALIGN(4K);
    . += KERNEL_VMA;

    .text : AT(ADDR(.text) - KERNEL_VMA) { *(.text .text.*) }
    .rodata ALIGN(4K) : AT(ADDR(.rodata) - KERNEL_VMA) { *(.rodata .rodata.*) }
    .data ALIGN(4K) : AT(ADDR(.data) - KERNEL_VMA) { *(.data .data.*) *(.got .got.*) }
    __load_end_phys = . - KERNEL_VMA;

    .bss ALIGN(4K) (NOLOAD) : AT(ADDR(.bss) - KERNEL_VMA) {
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(8);
        __bss_end = .;
    }
    __bss_phys_start = __bss_start - KERNEL_VMA;
    __bss_phys_end = __bss_end - KERNEL_VMA;

    . = ALIGN(4K);
    __kernel_end = . - KERNEL_VMA;              /* physical */

    /DISCARD/ : { *(.eh_frame*) *(.note*) *(.comment) *(.gcc_except_table*) }
}
