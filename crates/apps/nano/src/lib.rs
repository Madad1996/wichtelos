//! rkos editor app: a nano-like text editor ported from NanoRust.
//!
//! The editing model ([`doc`]), the nano key bindings ([`keymap`]) and the
//! cell-grid renderer ([`screen`]) are platform independent and unit-tested on
//! the host. [`app::NanoApp`] wires them to the desktop app ABI: drawing goes
//! through `rkos-gfx`, input arrives as `rkos_terminal::Key`, and files are
//! read/written through the kernel mount table (see [`fileio`]).
//!
//! NanoRust is MIT licensed; see `LICENSE-NANORUST` and `THIRD_PARTY.md`.
#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod app;
pub mod doc;
pub mod fileio;
pub mod keymap;
pub mod screen;

pub use app::NanoApp;
pub use doc::Document;
pub use keymap::{Action, NanoKey};
pub use screen::View;
