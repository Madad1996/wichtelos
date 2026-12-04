/* Freestanding `de.elf` layout (phase C).
 *
 * The EL0 loader maps ET_EXEC images at their link address. 0x6000_0000 is the
 * provisional desktop slot (apps use 0x5000_0000..); the final address follows
 * Frontier/Vulcan's /init exec convention.
 */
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
