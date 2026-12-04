//! AArch64 CPU abstraction: system registers, the generic timer, minimal FDT
//! parsing and the exception vector table.
//!
//! No device access: exception reporting goes through [`rkos_log`], so this
//! crate builds and tests on the host (`aarch64`-only code behind `cfg`).
#![no_std]

use core::arch::asm;

pub mod fdt;
pub mod regs;
pub mod timer;
pub mod vectors;

pub use regs::{cntfrq, cntpct};
pub use regs::{current_el, disable_irqs, enable_irqs, halt, is_el1};
pub use timer::{now_ms, sleep_ms};
pub use vectors::{set_irq_handler, IrqHandler};

/// Enable the FP/SIMD unit at EL1 (CPACR_EL1.FPEN = 0b11).
///
/// LLVM may emit NEON for ordinary memset/memcpy; this must run before the
/// first such instruction.
pub fn enable_fp_simd() {
    let mut cpacr: u64;
    unsafe {
        asm!("mrs {}, cpacr_el1", out(reg) cpacr, options(nostack, nomem));
        cpacr |= 0b11 << 20;
        asm!("msr cpacr_el1, {}", "isb", in(reg) cpacr, options(nostack));
    }
}
