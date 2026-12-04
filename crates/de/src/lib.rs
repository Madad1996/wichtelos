//! rkos desktop environment: a deliberately small window manager, taskbar and
//! drawn with `rkos-gfx` on the ramfb framebuffer. The apps themselves are
//! separate crates (`crates/apps/*`) that the kernel either links directly or
//! loads as ELF images from the initramfs.
//!
//! Everything here is platform independent (no MMIO, no firmware): the kernel
//! feeds [`Key`] events in and calls [`Desktop::render_present`], which owns
//! the double buffer and row-diff presentation (see `rkos-compositor`).
#![no_std]

extern crate alloc;

pub mod app;
pub mod cursor;
pub mod overlay;
pub mod symptom7;
pub mod system7;
pub mod ui;
pub mod wm;
pub mod wobble;

// The look lives in its own crate (`rkos-theme`), shared with the apps.
pub use rkos_theme as theme;

// Decoders/scaler live in `rkos-image` (no_std + alloc); re-exported so the
// process and the host tests use exactly the same types.
pub use rkos_image as image;

pub use app::{App, AppId, Rect};
pub use overlay::PerfOverlay;
pub use wm::{Desktop, WindowId};
