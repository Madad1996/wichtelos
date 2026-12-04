/* Plain Rust `std` process for rkos: same userland slot as the other apps. */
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
