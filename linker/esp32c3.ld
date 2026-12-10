/* Sunbeam-M image layout for ESP32-C3. The ESP-IDF 2nd-stage bootloader maps
 * IROM/DROM from flash through the cache and copies DRAM segments.
 * The +0x20 skips the image + segment headers so mapped data lines up with
 * the 64 KiB flash MMU pages (same convention as esp-hal). */
MEMORY
{
    IROM (rx) : ORIGIN = 0x42000020, LENGTH = 0x400000 - 0x20
    DROM (r)  : ORIGIN = 0x3C000020, LENGTH = 0x400000 - 0x20
    DRAM (rw) : ORIGIN = 0x3FC80000, LENGTH = 0x5E000
}
ENTRY(_start)

SECTIONS
{
    .flash.appdesc : { KEEP(*(.flash.appdesc)) } > DROM
    .rodata : ALIGN(4) { *(.srodata .srodata.*) *(.rodata .rodata.*) } > DROM

    .text : { KEEP(*(.text.boot)) *(.text .text.*) } > IROM

    .data : ALIGN(4) {
        __kernel_start = .;
        *(.sdata .sdata.*) *(.data .data.*)
        . = ALIGN(4);
    } > DRAM

    .bss (NOLOAD) : ALIGN(16) {
        __bss_start = .;
        *(.sbss .sbss.*) *(.bss .bss.*) *(COMMON)
        . = ALIGN(16);
        __bss_end = .;
    } > DRAM

    . = ALIGN(1K);
    __kernel_end = .;

    /DISCARD/ : { *(.eh_frame*) *(.note*) *(.comment) *(.riscv.attributes) }
}
