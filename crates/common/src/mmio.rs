//! Minimal, poison-free typed MMIO accessors.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{compiler_fence, Ordering};

/// A typed, volatile register window.
#[derive(Clone, Copy)]
pub struct Mmio<T> {
    base: usize,
    _marker: core::marker::PhantomData<T>,
}

impl<T> Mmio<T> {
    /// # Safety
    /// `base` must point to a valid, exclusively owned MMIO region of type `T`.
    pub const unsafe fn new(base: usize) -> Self {
        Self {
            base,
            _marker: core::marker::PhantomData,
        }
    }

    pub const fn base(&self) -> usize {
        self.base
    }

    pub const fn addr(&self, offset: usize) -> usize {
        self.base + offset
    }

    /// # Safety
    /// `offset` must be within the region and the access must be valid.
    pub unsafe fn read(&self, offset: usize) -> T {
        compiler_fence(Ordering::SeqCst);
        read_volatile((self.base + offset) as *const T)
    }

    /// # Safety
    /// `offset` must be within the region and the access must be valid.
    pub unsafe fn write(&self, offset: usize, value: T) {
        compiler_fence(Ordering::SeqCst);
        write_volatile((self.base + offset) as *mut T, value);
        compiler_fence(Ordering::SeqCst);
    }
}

/// Create an `Mmio<u32>` register window.
///
/// # Safety
/// The address must be a valid 32-bit MMIO register.
pub const unsafe fn reg32(base: usize) -> Mmio<u32> {
    Mmio::new(base)
}

/// Create an `Mmio<u8>` register window.
///
/// # Safety
/// The address must be a valid 8-bit MMIO register.
pub const unsafe fn reg8(base: usize) -> Mmio<u8> {
    Mmio::new(base)
}

/// Spin until the condition holds (with a bounded fallback).
#[inline]
pub fn spin_until<F: FnMut() -> bool>(mut f: F, max_iterations: u32) -> bool {
    for _ in 0..max_iterations {
        if f() {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}
