/* rkos app binary: fixed-load ET_EXEC image, no PIE, no relocations.
 *
 * Every app gets its own 16 MiB window:
 *   terminal 0x5000_0000, sysinfo 0x5010_0000, settings 0x5040_0000
 * The kernel maps that window RWX and copies the PT_LOAD segments in place.
 * The ELF entry is the ABI export itself; no _start/stack setup is needed
 * because the kernel calls rkos_app_exports() on the kernel stack.
 */
ENTRY(rkos_app_exports)

SECTIONS
{
    . = 0x50400000;
    __app_start = .;

    .text : ALIGN(4096) {
        KEEP(*(.text.rkos_app_exports))
        *(.text .text.*)
    }

    .rodata : ALIGN(4096) {
        *(.rodata .rodata.*)
    }

    .data : ALIGN(4096) {
        *(.data.rel.ro*)
        *(.data .data.*)
        *(.got .got.*)
        *(.got.plt)
        *(.init_array*)
        *(.fini_array*)
    }

    .bss (NOLOAD) : ALIGN(4096) {
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        __bss_end = .;
    }

    . = ALIGN(4096);
    __app_end = .;

    /DISCARD/ : {
        *(.comment)
        *(.note*)
        *(.eh_frame*)
        *(.ARM.exidx*)
        *(.ARM.extab*)
    }
}
