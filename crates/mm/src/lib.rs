//! rkos memory management.
//!
//! - [`mmu`]: 4-Level-Page-Tables, identity map + high-half alias, RAM-Erkennung
//! - [`heap`]: globaler Kernel-Allokator (8 MiB, linked list)
#![no_std]

extern crate alloc;

pub mod heap;
pub mod mmu;

pub use heap::{init as heap_init, stats as heap_stats, Stats as HeapStats};
pub use mmu::{ram_end, ram_len, RAM_BASE};
