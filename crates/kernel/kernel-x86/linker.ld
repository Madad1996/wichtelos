/* rkos x86_64 kernel linker script (M1).
 *
 * The kernel is linked at physical address 0x0010_0000 (1 MiB), the classic
 * low-memory load address. The UEFI loader copies every PT_LOAD segment to its
 * p_paddr, so the load address and the virtual address are identical; the
 * kernel only enables an identity mapping for M1.
 *
 * The stack lives at the end of .bss (NOLOAD), so the loader's normal
 * segment copy/zeroing also gives us a fresh stack.
 */
OUTPUT_FORMAT(elf64-x86-64)
ENTRY(_start)

SECTIONS
{
    . = 0x00100000;
    __kernel_start = .;

    .text : ALIGN(4096) {
        KEEP(*(.text.boot))
        *(.text .text.*)
    }

    .rodata : ALIGN(4096) {
        *(.rodata .rodata.*)
    }

    .data : ALIGN(4096) {
        *(.data .data.*)
        *(.got .got.*)
    }

    .bss (NOLOAD) : ALIGN(4096) {
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(16);
        __stack_bottom = .;
        . += 0x10000;              /* 64 KiB kernel stack */
        __stack_top = .;
        . = ALIGN(4096);
        __bss_end = .;
    }

    . = ALIGN(4096);
    __kernel_end = .;

    /DISCARD/ : {
        *(.eh_frame .eh_frame_hdr)
        *(.comment)
    }
}
