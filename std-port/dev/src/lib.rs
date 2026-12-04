//! Host-side harness that makes `std/sys/pal/rkos/fs` compile outside libstd.
//!
//! The PAL sources only use paths that also exist inside libstd:
//!
//! * `crate::io`, `crate::ffi`, `crate::path`, `crate::os::fd`,
//!   `crate::sys::fd::FileDesc`, `crate::sys::time::SystemTime`,
//!   `crate::sys::helpers::run_path_with_cstr`
//! * `rkos_sys::{fs, abi, errno, nr}` (a normal dependency in the real
//!   build-std tree as well).
//!
//! This crate mirrors those modules at the same paths and provides a minimal
//! `FileDesc`/`SystemTime`/`run_path_with_cstr`. On x86_64 `rkos-sys` sends
//! every syscall through [`rkos_sys::syscall::mock`], which [`mock`]
//! implements on top of the host filesystem (see `tests/`).
#![allow(dead_code)]
#![feature(
    borrowed_buf_init,
    core_io_borrowed_buf,
    io_error_inprogress,
    io_error_input_output_error,
    io_error_more,
    io_error_too_many_open_files,
    io_error_uncategorized,
    read_buf
)]

pub use std::fs;
pub use std::{cmp, error, ffi, fmt, io, mem, num, path, ptr, string, sync, time, vec};

pub mod mock;
pub mod os;
pub mod sys;
