//! Early boot: stack setup, BSS clearing, jump to Rust `kmain`.
//!
//! This is the very first code that runs on the bare metal (after the bootloader
//! hands over with the MMU off, at EL1, interrupts masked).
use core::arch::global_asm;

global_asm!(
    r#"
.section .text.boot, "ax"
.global _start
.type _start, %function
_start:
    msr daifset, #0xf
    /* Only the boot CPU (MPIDR affinity 0) may touch kernel state. Firmware
       or PSCI may start the other vCPUs; they arrive here with a foreign
       stack/MMU and would corrupt BSS, heap and process tables. Check the
       affinity before setting up the stack -- a secondary must not even
       share __stack_top. */
    mrs x4, mpidr_el1
    and x4, x4, #0xffffff // LAYERING-ALLOW: MPIDR affinity mask, not a colour
    cbnz x4, 8f
    dsb sy
    isb
    ldr x1, =__stack_top
    mov sp, x1
    ldr x1, =__bss_start
    ldr x2, =__bss_end
1:  cmp x1, x2
    b.hs 2f
    str xzr, [x1], #8
    b 1b
2:
    /* Install the exception vector table before entering Rust. */
    ldr x1, =rkos_vectors
    msr vbar_el1, x1
    isb
    b kmain

8:  /* Secondary CPU: record its MPIDR (for the boot log), then park forever
       without touching the stack, BSS, MMU or VBAR. */
    ldr x5, =RKOS_SECONDARY_MPIDR
    str x4, [x5]
    dsb sy
9:  wfe
    b 9b

.global rkos_halt
.type rkos_halt, %function
rkos_halt:
    msr daifset, #0xf
1:  wfi
    b 1b
.size rkos_halt, . - rkos_halt
"#
);

core::arch::global_asm!(
    r#"
.section .bss
.align 12
__stack_bottom:
    .space 65536
__stack_top:
"#
);
