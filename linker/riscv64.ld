/* Sunbeam kernel image layout (riscv64, QEMU virt). OpenSBI occupies the
 * first 2 MiB of RAM, so the kernel is loaded at 0x80200000. Everything is
 * linked in the Sv39 direct map (KERNEL_VMA + physical) and loaded at its
 * physical address. Code is PC-relative, so boot.s runs at the physical
 * address until it turns on the MMU and jumps up by KERNEL_VMA. */
OUTPUT_ARCH(riscv)
KERNEL_VMA = 0xFFFFFFC000000000;
sbf_phys_entry = _start - KERNEL_VMA;
ENTRY(sbf_phys_entry)

SECTIONS
{
    . = KERNEL_VMA + 0x80200000;
    __kernel_start = .;

    .text : AT(ADDR(.text) - KERNEL_VMA) { KEEP(*(.text.boot)) *(.text .text.*) }
    .rodata ALIGN(16) : AT(ADDR(.rodata) - KERNEL_VMA) { *(.srodata .srodata.*) *(.rodata .rodata.*) }
    .data ALIGN(16) : AT(ADDR(.data) - KERNEL_VMA) { *(.sdata .sdata.*) *(.data .data.*) *(.got .got.*) }

    .bss ALIGN(4K) (NOLOAD) : AT(ADDR(.bss) - KERNEL_VMA) {
        __bss_start = .;
        *(.bss.boot)
        *(.sbss .sbss.*) *(.bss .bss.*) *(COMMON)
        . = ALIGN(16);
        __bss_end = .;
    }

    . = ALIGN(4K);
    __kernel_end = .;

    /DISCARD/ : { *(.eh_frame*) *(.note*) *(.comment) *(.riscv.attributes) }
}
