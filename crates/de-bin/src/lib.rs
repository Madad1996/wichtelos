//! The rkos desktop as a **userland process** (STRUCTURE.md phase C).
//!
//! The kernel only provides resources; this crate owns the desktop policy:
//!
//! | Resource | Source |
//! |---|---|
//! | framebuffer | `/dev/fb0` + `mmap`, geometry from `FBIOGET_VSCREENINFO` |
//! | input | `/dev/input0` (Linux evdev subset: key, pointer, button) |
//! | time | `clock_gettime(CLOCK_MONOTONIC/CLOCK_REALTIME)` |
//! | settings | `/disk/rkos/settings.conf` (fallback `/etc/rkos/settings.default.conf`) |
//!
//! [`process::DeProcess`] is the platform-independent part: it feeds
//! [`process::InputEvent`]s into the [`Desktop`](rkos_de::wm::Desktop) and calls
//! [`Desktop::render_present`](rkos_de::wm::Desktop::render_present) itself,
//! so the whole loop can be tested on the host with a mock [`process::Io`].
//! The syscall glue lives in `src/sys.rs` (only compiled for the binary).
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod clock;
pub mod input;
pub mod launcher;
pub mod process;
pub mod surface_server;

pub use clock::format_clock;
pub use input::{InputDecoder, RawEvent};
pub use launcher::LauncherEntry;
pub use process::{DeProcess, InputEvent, Io, WallClock};
