//! Software watchdog driven by the 100 Hz generic-timer interrupt.
//!
//! The desktop loop and the shell input paths store a heartbeat timestamp
//! ([`heartbeat`]). The timer IRQ (PPI 30) checks it once per tick: if the
//! timestamp is older than [`TIMEOUT_MS`], the kernel logs the hang, the
//! interrupted PC from the IRQ frame (the "hung task" hint) and resets the
//! machine through PSCI `SYSTEM_RESET`.
//!
//! This is what recovers from a firmware-less infinite loop (for example an
//! app that never returns to the desktop loop): without interrupts the kernel
//! could not even observe the hang.
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rkos_arch::vectors::ExceptionFrame;

use crate::{arch, drivers, kprintln, timer};

/// A heartbeat older than this is considered a hang.
pub const TIMEOUT_MS: u64 = 3_000;

/// PSCI `SYSTEM_RESET` (32-bit function id, HVC conduit on QEMU `virt`).
const PSCI_SYSTEM_RESET: u64 = 0x8400_0009;

static LAST_BEAT_MS: AtomicU64 = AtomicU64::new(0);
static ARMED: AtomicBool = AtomicBool::new(false);
static TRIGGERED: AtomicBool = AtomicBool::new(false);

/// Set up GICv2, the 100 Hz timer IRQ, register the IRQ dispatcher and unmask
/// IRQs. Must be called once, on the boot CPU, before the interactive
/// frontend starts.
pub fn start() {
    drivers::gic::init();
    drivers::gic::set_priority(drivers::gic::TIMER_PPI, 0x80);
    drivers::gic::enable_irq(drivers::gic::TIMER_PPI);
    drivers::gic::enable_cpu_interface();
    timer::init_irq(timer::DEFAULT_IRQ_HZ);
    arch::set_irq_handler(irq_dispatch);

    LAST_BEAT_MS.store(timer::now_ms(), Ordering::SeqCst);
    TRIGGERED.store(false, Ordering::SeqCst);
    ARMED.store(true, Ordering::SeqCst);
    arch::enable_irqs();
    kprintln!(
        "watchdog: {} Hz Timer-IRQ aktiv, Heartbeat-Timeout {} ms",
        timer::DEFAULT_IRQ_HZ,
        TIMEOUT_MS
    );
}

/// Record a heartbeat. Called from the desktop loop and the shell input poll;
/// a long-running command that never polls input/output stops the heartbeat
/// and is therefore caught by the watchdog.
#[inline]
pub fn heartbeat() {
    if ARMED.load(Ordering::Relaxed) {
        LAST_BEAT_MS.store(timer::now_ms(), Ordering::Relaxed);
    }
}

/// C-ABI IRQ dispatcher registered with `rkos-arch`.
fn irq_dispatch(frame: &ExceptionFrame) {
    let irq = drivers::gic::ack();
    if irq == drivers::gic::TIMER_PPI {
        timer::timer_tick();
        // Audio clock: the timer IRQ only bumps a counter; the desktop loop
        // mixes/pushes the actual chunks (no blocking MMIO in IRQ context).
        check(frame);
    } else if irq != drivers::gic::SPURIOUS {
        kprintln!("irq: unerwartet {} (elr={:#x})", irq, frame.elr);
    }
    if irq != drivers::gic::SPURIOUS {
        drivers::gic::eoi(irq);
    }
}

fn check(frame: &ExceptionFrame) {
    if !ARMED.load(Ordering::Relaxed) || TRIGGERED.load(Ordering::Relaxed) {
        return;
    }
    let now = timer::now_ms();
    let last = LAST_BEAT_MS.load(Ordering::Relaxed);
    let overdue = now.saturating_sub(last);
    if overdue > TIMEOUT_MS {
        trigger(overdue, frame);
    }
}

fn trigger(overdue: u64, frame: &ExceptionFrame) -> ! {
    if TRIGGERED.swap(true, Ordering::SeqCst) {
        // Another CPU/IRQ already triggered; keep the current core quiet.
        arch::halt()
    }
    arch::disable_irqs();
    let el = (frame.spsr >> 2) & 0b11;
    kprintln!("watchdog: haengt seit {} ms, reboot", overdue);
    kprintln!(
        "watchdog: hung_task pc={:#x} el={} vector={} (irq frame)",
        frame.elr,
        el,
        frame.vector
    );
    // Give the PL011 FIFO time to drain before the reset; IRQs are masked.
    timer::sleep_ms(100);
    psci_system_reset();
    kprintln!("watchdog: PSCI SYSTEM_RESET nicht unterstuetzt, halt");
    arch::halt()
}

pub fn psci_system_reset() {
    // SAFETY: PSCI SYSTEM_RESET has no return value. QEMU `virt` routes PSCI
    // through HVC; on a board with an SMC conduit this would need `smc #0`.
    unsafe {
        core::arch::asm!("hvc #0", in("x0") PSCI_SYSTEM_RESET, options(nostack));
    }
}

/// `watchdog-selftest`: enable IRQs, then block for 5 s without a heartbeat.
///
/// The timer IRQ must reset the machine after ~3 s. If it does not, the boot
/// stops here with a FAIL line instead of reaching the desktop.
pub fn selftest() -> ! {
    kprintln!("watchdog-selftest: blockiere 5000 ms ohne Heartbeat (IRQs aktiv) ...");
    timer::sleep_ms(5_000);
    kprintln!("watchdog-selftest: FAIL - kein Reboot innerhalb von 5000 ms");
    arch::halt()
}
