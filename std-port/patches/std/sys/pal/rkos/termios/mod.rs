//! Terminal support for rkos: `isatty`, `tcgetattr`/`tcsetattr` and
//! `TIOCGWINSZ`.
//!
//! The kernel exposes the Linux `TCGETS`/`TCSETS*`/`TIOCGWINSZ` ioctls on the
//! console (`crates/vfs/src/tty.rs`). This module wraps them for the std PAL:
//!
//! * [`isatty`] probes with `TCGETS` — the same test libc uses. `ENOTTY`
//!   means "not a terminal"; any other error is treated as "no TTY" as well,
//!   matching `isatty(3)` semantics.
//! * [`tcgetattr`]/[`tcsetattr`] read and write the 36-byte `struct termios`.
//!   The kernel stores the flags verbatim but always runs the console in
//!   canonical mode with echo (`crates/vfs/src/tty.rs`); apps that only toggle
//!   `ECHO`/`ICANON` get the expected `TCGETS` readback, but the line
//!   discipline itself does not change until the kernel implements it.
//! * [`winsize`] returns the surface window size; when the ioctl is not
//!   available (or reports 0x0) the 80x24 fallback is used.
//!
//! No `libc`/`AsFd` is involved: the rkos target does not provide
//! `std::os::fd`. PAL call sites pass a raw fd, or implement [`AsRkosFd`] for
//! their stdio types.

pub mod abi;

pub use abi::{
    Termios, WinSize, ICANON, ICRNL, ISIG, IXON, ECHO, ECHOE, ECHOK, ONLCR, OPOST, TCSADRAIN,
    TCSAFLUSH, TCSANOW, VEOF, VERASE, VINTR, VMIN, VTIME,
};

use rkos_sys::errno::Errno;
use rkos_sys::fs;

/// `TCGETS` (asm-generic / arm64).
pub const TCGETS: u32 = 0x5401;
/// `TCSETS`: change termios immediately.
pub const TCSETS: u32 = 0x5402;
/// `TCSETSW`: change after draining output.
pub const TCSETSW: u32 = 0x5403;
/// `TCSETSF`: change after draining output and flushing input.
pub const TCSETSF: u32 = 0x5404;
/// `TIOCGWINSZ`.
pub const TIOCGWINSZ: u32 = 0x5413;

/// Types that can name their rkos file descriptor.
///
/// `std::os::fd::AsFd` does not exist on rkos, so the stdio types implement
/// this small trait instead and [`is_terminal`] uses it.
pub trait AsRkosFd {
    /// The raw file descriptor.
    fn rkos_fd(&self) -> i32;
}

impl AsRkosFd for i32 {
    fn rkos_fd(&self) -> i32 {
        *self
    }
}

fn errno_to_io(errno: Errno) -> crate::io::Error {
    crate::io::Error::from_raw_os_error(errno.raw())
}

/// `isatty(fd)`: `true` when `TCGETS` succeeds.
pub fn isatty(fd: i32) -> bool {
    let mut raw = [0u8; abi::TERMIOS_SIZE];
    fs::ioctl(fd, TCGETS, raw.as_mut_ptr() as usize).is_ok()
}

/// `isatty` for stdio wrapper types.
pub fn is_terminal<T: AsRkosFd>(fd: &T) -> bool {
    isatty(fd.rkos_fd())
}

/// `tcgetattr(fd)`.
pub fn tcgetattr(fd: i32) -> crate::io::Result<Termios> {
    let mut raw = [0u8; abi::TERMIOS_SIZE];
    fs::ioctl(fd, TCGETS, raw.as_mut_ptr() as usize).map_err(errno_to_io)?;
    Ok(Termios::from_bytes(&raw))
}

/// `tcsetattr(fd, action, &termios)`.
///
/// `action` selects `TCSETS` ([`TCSANOW`]), `TCSETSW` ([`TCSADRAIN`]) or
/// `TCSETSF` ([`TCSAFLUSH`]).
pub fn tcsetattr(fd: i32, action: i32, termios: &Termios) -> crate::io::Result<()> {
    let request = match action {
        TCSANOW => TCSETS,
        TCSADRAIN => TCSETSW,
        TCSAFLUSH => TCSETSF,
        _ => {
            return Err(crate::io::Error::from_raw_os_error(
                Errno::EINVAL.raw(),
            ))
        }
    };
    let mut raw = termios.to_bytes();
    fs::ioctl(fd, request, raw.as_mut_ptr() as usize).map_err(errno_to_io)?;
    Ok(())
}

/// `ioctl(fd, TIOCGWINSZ)`.
pub fn winsize(fd: i32) -> crate::io::Result<WinSize> {
    let mut raw = [0u8; abi::WINSIZE_SIZE];
    fs::ioctl(fd, TIOCGWINSZ, raw.as_mut_ptr() as usize).map_err(errno_to_io)?;
    Ok(WinSize::from_bytes(&raw))
}

/// Window size with the 80x24 fallback.
///
/// A terminal that reports 0x0 (or a kernel without `TIOCGWINSZ`) yields
/// [`WinSize::DEFAULT`]. This is what the std PAL uses for formatting code
/// that only needs an approximate terminal size.
pub fn winsize_or_default(fd: i32) -> WinSize {
    winsize(fd).map(WinSize::or_default).unwrap_or(WinSize::DEFAULT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_numbers_match_linux() {
        assert_eq!(TCGETS, 0x5401);
        assert_eq!(TCSETS, 0x5402);
        assert_eq!(TCSETSW, 0x5403);
        assert_eq!(TCSETSF, 0x5404);
        assert_eq!(TIOCGWINSZ, 0x5413);
        assert_eq!(TIOCGWINSZ as i32, rkos_sys::abi::TIOCGWINSZ as i32);
    }

    #[test]
    fn fallback_is_80x24() {
        let ws = WinSize::DEFAULT;
        assert_eq!((ws.cols, ws.rows), (80, 24));
    }
}
