//! `OpenOptions` -> Linux `openat(2)` flags.
//!
//! The boolean logic is a direct port of `std/sys/fs/unix.rs` so the same
//! `InvalidInput` diagnostics apply on rkos; only the flag constants come from
//! the local [`super::consts`] module (no `libc`).

use crate::io;

use super::consts::*;

/// Platform-specific open options, mirrored from the Unix PAL.
#[derive(Clone, Debug)]
pub struct OpenOptions {
    pub(super) read: bool,
    pub(super) write: bool,
    pub(super) append: bool,
    pub(super) truncate: bool,
    pub(super) create: bool,
    pub(super) create_new: bool,
    pub(crate) nofollow: bool,
    pub(super) nonblocking: bool,
    pub(super) custom_flags: i32,
    pub(super) mode: u32,
}

impl OpenOptions {
    pub fn new() -> OpenOptions {
        OpenOptions {
            read: false,
            write: false,
            append: false,
            truncate: false,
            create: false,
            create_new: false,
            nofollow: false,
            nonblocking: false,
            custom_flags: 0,
            mode: 0o666,
        }
    }

    pub fn read(&mut self, read: bool) {
        self.read = read;
    }
    pub fn write(&mut self, write: bool) {
        self.write = write;
    }
    pub fn append(&mut self, append: bool) {
        self.append = append;
    }
    pub fn truncate(&mut self, truncate: bool) {
        self.truncate = truncate;
    }
    pub fn create(&mut self, create: bool) {
        self.create = create;
    }
    pub fn create_new(&mut self, create_new: bool) {
        self.create_new = create_new;
    }
    pub fn nofollow(&mut self, nofollow: bool) {
        self.nofollow = nofollow;
    }
    pub fn nonblocking(&mut self, nonblocking: bool) {
        self.nonblocking = nonblocking;
    }
    pub fn custom_flags(&mut self, flags: i32) {
        self.custom_flags = flags;
    }
    pub fn mode(&mut self, mode: u32) {
        self.mode = mode;
    }

    fn get_access_mode(&self) -> io::Result<u32> {
        match (self.read, self.write, self.append) {
            (true, false, false) => Ok(O_RDONLY),
            (false, true, false) => Ok(O_WRONLY),
            (true, true, false) => Ok(O_RDWR),
            (false, _, true) => Ok(O_WRONLY | O_APPEND),
            (true, _, true) => Ok(O_RDWR | O_APPEND),
            (false, false, false) => {
                if self.create || self.create_new || self.truncate {
                    Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "creating or truncating a file requires write or append access",
                    ))
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "must specify at least one of read, write, or append access",
                    ))
                }
            }
        }
    }

    fn get_creation_mode(&self) -> io::Result<u32> {
        match (self.write, self.append) {
            (true, false) => {}
            (false, false) => {
                if self.truncate || self.create || self.create_new {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "creating or truncating a file requires write or append access",
                    ));
                }
            }
            (_, true) => {
                if self.truncate && !self.create_new {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "append and truncate cannot both be enabled",
                    ));
                }
            }
        }

        Ok(match (self.create, self.truncate, self.create_new) {
            (false, false, false) => 0,
            (true, false, false) => O_CREAT,
            (false, true, false) => O_TRUNC,
            (true, true, false) => O_CREAT | O_TRUNC,
            (_, _, true) => O_CREAT | O_EXCL,
        })
    }

    /// The final `openat` flag word (`O_CLOEXEC` included).
    pub fn open_flags(&self) -> io::Result<u32> {
        let mut flags = self.get_access_mode()?
            | self.get_creation_mode()?
            | (self.custom_flags as u32 & !O_ACCMODE);
        if self.nofollow {
            flags |= O_NOFOLLOW;
        }
        if self.nonblocking {
            flags |= O_NONBLOCK;
        }
        Ok(flags | O_CLOEXEC)
    }
}

impl Default for OpenOptions {
    fn default() -> Self {
        Self::new()
    }
}
