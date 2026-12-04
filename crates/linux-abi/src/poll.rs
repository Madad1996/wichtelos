//! `poll(2)` constants shared by the syscall layer, the VFS and the runner.
//!
//! The numbers are the Linux/asm-generic values, so a musl or Rust program
//! sees the usual bits. `pollfd` is 8 bytes on aarch64:
//!
//! ```text
//! struct pollfd { int fd; short events; short revents; };
//! ```

/// There is data to read.
pub const POLLIN: u16 = 0x0001;
/// Urgent/exceptional data (also used by `select`'s except set).
pub const POLLPRI: u16 = 0x0002;
/// Writing is possible.
pub const POLLOUT: u16 = 0x0004;
/// Error condition (output only).
pub const POLLERR: u16 = 0x0008;
/// Hang-up (output only).
pub const POLLHUP: u16 = 0x0010;
/// Invalid descriptor (output only).
pub const POLLNVAL: u16 = 0x0020;
/// Normal data may be read (alias of [`POLLIN`]).
pub const POLLRDNORM: u16 = 0x0040;

/// Size of one `struct pollfd`.
pub const POLLFD_SIZE: usize = 8;

/// One `struct pollfd` as exchanged with user memory.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PollFd {
    /// Descriptor, negative to ignore.
    pub fd: i32,
    /// Requested events.
    pub events: i16,
    /// Returned events.
    pub revents: i16,
}

const _: () = assert!(core::mem::size_of::<PollFd>() == POLLFD_SIZE);
