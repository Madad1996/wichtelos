//! System register access and CPU control helpers.
use core::arch::asm;

/// Halt the CPU forever with interrupts masked (`wfi` loop).
#[inline(never)]
pub fn halt() -> ! {
    disable_irqs();
    loop {
        // SAFETY: `wfi` is always valid at EL1.
        unsafe { asm!("wfi", options(nomem, nostack, preserves_flags)) };
    }
}

/// Mask all interrupts (sets DAIF.I/F/A).
#[inline]
pub fn disable_irqs() {
    // SAFETY: plain system register write.
    unsafe { asm!("msr daifset, #0xf", options(nomem, nostack, preserves_flags)) };
}

/// Unmask IRQ only (F bit cleared, I/A stay masked).
#[inline]
pub fn enable_irqs() {
    // SAFETY: plain system register write.
    unsafe { asm!("msr daifclr, #0x2", options(nomem, nostack, preserves_flags)) };
}

/// Current exception level (0..=3).
#[inline]
pub fn current_el() -> u8 {
    let el: u64;
    // SAFETY: read-only system register.
    unsafe { asm!("mrs {}, CurrentEL", out(reg) el, options(nomem, nostack, preserves_flags)) };
    ((el >> 2) & 0b11) as u8
}

/// `true` when running at EL1.
#[inline]
pub fn is_el1() -> bool {
    current_el() == 1
}

/// Read `CNTPCT_EL0` (generic timer counter).
#[inline]
pub fn cntpct() -> u64 {
    let v: u64;
    // SAFETY: read-only system register (EL0-accessible).
    unsafe { asm!("isb; mrs {}, CNTPCT_EL0", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

/// Read `CNTFRQ_EL0` (counter frequency in Hz).
#[inline]
pub fn cntfrq() -> u64 {
    let v: u64;
    // SAFETY: read-only system register (EL0-accessible).
    unsafe { asm!("mrs {}, CNTFRQ_EL0", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

/// `MPIDR_EL1`: CPU affinity (Aff2..Aff0 in bits 23:0).
#[inline]
pub fn mpidr() -> u64 {
    let v: u64;
    // SAFETY: read-only system register at EL1.
    unsafe { asm!("mrs {}, MPIDR_EL1", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}
