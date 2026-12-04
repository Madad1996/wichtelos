//! Support code for the terminal process: key mapping and a `Vfs`
//! implementation over the Linux-ABI syscalls.
#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;

use rkos_terminal::fs::Vfs;
use rkos_terminal::ramfs::{DirEntry, FsError};
use rkos_terminal::shell::{Exec, ExecError, PingError, RebootError};
use rkos_terminal::Key;

/// Linux keycodes -> terminal keys. `0x8000 | char` is the surface protocol's
/// direct-character extension used by `de.elf` for printable keys.
pub fn key_from_code(code: u16, mods: u8) -> Option<Key> {
    if code & 0x8000 != 0 {
        return match code {
            0x8003 => Some(Key::Interrupt),
            0x800c => Some(Key::CtrlL),
            0x800d => Some(Key::CtrlD),
            _ => char::from_u32((code & 0x7fff) as u32).map(Key::Char),
        };
    }
    if code == 46 && mods & 0x04 != 0 {
        return Some(Key::Interrupt);
    }
    if code == 38 && mods & 0x04 != 0 {
        return Some(Key::CtrlL);
    }
    Some(match code {
        1 => Key::Escape,
        28 => Key::Enter,
        14 => Key::Backspace,
        15 => Key::Tab,
        103 => Key::Up,
        108 => Key::Down,
        105 => Key::Left,
        106 => Key::Right,
        102 => Key::Home,
        107 => Key::End,
        104 => Key::PageUp,
        109 => Key::PageDown,
        111 => Key::Delete,
        57 => Key::Char(' '),
        // Unshifted US layout fallback for servers that send raw Linux codes.
        2 => Key::Char('1'),
        3 => Key::Char('2'),
        4 => Key::Char('3'),
        5 => Key::Char('4'),
        6 => Key::Char('5'),
        7 => Key::Char('6'),
        8 => Key::Char('7'),
        9 => Key::Char('8'),
        10 => Key::Char('9'),
        11 => Key::Char('0'),
        12 => Key::Char('-'),
        13 => Key::Char('='),
        16..=25 => Key::Char(*b"qwertyuiop".get((code - 16) as usize).unwrap_or(&b'?') as char),
        30..=38 => Key::Char(*b"asdfghjkl".get((code - 30) as usize).unwrap_or(&b'?') as char),
        44..=50 => Key::Char(*b"zxcvbnm".get((code - 44) as usize).unwrap_or(&b'?') as char),
        51 => Key::Char(','),
        52 => Key::Char('.'),
        98 => Key::Char('/'),
        39 => Key::Char(';'),
        40 => Key::Char('\''),
        41 => Key::Char('`'),
        43 => Key::Char('\\'),
        _ => return None,
    })
}

/// `Vfs` over the process VFS (`/`, `/apps`, `/disk`, ...).
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
#[derive(Clone, Copy)]
pub struct ProcessVfs;

#[cfg(all(target_arch = "aarch64", target_os = "none"))]
impl Vfs for ProcessVfs {
    // `newfstatat` is not implemented by the kernel yet, so fall back to the
    // implemented `openat`/`getdents64`/`read` paths for existence and type
    // checks. Without this, `run` reports ENOENT for every app even though
    // `ls` lists it.
    fn exists(&self, path: &str) -> bool {
        path == "/"
            || sys::stat(path).is_some()
            || sys::list_dir(path).is_some()
            || sys::read_file(path).is_some()
    }

    fn is_dir(&self, path: &str) -> bool {
        path == "/"
            || sys::stat(path).map_or(false, |(mode, _)| mode & 0o170000 == 0o040000)
            || (sys::stat(path).is_none()
                && sys::list_dir(path).is_some()
                && sys::read_file(path).is_none())
    }

    fn is_file(&self, path: &str) -> bool {
        sys::stat(path).map_or(false, |(mode, _)| mode & 0o170000 == 0o100000)
            || (sys::stat(path).is_none() && sys::read_file(path).is_some())
    }

    fn list(&self, dir: &str) -> Vec<DirEntry> {
        sys::list_dir(dir)
            .unwrap_or_default()
            .into_iter()
            .map(|name| {
                let path = if dir == "/" {
                    alloc::format!("/{name}")
                } else {
                    alloc::format!("{dir}/{name}")
                };
                let stat = sys::stat(&path);
                DirEntry {
                    is_dir: stat.map_or(false, |(mode, _)| mode & 0o170000 == 0o040000),
                    size: stat.map_or(0, |(_, size)| size),
                    inode: 0,
                    name,
                }
            })
            .collect()
    }

    fn read(&self, path: &str) -> Option<Vec<u8>> {
        sys::read_file(path)
    }

    fn read_prefix(&self, path: &str, max: usize) -> Option<Vec<u8>> {
        sys::read_prefix(path, max)
    }

    fn size(&self, path: &str) -> Option<u64> {
        sys::stat(path)
            .map(|(_, size)| size)
            .or_else(|| sys::read_file(path).map(|bytes| bytes.len() as u64))
    }

    fn write(&self, path: &str, data: &[u8]) -> Result<(), FsError> {
        sys::write_file(path, data).map_err(|_| FsError::NotFound)
    }

    fn touch(&self, path: &str) -> Result<(), FsError> {
        sys::touch(path).map_err(|_| FsError::NotFound)
    }

    fn mkdir(&self, path: &str) -> Result<(), FsError> {
        sys::mkdir(path).map_err(|_| FsError::NotFound)
    }

    fn remove(&self, path: &str) -> Result<(), FsError> {
        sys::remove(path).map_err(|_| FsError::NotFound)
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), FsError> {
        sys::rename(from, to).map_err(|_| FsError::NotFound)
    }

    fn sync(&self, path: &str) -> Result<(), FsError> {
        sys::sync(path)
    }
}

/// VFS syscall glue (only compiled for the bare-metal target).
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub mod sys;

/// Process launcher used by `run` (fork via clone + execve, no wait).
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub struct ProcessExec;
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub static PROCESS_EXEC: ProcessExec = ProcessExec;

#[cfg(all(target_arch = "aarch64", target_os = "none"))]
impl Exec for ProcessExec {
    fn run(&self, path: &str, args: &[&str]) -> Result<i32, ExecError> {
        let result = sys::spawn(path, args);
        if result < 0 {
            Err(ExecError::from_errno(result))
        } else {
            Ok(result)
        }
    }
}

/// `ShellContext::reboot` hook for the terminal process.
///
/// Calls `reboot(2)` with `LINUX_REBOOT_CMD_RESTART`; a failed syscall is
/// mapped to [`RebootError`] so the shell prints `reboot: …` instead of a
/// generic message.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub fn reboot() -> Result<(), RebootError> {
    match sys::reboot() {
        Ok(()) => Ok(()),
        Err(errno) => Err(RebootError::from_errno(errno as i32)),
    }
}

/// `ShellContext::ping` hook for the terminal process.
///
/// Calls the kernel's `rkos_net_ping` extension; returns the RTT in ms or the
/// reason the shell prints instead.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub fn ping(ip: [u8; 4], timeout_ms: u64) -> Result<u64, PingError> {
    match sys::net_ping(ip, timeout_ms) {
        Ok(rtt) => Ok(rtt),
        Err(errno) => Err(PingError::from_errno(errno as i32)),
    }
}

/// Host tests for the protocol key mapping.
pub fn decode_key(code: u16) -> Option<Key> {
    key_from_code(code, 0)
}

#[allow(dead_code)]
fn _keep(_: String) {}
