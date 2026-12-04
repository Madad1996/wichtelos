/* Minimal EL0 image for `std-probe`: same slot as the other rkos apps. */
ENTRY(_start)
SECTIONS
{
    . = 0x60000000;
    .text : {
        *(.text._start)
        *(.text .text.*)
    }
    .rodata : { *(.rodata .rodata.*) }
    .data : { *(.data .data.*) }
    .bss (NOLOAD) : {
        *(.bss .bss.*)
        *(COMMON)
    }
}
