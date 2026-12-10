/* Sunbeam-M image layout for Arm MPS2 AN386 (Cortex-M4).
 * Code and read-only data in "flash" (SSRAM1 at 0x0), data/bss/stacks in
 * SRAM at 0x20000000. .data is copied from flash by the reset handler. */
MEMORY
{
    FLASH (rx)  : ORIGIN = 0x00000000, LENGTH = 4M
    RAM   (rwx) : ORIGIN = 0x20000000, LENGTH = 4M
}
ENTRY(sbf_m_reset)

SECTIONS
{
    .vectors : { KEEP(*(.vectors)) } > FLASH
    .text : { *(.text.reset) *(.text .text.*) } > FLASH
    .rodata : ALIGN(4) { *(.rodata .rodata.*) } > FLASH

    .stack (NOLOAD) : ALIGN(8) {
        __kernel_start = .;
        . += 4K;                       /* MSP: handler stack */
        __msp_top = .;
    } > RAM

    .data : ALIGN(4) {
        __data_start = .;
        *(.data .data.*)
        . = ALIGN(4);
        __data_end = .;
    } > RAM AT > FLASH
    __data_load = LOADADDR(.data);

    .bss (NOLOAD) : ALIGN(8) {
        __bss_start = .;
        *(.bss .bss.*) *(COMMON)
        . = ALIGN(4);
        __bss_end = .;
    } > RAM

    . = ALIGN(1K);
    __kernel_end = .;

    /DISCARD/ : { *(.ARM.exidx*) *(.ARM.extab*) *(.eh_frame*) *(.note*) *(.comment) *(.ARM.attributes) }
}
