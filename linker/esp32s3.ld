/* Sunbeam-M image layout for ESP32-S3: a RAM-only image, loaded by the
 * ESP-IDF 2nd-stage bootloader (or QEMU -kernel) straight into internal
 * SRAM1, which the core sees twice: on the instruction bus at 0x4037_8000
 * (IRAM) and on the data bus at 0x3FC8_8000 (DRAM). Code goes into IRAM;
 * data goes into DRAM above the alias of the code, so the two never share
 * bytes. IRAM allows only 32-bit accesses, so read-only data lives in DRAM.
 *
 * Load limits: the bootloader runs from SRAM above 0x403B_A000 / 0x3FCC_A000
 * while it loads us, so the loaded image must stay below that; .bss and
 * the frames SBF manages may extend to DRAM_END (chip file).
 *
 * The ESP-IDF bootloader has no RAM-only app path: it always maps one DROM
 * and one IROM flash segment through the cache (and asserts on an empty
 * one). So the image carries two tiny flash segments: the app descriptor
 * in DROM, where the bootloader reads it, and an unused marker in IROM.
 * The S3's instruction and data buses share one MMU table, so they sit on
 * different 64 KiB pages (vaddr 0x3C00_0000 + n and 0x4200_0000 + n use
 * the same entry). */
MEMORY
{
    IRAM (rx) : ORIGIN = 0x40378000, LENGTH = 0x42000
    DRAM (rw) : ORIGIN = 0x3FC88000, LENGTH = 0x53000
    DROM (r)  : ORIGIN = 0x3C000020, LENGTH = 0x10000 - 0x20
    IROM (rx) : ORIGIN = 0x42010020, LENGTH = 0x10000 - 0x20
}
ENTRY(_start)

SECTIONS
{
    .vectors : { KEEP(*(.vectors)) } > IRAM
    .text : ALIGN(4) {
        KEEP(*(.text.boot)) *(.literal .literal.* .text .text.*)
        . = ALIGN(16);
        __iram_end = ABSOLUTE(.);
    } > IRAM

    /* esp_app_desc_t at the start of the first (DROM) segment, where the
     * bootloader and espflash read it. */
    .flash.appdesc : { KEEP(*(.flash.appdesc)) } > DROM
    .flash.text : { KEEP(*(.flash.text)) } > IROM

    /* Data starts above the data-bus alias of the code. */
    __dram_data = 0x3FC88000 + (__iram_end - 0x40378000);
    .rodata __dram_data : ALIGN(4) { *(.rodata .rodata.*) } > DRAM
    .data : ALIGN(4) { *(.data .data.*) . = ALIGN(4); } > DRAM
    __image_end = .;

    .bss (NOLOAD) : ALIGN(16) {
        __bss_start = .;
        *(.bss .bss.*) *(COMMON)
        . = ALIGN(16);
        __bss_end = .;
    } > DRAM

    . = ALIGN(1K);
    __kernel_end = .;
    /* The frame allocator must not hand out the code's DRAM alias either. */
    __kernel_start = 0x3FC88000;

    /DISCARD/ : { *(.eh_frame*) *(.note*) *(.comment) *(.xtensa.info) *(.xt.prop*) *(.xt.lit*) }
}

ASSERT(__image_end <= 0x3FCCA000, "image overlaps the bootloader's SRAM")
