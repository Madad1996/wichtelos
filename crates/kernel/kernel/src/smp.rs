//! Secondary-CPU handling.
//!
//! rkos has no SMP bring-up: only the boot CPU (MPIDR affinity 0) may run
//! kernel code. Firmware/PSCI can still start the other vCPUs, and on real
//! hardware (or QEMU with `-accel tcg,thread=multi` / HVF) they run in
//! parallel with whatever state they inherited. The kernel entry checks
//! `MPIDR_EL1` before it touches the stack, BSS, MMU or any other global
//! state and parks every secondary here.
//!
//! `RKOS_SECONDARY_MPIDR` lives in `.data` on purpose: a `.bss` flag would be
//! zeroed by the boot CPU's BSS clear, which races with the secondary's store.

/// MPIDR of the first secondary CPU that reached the kernel entry.
///
/// `u64::MAX` means "none seen". `#[no_mangle]` so the early boot assembly can
/// write it before Rust is usable.
#[no_mangle]
pub static mut RKOS_SECONDARY_MPIDR: u64 = u64::MAX;

/// Record `mpidr` as the first parked secondary (called from `_start` asm).
///
/// # Safety
/// Must only be called from the early boot path with a valid `mpidr`.
pub unsafe fn record_secondary(mpidr: u64) {
    // SAFETY: single 64-bit store to a static in `.data`; the boot CPU only
    // reads it after its BSS clear, and this runs before the MMU is touched.
    unsafe {
        core::ptr::write_volatile(core::ptr::addr_of_mut!(RKOS_SECONDARY_MPIDR), mpidr);
    }
}

/// `Some(mpidr)` if a secondary CPU reached the kernel entry and was parked.
pub fn secondary_mpidr() -> Option<u64> {
    // SAFETY: read-only volatile read of a word written exactly once before.
    let value = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(RKOS_SECONDARY_MPIDR)) };
    (value != u64::MAX).then_some(value)
}
