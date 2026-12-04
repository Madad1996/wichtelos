//! Client side of the rkos mini surface protocol (`docs/SURFACE.md`).
//!
//! The crate is `no_std` + `alloc` and has no kernel dependencies. It owns the
//! wire format, the double-buffered shared-memory surface, damage tracking and
//! the event state machine. A [`Transport`] supplies the OS resources: the
//! host tests use an in-memory mock server, userland uses the Linux-ABI
//! `UnixTransport` on AArch64.
#![no_std]
#![allow(clippy::cast_possible_truncation)]

extern crate alloc;

pub mod buffer;
pub mod client;
pub mod transport;
pub mod wire;

#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub mod unix;

pub use buffer::SurfaceBuffer;
pub use client::{Client, SurfaceConfig};
pub use transport::{Error, Fd, Shm, Transport};
pub use wire::{Event, PointerKind};

#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub use unix::{connect, UnixTransport};
