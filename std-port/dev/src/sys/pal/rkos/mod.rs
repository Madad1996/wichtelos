//! `std::sys::pal::rkos` shim. `fs` is included verbatim from the overlay
//! patch so the tested code is exactly the code that goes into `std`.

#[path = "../../../../../patches/std/sys/pal/rkos/fs/mod.rs"]
pub mod fs;
