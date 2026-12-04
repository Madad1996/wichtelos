//! `IsTerminal` for rkos.
//!
//! `std::os::fd::AsFd` does not exist on rkos (the target family is not
//! `unix`), so the stdio types and `File` are mapped through the small
//! [`AsRkosFd`] trait instead. `isatty(3)` semantics are implemented by
//! `ioctl(fd, TCGETS)` in `pal/rkos/termios.rs`.

use crate::sys::pal::rkos::termios::{self, AsRkosFd};

pub fn is_terminal<T: AsRkosFd>(fd: &T) -> bool {
    termios::isatty(fd.rkos_fd())
}

// The rkos standard streams are always fds 0/1/2 (see `pal/rkos/stdio.rs`).
impl AsRkosFd for crate::io::Stdin {
    fn rkos_fd(&self) -> i32 {
        0
    }
}

impl AsRkosFd for crate::io::Stdout {
    fn rkos_fd(&self) -> i32 {
        1
    }
}

impl AsRkosFd for crate::io::Stderr {
    fn rkos_fd(&self) -> i32 {
        2
    }
}

impl AsRkosFd for crate::io::StdinLock<'_> {
    fn rkos_fd(&self) -> i32 {
        0
    }
}

impl AsRkosFd for crate::io::StdoutLock<'_> {
    fn rkos_fd(&self) -> i32 {
        1
    }
}

impl AsRkosFd for crate::io::StderrLock<'_> {
    fn rkos_fd(&self) -> i32 {
        2
    }
}

// `File` is owned by the fs PAL (`sys/fs`); its platform `File` exposes the
// descriptor as `pub(crate) fn fd()`.
impl AsRkosFd for crate::fs::File {
    fn rkos_fd(&self) -> i32 {
        use crate::sys::AsInner;
        self.as_inner().fd()
    }
}
