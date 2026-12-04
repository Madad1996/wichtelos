//! ARM GICv2 driver (QEMU `virt`: distributor `0x0800_0000`, CPU interface
//! `0x0801_0000`).
//!
//! The kernel currently has no interrupt controller support, so everything is
//! polled. This driver provides the minimal GICv2 setup needed for the generic
//! timer interrupt:
//!
//! * [`init`] disables the distributor, clears all enables, gives the private
//!   interrupts a default priority and enables the distributor,
//! * [`set_priority`] / [`enable_irq`] configure one interrupt (the virtual
//!   timer is PPI 27; the physical timer, PPI 30, is available through the
//!   `timer-physical` feature),
//! * [`enable_cpu_interface`] enables the CPU interface and the priority mask,
//! * [`ack`] / [`eoi`] are called from the EL1 IRQ vector handler.
//!
//! All accesses use explicit 32-bit `ldr`/`str` assembly. This is deliberate:
//! an ordinary `write_volatile` compiled to an `AtomicU8`/`stxrb`
//! store-release would be an **exclusive access to Device memory**, which
//! Apple HVF reports as an exception (EC=0x00) while TCG tolerates it. The GIC
//! layer therefore never uses atomics, `write_volatile` byte stores or
//! read-modify-write atomics on MMIO; priorities are programmed as 32-bit
//! registers (four priority bytes per word). The GIC window is mapped as
//! Device-nGnRnE by the kernel MMU. The driver only touches the current
//! (boot) CPU; secondary cores are parked and do not take interrupts.
use core::arch::asm;

/// Distributor base on QEMU `virt`.
pub const GICD_BASE: usize = 0x0800_0000;
/// CPU interface base on QEMU `virt`.
pub const GICC_BASE: usize = 0x0801_0000;
/// Timer PPI used by the kernel (virtual `CNTV` by default).
#[cfg(not(feature = "timer-physical"))]
pub const TIMER_PPI: u32 = 27; // virtual timer, HVF/KVM-friendly
#[cfg(feature = "timer-physical")]
pub const TIMER_PPI: u32 = 30; // EL1 physical timer
/// EL1 physical timer PPI (`timer-physical`).
pub const TIMER_PHYSICAL_PPI: u32 = 30;
/// Virtual timer PPI (default).
pub const TIMER_VIRTUAL_PPI: u32 = 27;

// Distributor registers.
const GICD_CTLR: usize = 0x000;
const GICD_ISENABLER: usize = 0x100;
const GICD_ICENABLER: usize = 0x180;
const GICD_IPRIORITYR: usize = 0x400;

// CPU interface registers.
const GICC_CTLR: usize = 0x000;
const GICC_PMR: usize = 0x004;
const GICC_BPR: usize = 0x008;
const GICC_IAR: usize = 0x00c;
const GICC_EOIR: usize = 0x010;

/// Spurious interrupt id returned by `GICC_IAR`.
pub const SPURIOUS: u32 = 1023;

/// Default priority for private interrupts (lower value = higher priority).
const DEFAULT_PRIORITY: u8 = 0xa0;

/// Read one 32-bit GIC register with an explicit `ldr` (never an exclusive).
#[inline]
unsafe fn read32(base: usize, offset: usize) -> u32 {
    let value: u32;
    // SAFETY: the GIC windows are identity mapped as Device memory and the
    // callers only use documented register offsets.
    unsafe {
        asm!(
            "ldr {value:w}, [{address}]",
            value = out(reg) value,
            address = in(reg) (base + offset),
            options(nostack)
        );
    }
    value
}

/// Write one 32-bit GIC register with an explicit `str` (never `stxr*`).
#[inline]
unsafe fn write32(base: usize, offset: usize, value: u32) {
    // SAFETY: see `read32`.
    unsafe {
        asm!(
            "str {value:w}, [{address}]",
            value = in(reg) value,
            address = in(reg) (base + offset),
            options(nostack)
        );
    }
}

/// Disable the distributor and the CPU interface.
pub fn disable() {
    // SAFETY: documented GIC MMIO.
    unsafe {
        write32(GICD_BASE, GICD_CTLR, 0);
        write32(GICC_BASE, GICC_CTLR, 0);
    }
}

/// Bring the distributor into a known state.
///
/// Disables it, clears all interrupt enables, sets the private-interrupt
/// priorities and enables the distributor. The CPU interface is deliberately
/// *not* enabled here; call [`enable_cpu_interface`] after enabling the
/// individual interrupts.
pub fn init() {
    // SAFETY: documented GIC MMIO; the window is mapped by the kernel MMU.
    unsafe {
        // Disable while reprogramming.
        write32(GICD_BASE, GICD_CTLR, 0);
        write32(GICC_BASE, GICC_CTLR, 0);

        // Clear all enables (QEMU has 288 IRQs -> nine 32-bit registers).
        for index in 0..9 {
            write32(
                GICD_BASE,
                GICD_ICENABLER + index * core::mem::size_of::<u32>(),
                0xffff_ffff,
            );
        }

        // Default priority for the 32 private interrupts (PPIs/SGIs), written
        // as eight 32-bit words (four priority bytes each). No byte-wide MMIO.
        let default_word = (DEFAULT_PRIORITY as u32) * 0x0101_0101;
        for index in 0..8 {
            write32(
                GICD_BASE,
                GICD_IPRIORITYR + index * core::mem::size_of::<u32>(),
                default_word,
            );
        }

        // Priority mask: allow every priority; no sub-priority grouping.
        write32(GICC_BASE, GICC_PMR, 0xff);
        write32(GICC_BASE, GICC_BPR, 0);

        // Enable the distributor only; the CPU interface follows separately.
        write32(GICD_BASE, GICD_CTLR, 1);
    }
    rkos_log::logln!(
        "gic: GICv2 distributor {:#x}, cpu interface {:#x}, timer PPI {}",
        GICD_BASE,
        GICC_BASE,
        TIMER_PPI
    );
}

/// Enable the CPU interface and its priority mask.
pub fn enable_cpu_interface() {
    // SAFETY: documented GIC MMIO.
    unsafe {
        write32(GICC_BASE, GICC_PMR, 0xff);
        write32(GICC_BASE, GICC_BPR, 0);
        write32(GICC_BASE, GICC_CTLR, 1);
    }
}

/// Set the priority of `irq` (`0` highest, `255` lowest).
pub fn set_priority(irq: u32, priority: u8) {
    if irq >= 1020 {
        return;
    }
    // SAFETY: 32-bit priority register (four priority bytes). A normal
    // read-modify-write with explicit `ldr`/`str`, not an atomic.
    unsafe {
        let offset = GICD_IPRIORITYR + (irq as usize & !3);
        let shift = (irq as u32 & 3) * 8;
        let mut value = read32(GICD_BASE, offset);
        value = (value & !(0xffu32 << shift)) | ((priority as u32) << shift);
        write32(GICD_BASE, offset, value);
    }
}

/// Enable one interrupt in the distributor.
pub fn enable_irq(irq: u32) {
    if irq >= 1020 {
        return;
    }
    let register = GICD_ISENABLER + (irq as usize / 32) * core::mem::size_of::<u32>();
    let bit = 1u32 << (irq % 32);
    // SAFETY: documented write-1-to-set enable register.
    unsafe { write32(GICD_BASE, register, bit) };
}

/// Disable one interrupt in the distributor.
pub fn disable_irq(irq: u32) {
    if irq >= 1020 {
        return;
    }
    let register = GICD_ICENABLER + (irq as usize / 32) * core::mem::size_of::<u32>();
    let bit = 1u32 << (irq % 32);
    // SAFETY: documented write-1-to-clear enable register.
    unsafe { write32(GICD_BASE, register, bit) };
}

/// Acknowledge the highest-priority pending interrupt.
///
/// Returns the interrupt id (`1023` = spurious).
pub fn ack() -> u32 {
    // SAFETY: read-only acknowledge register.
    unsafe { read32(GICC_BASE, GICC_IAR) & 0x3ff }
}

/// Signal end of interrupt to the CPU interface.
pub fn eoi(irq: u32) {
    // SAFETY: documented end-of-interrupt register.
    unsafe { write32(GICC_BASE, GICC_EOIR, irq & 0x3ff) };
}
