//! rkos mini-surface protocol (docs/SURFACE.md).
//!
//! `de.elf` is the compositor; apps connect over AF_UNIX `SOCK_SEQPACKET`,
//! create surfaces backed by `memfd` shared memory and send damage/commit.
//! This crate is the platform-independent core:
//!
//! * [`wire`] - the 8-byte header and all C->S/S->C messages,
//! * [`registry`] - surfaces, buffers and validation (duplicate ids, stride,
//!   buffer bounds, damage clipping),
//! * [`blit`] - copying a damaged surface region into the desktop framebuffer,
//! * [`route`] - pointer/keyboard routing against the compositor's placements,
//! * [`client`] - the client-side `Surface` API
//!   (`connect`/`create`/`attach`/`damage`/`commit`/`poll_event`) over a
//!   [`client::Transport`] so Scribe/Daedalus can build apps on it and the
//!   tests can run without a kernel.
//!
//! The AF_UNIX/`SCM_RIGHTS`/`poll` glue lives in the compositor binary
//! (`crates/de-bin`), which implements [`client::Transport`] for the socket.
#![no_std]

extern crate alloc;

pub mod blit;
pub mod client;
pub mod registry;
pub mod route;
pub mod wire;

pub use blit::blit_damage;
pub use client::{Surface, Transport};
pub use registry::{Buffer, Registry, SurfaceId, SurfaceInfo};
pub use wire::{Event, Message, ParseError, Rect};
