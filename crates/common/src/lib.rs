//! Shared ABI types between the rkos bootloader and kernel.
//!
//! This crate is `no_std` and dependency-free by design: it is compiled for both
//! the UEFI target (`aarch64-unknown-uefi`, bootloader) and the bare-metal target
//! (`aarch64-unknown-none`, kernel).
#![no_std]

pub mod bootinfo;
pub mod fb;
pub mod mmio;
pub mod x86;

pub use bootinfo::{BootInfo, MemoryEntry, MemoryKind, MemoryMap, MAGIC};

pub use bootinfo::FrameBuffer;
pub use fb::{FbFormat, FbInfo};
pub use x86::{X86BootInfo, X86_HEADER_SIZE, X86_MAGIC, X86_VERSION};
