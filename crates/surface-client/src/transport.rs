//! OS resources used by the surface client.
//!
//! The protocol itself is transport independent: host tests plug in a mock,
//! the AArch64 userland backend uses AF_UNIX + `memfd_create`/`mmap`.

use crate::wire::FORMAT_XRGB8888;

/// File descriptor in the Linux sense.
pub type Fd = i32;

/// One shared-memory buffer handed to the compositor.
#[derive(Clone, Copy, Debug)]
pub struct Shm {
    /// Start of the mapping.
    pub ptr: *mut u8,
    /// Length in bytes.
    pub len: usize,
    /// Backing fd (sent with `ATTACH`).
    pub fd: Fd,
    /// Pixel format (currently always XRGB8888).
    pub format: u32,
}

impl Shm {
    pub const fn new(ptr: *mut u8, len: usize, fd: Fd) -> Self {
        Self {
            ptr,
            len,
            fd,
            format: FORMAT_XRGB8888,
        }
    }
}

/// Errors from the transport/protocol layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum Error {
    /// The peer closed the connection or `EPIPE`.
    Closed = 1,
    /// A syscall or buffer allocation failed.
    Io = 2,
    /// Malformed message.
    Protocol = 3,
    /// The operation is not supported by this backend.
    Unsupported = 4,
    /// No surface was created yet.
    NoSurface = 5,
}

/// Byte transport plus shared-memory allocation.
pub trait Transport {
    /// Send one whole message; `fd` is passed via SCM_RIGHTS when `Some`.
    fn send(&mut self, bytes: &[u8], fd: Option<Fd>) -> Result<(), Error>;

    /// Receive one message (non-blocking as far as the backend supports it).
    ///
    /// Returns `Ok(None)` when no complete message is available.
    fn recv(&mut self, buffer: &mut [u8]) -> Result<Option<(usize, Option<Fd>)>, Error>;

    /// Allocate a shared buffer of `len` bytes.
    fn create_shm(&mut self, len: usize) -> Result<Shm, Error>;

    /// Release a buffer (unmap + close fd). Default: close the fd only.
    fn release_shm(&mut self, shm: Shm) {
        let _ = shm;
    }

    /// Switch the transport back to blocking reads (optional).
    ///
    /// Animated apps pair this with a blocking event wait so the compositor's
    /// `FRAME_DONE` paces their frame loop.
    fn set_blocking(&mut self) -> Result<(), Error> {
        Ok(())
    }

    /// Switch the transport to non-blocking polling (optional).
    fn set_nonblocking(&mut self) -> Result<(), Error> {
        Ok(())
    }
}

impl Transport for alloc::boxed::Box<dyn Transport> {
    fn send(&mut self, bytes: &[u8], fd: Option<Fd>) -> Result<(), Error> {
        (**self).send(bytes, fd)
    }

    fn recv(&mut self, buffer: &mut [u8]) -> Result<Option<(usize, Option<Fd>)>, Error> {
        (**self).recv(buffer)
    }

    fn create_shm(&mut self, len: usize) -> Result<Shm, Error> {
        (**self).create_shm(len)
    }

    fn release_shm(&mut self, shm: Shm) {
        (**self).release_shm(shm)
    }

    fn set_blocking(&mut self) -> Result<(), Error> {
        (**self).set_blocking()
    }

    fn set_nonblocking(&mut self) -> Result<(), Error> {
        (**self).set_nonblocking()
    }
}
