/* Freestanding terminal.elf (EL0 process). The EL0 loader maps ET_EXEC at the
 * link address; de.elf uses 0x6000_0000 as the provisional userland slot. */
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
