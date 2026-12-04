//! ARM PL031 real-time clock (QEMU `virt`: `0x0901_0000`).
//!
//! The PL031 exposes a 32-bit seconds counter since the Unix epoch. QEMU
//! initialises it from the host clock; [`Pl031::init`] probes the PrimeCell
//! peripheral ID and returns `None` on a platform without the RTC (no panic).
//!
//! All accesses are 32-bit volatile MMIO reads/writes. The driver deliberately
//! uses no atomics/exclusive accesses, matching the GIC policy for Device
//! memory.
use core::ptr;

/// PL031 base on QEMU `virt`.
pub const PL031_BASE: usize = 0x0901_0000;

const RTC_DR: usize = 0x000;
const RTC_LR: usize = 0x008;
const RTC_CR: usize = 0x00c;
const RTC_PERIPHID0: usize = 0xfe0;
const RTC_CELLID0: usize = 0xff0;

/// PeriphID0 (device ID) of the PL031.
const PL031_PERIPHID0: u32 = 0x31;
/// CellID0 (PrimeCell ID) of the PL031 - this is the `0x0d` from the TRM.
const PL031_CELLID0: u32 = 0x0d;

#[inline]
unsafe fn read32(base: usize, offset: usize) -> u32 {
    // SAFETY: the RTC window is identity mapped as Device memory and the
    // callers only use documented register offsets.
    unsafe { ptr::read_volatile((base + offset) as *const u32) }
}

#[inline]
unsafe fn write32(base: usize, offset: usize, value: u32) {
    // SAFETY: see `read32`.
    unsafe { ptr::write_volatile((base + offset) as *mut u32, value) }
}

/// PL031 RTC instance.
#[derive(Clone, Copy)]
pub struct Pl031 {
    base: usize,
}

impl Pl031 {
    /// Probe the PL031 at [`PL031_BASE`].
    ///
    /// Returns `None` when the peripheral ID does not match (platform without
    /// a PL031). Enables the RTC on success.
    pub fn init() -> Option<Self> {
        // SAFETY: the RTC window is mapped by the kernel MMU.
        let periph_id = unsafe { read32(PL031_BASE, RTC_PERIPHID0) };
        let cell_id = unsafe { read32(PL031_BASE, RTC_CELLID0) };
        if periph_id & 0xff != PL031_PERIPHID0 || cell_id & 0xff != PL031_CELLID0 {
            return None;
        }
        // Enable the RTC (CR bit 0 = RTCEN).
        // SAFETY: documented control register.
        unsafe { write32(PL031_BASE, RTC_CR, 1) };
        Some(Self { base: PL031_BASE })
    }

    /// MMIO base of this RTC.
    pub fn base(&self) -> usize {
        self.base
    }

    /// Seconds since the Unix epoch (Data register).
    pub fn read_epoch(&self) -> u64 {
        // SAFETY: documented data register.
        unsafe { read32(self.base, RTC_DR) as u64 }
    }

    /// Set the RTC seconds counter (Load register). Returns `true` when the
    /// value reads back unchanged.
    pub fn set_epoch(&mut self, epoch: u64) -> bool {
        let value = epoch as u32;
        // SAFETY: documented load register; the PL031 applies it immediately.
        unsafe { write32(self.base, RTC_LR, value) };
        self.read_epoch() == value as u64
    }

    /// Peripheral ID byte (diagnostics, `0x31` on the PL031).
    pub fn periph_id(&self) -> u32 {
        // SAFETY: documented ID register.
        unsafe { read32(self.base, RTC_PERIPHID0) }
    }

    /// PrimeCell/Cell ID byte (diagnostics, `0x0d` on the PL031).
    pub fn cell_id(&self) -> u32 {
        // SAFETY: documented ID register.
        unsafe { read32(self.base, RTC_CELLID0) }
    }
}
