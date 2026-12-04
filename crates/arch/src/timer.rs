//! ARMv8 generic timer helpers.
//!
//! [`now_ms`]/[`sleep_ms`] poll `CNTPCT_EL0`; [`init_irq`] additionally arms
//! the generic timer as a periodic 100 Hz interrupt source.
//!
//! By default this is the **virtual** timer (`CNTV_TVAL_EL0`/`CNTV_CTL_EL0`,
//! PPI 27). Apple HVF/Apple Virtualization does not allow EL1 access to the
//! physical timer (`CNTP_*`) and raises an unknown-reason exception on `msr
//! CNTP_CTL_EL0`, so the VM-friendly virtual timer is the default. On QEMU
//! TCG and bare metal `CNTVOFF_EL2` is zero, so it behaves identically. Build
//! with `--features timer-physical` to use `CNTP_*` / PPI 30 instead.
use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

use rkos_log::logln;

use crate::regs::{cntfrq, cntpct};

/// Counter frequency in Hz (0 if the firmware did not set it).
pub fn freq_hz() -> u64 {
    cntfrq()
}

/// Milliseconds since an unspecified, monotonic epoch (counter based).
pub fn now_ms() -> u64 {
    let f = freq_hz();
    if f == 0 {
        return 0;
    }
    (cntpct() as u128 * 1000 / f as u128) as u64
}

/// Busy-wait for `ms` milliseconds using the counter.
pub fn sleep_ms(ms: u64) {
    let start = now_ms();
    while now_ms().saturating_sub(start) < ms {
        core::hint::spin_loop();
    }
}

/// Timer PPI used by the GIC (must match `rkos_drivers::gic::TIMER_PPI`).
#[cfg(not(feature = "timer-physical"))]
pub const TIMER_PPI: u32 = 27; // virtual timer
#[cfg(feature = "timer-physical")]
pub const TIMER_PPI: u32 = 30; // EL1 physical timer

#[cfg(not(feature = "timer-physical"))]
const TIMER_NAME: &str = "CNTV";
#[cfg(feature = "timer-physical")]
const TIMER_NAME: &str = "CNTP";

/// Timer interrupt rate used by [`init_irq`].
pub const DEFAULT_IRQ_HZ: u64 = 100;

static IRQ_HZ: AtomicU64 = AtomicU64::new(0);
static IRQ_PERIOD: AtomicU64 = AtomicU64::new(0);
static IRQ_TICKS: AtomicU64 = AtomicU64::new(0);
static WAKE_DEADLINE_MS: AtomicU64 = AtomicU64::new(0);

/// Arm the generic timer (virtual by default) as a periodic interrupt at
/// `hz` Hz.
///
/// The caller must have configured the GIC (PPI [`TIMER_PPI`]) and enabled the
/// CPU interface; [`crate::regs::enable_irqs`] unmasks IRQs afterwards.
pub fn init_irq(hz: u64) {
    let frequency = freq_hz();
    if frequency == 0 || hz == 0 {
        return;
    }
    let period = (frequency / hz).max(1);
    IRQ_HZ.store(hz, Ordering::Relaxed);
    IRQ_PERIOD.store(period, Ordering::Relaxed);
    IRQ_TICKS.store(0, Ordering::Relaxed);
    disable_timer();
    arm_next();
    // SAFETY: ordering the timer programming.
    unsafe { asm!("isb", options(nostack)) };
    logln!(
        "timer: {} Hz IRQ (period {} ticks), {} PPI {}",
        hz,
        period,
        TIMER_NAME,
        TIMER_PPI
    );
}


#[inline]
fn disable_timer() {
    #[cfg(feature = "timer-physical")]
    unsafe {
        asm!("msr cntp_ctl_el0, {}", in(reg) 0u64, options(nostack));
    }
    #[cfg(not(feature = "timer-physical"))]
    unsafe {
        asm!("msr cntv_ctl_el0, {}", in(reg) 0u64, options(nostack));
    }
}

#[inline]
fn program_next(period: u64) {
    #[cfg(feature = "timer-physical")]
    unsafe {
        asm!("msr cntp_tval_el0, {}", in(reg) period, options(nostack));
        asm!("msr cntp_ctl_el0, {}", in(reg) 1u64, options(nostack));
    }
    #[cfg(not(feature = "timer-physical"))]
    unsafe {
        asm!("msr cntv_tval_el0, {}", in(reg) period, options(nostack));
        asm!("msr cntv_ctl_el0, {}", in(reg) 1u64, options(nostack));
    }
}

/// Called from the EL1 IRQ handler for every timer interrupt.
///
/// Reprograms the one-shot compare for the next period and logs a progress
/// line once per second, which is the visible proof that interrupts work.
pub fn set_wake_deadline(deadline_ms: Option<u64>) {
    WAKE_DEADLINE_MS.store(deadline_ms.unwrap_or(0), Ordering::Relaxed);
}

fn arm_next() {
    let period = IRQ_PERIOD.load(Ordering::Relaxed);
    if period == 0 { return; }
    let deadline = WAKE_DEADLINE_MS.load(Ordering::Relaxed);
    let mut ticks = period;
    if deadline != 0 {
        let now = now_ms();
        if deadline <= now {
            ticks = 1;
        } else {
            let freq = freq_hz().max(1);
            let until = ((deadline - now) * freq / 1000).max(1);
            ticks = until.min(period);
        }
    }
    program_next(ticks);
}

pub fn timer_tick() {
    let period = IRQ_PERIOD.load(Ordering::Relaxed);
    let hz = IRQ_HZ.load(Ordering::Relaxed);
    if period == 0 || hz == 0 {
        return;
    }
    arm_next();
    let ticks = IRQ_TICKS.fetch_add(1, Ordering::Relaxed) + 1;
    if ticks % hz == 0 {
        logln!("irq: {} ticks ({} Hz timer)", ticks, hz);
    }
}

/// Number of timer interrupts handled so far.
pub fn irq_ticks() -> u64 {
    IRQ_TICKS.load(Ordering::Relaxed)
}

/// Print a one-line timer report (used during bring-up).
pub fn report() {
    logln!("timer: {} Hz ({} MHz)", freq_hz(), freq_hz() / 1_000_000);
}
