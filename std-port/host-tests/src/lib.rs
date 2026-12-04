//! Host-side tests for the pure parts of the rkos std PAL.
//!
//! The PAL source files under `../../patches/std/sys/pal/rkos/` are included
//! verbatim via `#[path]`. That keeps the tested code identical to the code
//! that is compiled into `std` — no copies that drift apart.
//!
//! Run with:
//!
//! ```text
//! cd std-port/host-tests && cargo test
//! ```

#[path = "../../patches/std/sys/pal/rkos/net/sockaddr.rs"]
pub mod sockaddr;

// --- std-time (Phase D): time / process / random / pipe ---------------------

// Minimal in-crate aliases so the PAL files can be included verbatim. The
// files use `crate::io`/`crate::ffi`/... which map to the standard modules
// when compiled inside `std`; here they map to the host `std`.
pub mod collections {
    pub use std::collections::*;
}
pub mod ffi {
    pub use std::ffi::*;
}
pub mod io {
    pub use std::io::*;
}
pub mod vec {
    pub use std::vec::*;
}
pub mod string {
    pub use std::string::*;
}

#[path = "../../patches/std/sys/pal/rkos/time/conv.rs"]
pub mod time_conv;

#[path = "../../patches/std/sys/pal/rkos/process/cmd_build.rs"]
pub mod cmd_build;

#[path = "../../patches/std/sys/pal/rkos/random.rs"]
pub mod random;

#[path = "../../patches/std/sys/pipe/rkos.rs"]
pub mod pipe;

#[path = "../../patches/std/sys/pal/rkos/net/dns.rs"]
pub mod dns;

#[path = "../../patches/std/sys/pal/rkos/net/hosts.rs"]
pub mod hosts;

#[path = "../../patches/std/sys/pal/rkos/termios/abi.rs"]
pub mod termios_abi;


/// Serialises the mock syscall dispatcher across test modules (it is global).
#[cfg(test)]
pub static MOCK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
