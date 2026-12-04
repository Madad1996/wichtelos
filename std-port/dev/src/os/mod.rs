//! Host stand-in for `std::os`: the real Unix extension traits plus a
//! virtual-descriptor `OwnedFd` so the PAL can be tested against the
//! `rkos-sys` mock.

pub use std::os::unix;

pub mod fd;
