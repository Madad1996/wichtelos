//! Linux-ABI syscalls for the terminal process: file I/O and directory walk.

use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;

use rkos_linux_abi::abi::NR;
use rkos_terminal::ramfs::FsError;

const AT_FDCWD: i64 = -100;
const O_RDONLY: u64 = 0;
const O_WRONLY: u64 = 1;
const O_CREAT: u64 = 0o100;
const O_TRUNC: u64 = 0o1000;
const AT_REMOVEDIR: u64 = 0x200;

unsafe fn syscall3(nr: u64, a0: u64, a1: u64, a2: u64) -> i64 {
    let ret: i64;
    unsafe {
        asm!("svc #0", in("x8") nr, inlateout("x0") a0 => ret, in("x1") a1, in("x2") a2, options(nostack));
    }
    ret
}

unsafe fn syscall6(nr: u64, a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> i64 {
    let ret: i64;
    unsafe {
        asm!("svc #0", in("x8") nr, inlateout("x0") a0 => ret, in("x1") a1, in("x2") a2, in("x3") a3, in("x4") a4, in("x5") a5, options(nostack));
    }
    ret
}

unsafe fn syscall4(nr: u64, a0: u64, a1: u64, a2: u64, a3: u64) -> i64 {
    let ret: i64;
    unsafe {
        asm!("svc #0", in("x8") nr, inlateout("x0") a0 => ret, in("x1") a1, in("x2") a2, in("x3") a3, options(nostack));
    }
    ret
}

fn c_path(path: &str, buffer: &mut [u8; 512]) -> Option<usize> {
    if path.len() + 1 > buffer.len() {
        return None;
    }
    buffer[..path.len()].copy_from_slice(path.as_bytes());
    buffer[path.len()] = 0;
    Some(path.len() + 1)
}

/// PID of this process (`getpid`), 0 if the syscall fails.
pub fn getpid() -> u32 {
    let pid = unsafe { syscall3(NR::getpid, 0, 0, 0) };
    if pid > 0 {
        pid as u32
    } else {
        0
    }
}

fn open(path: &str, flags: u64, mode: u64) -> Option<i32> {
    let mut buffer = [0u8; 512];
    let _len = c_path(path, &mut buffer)?;
    let ret = unsafe {
        syscall4(
            NR::openat,
            AT_FDCWD as u64,
            buffer.as_ptr() as u64,
            flags,
            mode,
        )
    };
    if ret < 0 {
        None
    } else {
        Some(ret as i32)
    }
}

fn close(fd: i32) {
    unsafe {
        syscall3(NR::close, fd as u64, 0, 0);
    }
}

fn read(fd: i32, buffer: &mut [u8]) -> i64 {
    unsafe {
        syscall3(
            NR::read,
            fd as u64,
            buffer.as_mut_ptr() as u64,
            buffer.len() as u64,
        )
    }
}

fn write(fd: i32, bytes: &[u8]) -> i64 {
    unsafe {
        syscall3(
            NR::write,
            fd as u64,
            bytes.as_ptr() as u64,
            bytes.len() as u64,
        )
    }
}

/// `(st_mode, st_size)` from `newfstatat` (AArch64 Linux `struct stat`).
pub fn stat(path: &str) -> Option<(u32, u64)> {
    let mut buffer = [0u8; 512];
    let _len = c_path(path, &mut buffer)?;
    let mut stat = [0u8; 256];
    let ret = unsafe {
        syscall4(
            NR::newfstatat,
            AT_FDCWD as u64,
            buffer.as_ptr() as u64,
            stat.as_mut_ptr() as u64,
            0,
        )
    };
    if ret < 0 {
        return None;
    }
    let mode = u32::from_le_bytes(stat[16..20].try_into().ok()?);
    let size = i64::from_le_bytes(stat[48..56].try_into().ok()?);
    Some((mode, size.max(0) as u64))
}

/// Upper bound for one `read_file` (matches the package manager's 32 MiB
/// package limit); the buffer grows with the actual file, not to this size.
pub const MAX_READ_BYTES: usize = 32 * 1024 * 1024;

pub fn read_file(path: &str) -> Option<Vec<u8>> {
    let fd = open(path, O_RDONLY, 0)?;
    let mut out = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = read(fd, &mut chunk);
        if n < 0 {
            close(fd);
            return None;
        }
        if n == 0 {
            break;
        }
        out.extend_from_slice(&chunk[..n as usize]);
        if out.len() > MAX_READ_BYTES {
            break;
        }
    }
    close(fd);
    Some(out)
}

/// Read at most `max` bytes from the start of `path`.
///
/// One `read(2)` loop into a `max`-sized buffer: tool discovery only needs the
/// ELF magic, so `/disk/bin/busybox` (~1.1 MiB) never lands in the shell's
/// bump heap on every `run`/`tools` lookup.
pub fn read_prefix(path: &str, max: usize) -> Option<Vec<u8>> {
    if max == 0 {
        return Some(Vec::new());
    }
    let fd = open(path, O_RDONLY, 0)?;
    let mut buffer = alloc::vec![0u8; max];
    let mut total = 0usize;
    while total < max {
        let n = read(fd, &mut buffer[total..]);
        if n < 0 {
            close(fd);
            return None;
        }
        if n == 0 {
            break;
        }
        total += n as usize;
    }
    close(fd);
    buffer.truncate(total);
    Some(buffer)
}

pub fn write_file(path: &str, data: &[u8]) -> Result<(), FsError> {
    let fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0o644).ok_or(FsError::NotFound)?;
    let mut written = 0;
    while written < data.len() {
        let n = write(fd, &data[written..]);
        if n <= 0 {
            close(fd);
            return Err(FsError::NotFound);
        }
        written += n as usize;
    }
    close(fd);
    Ok(())
}

pub fn mkdir(path: &str) -> Result<(), FsError> {
    let mut buffer = [0u8; 512];
    let _ = c_path(path, &mut buffer).ok_or(FsError::NotFound)?;
    let ret = unsafe { syscall3(NR::mkdirat, AT_FDCWD as u64, buffer.as_ptr() as u64, 0o755) };
    if ret < 0 {
        Err(FsError::NotFound)
    } else {
        Ok(())
    }
}

pub fn remove(path: &str) -> Result<(), FsError> {
    let mut buffer = [0u8; 512];
    let _ = c_path(path, &mut buffer).ok_or(FsError::NotFound)?;
    let flags = if stat(path).map_or(false, |(mode, _)| mode & 0o170000 == 0o040000) {
        AT_REMOVEDIR
    } else {
        0
    };
    let ret = unsafe {
        syscall4(
            NR::unlinkat,
            AT_FDCWD as u64,
            buffer.as_ptr() as u64,
            flags,
            0,
        )
    };
    if ret < 0 {
        Err(FsError::NotFound)
    } else {
        Ok(())
    }
}

/// `fsync` an open descriptor of `path` (file or directory).
pub fn sync(path: &str) -> Result<(), FsError> {
    let fd = open(path, O_RDONLY, 0).ok_or(FsError::NotFound)?;
    let ret = unsafe { syscall3(NR::fsync, fd as u64, 0, 0) };
    close(fd);
    if ret < 0 {
        Err(FsError::NotFound)
    } else {
        Ok(())
    }
}

pub fn touch(path: &str) -> Result<(), FsError> {
    let fd = open(path, O_WRONLY | O_CREAT, 0o644).ok_or(FsError::NotFound)?;
    close(fd);
    Ok(())
}

pub fn rename(from: &str, to: &str) -> Result<(), FsError> {
    let mut old = [0u8; 512];
    let mut new = [0u8; 512];
    let _ = c_path(from, &mut old).ok_or(FsError::InvalidPath)?;
    let _ = c_path(to, &mut new).ok_or(FsError::InvalidPath)?;
    let ret = unsafe {
        syscall4(
            NR::renameat,
            AT_FDCWD as u64,
            old.as_ptr() as u64,
            AT_FDCWD as u64,
            new.as_ptr() as u64,
        )
    };
    if ret < 0 {
        Err(FsError::NotFound)
    } else {
        Ok(())
    }
}

/// Read one directory via `getdents64`, returning base names.
pub fn list_dir(path: &str) -> Option<Vec<String>> {
    let fd = open(path, O_RDONLY, 0)?;
    let mut names = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let n = unsafe {
            syscall3(
                NR::getdents64,
                fd as u64,
                buffer.as_mut_ptr() as u64,
                buffer.len() as u64,
            )
        };
        if n <= 0 {
            break;
        }
        let mut offset = 0usize;
        let end = n as usize;
        while offset + 19 <= end {
            let record_len =
                u16::from_le_bytes(buffer[offset + 16..offset + 18].try_into().ok()?) as usize;
            if record_len < 19 || offset + record_len > end {
                break;
            }
            let name_start = offset + 19;
            let name_end = buffer[name_start..offset + record_len]
                .iter()
                .position(|byte| *byte == 0)
                .map(|index| name_start + index)
                .unwrap_or(offset + record_len);
            if let Ok(name) = core::str::from_utf8(&buffer[name_start..name_end]) {
                if name != "." && name != ".." {
                    names.push(String::from(name));
                }
            }
            offset += record_len;
        }
    }
    close(fd);
    Some(names)
}

/// Debug log to fd 2 (visible on the serial console).
pub fn log(text: &str) {
    unsafe {
        syscall3(NR::write, 2, text.as_ptr() as u64, text.len() as u64);
    }
}

/// Start `path` with `args` via clone(SIGCHLD)+execve; returns 0 after spawn.
pub fn spawn(path: &str, args: &[&str]) -> i32 {
    let mut path_buf = [0u8; 256];
    if path.len() + 1 > path_buf.len() {
        return -1;
    }
    path_buf[..path.len()].copy_from_slice(path.as_bytes());
    let mut strings: Vec<Vec<u8>> = Vec::new();
    strings.push(path_buf[..path.len() + 1].to_vec());
    for arg in args {
        let mut bytes = arg.as_bytes().to_vec();
        bytes.push(0);
        strings.push(bytes);
    }
    let mut argv: Vec<*const u8> = strings.iter().map(|bytes| bytes.as_ptr()).collect();
    argv.push(core::ptr::null());
    let envp = [b"PATH=/apps:/disk/bin\0".as_ptr(), core::ptr::null()];
    let child = unsafe { syscall6(NR::clone, 17, 0, 0, 0, 0, 0) };
    if child < 0 {
        return -1;
    }
    if child == 0 {
        unsafe {
            syscall3(
                NR::execve,
                strings[0].as_ptr() as u64,
                argv.as_ptr() as u64,
                envp.as_ptr() as u64,
            );
        }
        exit(127);
    }
    0
}

/// rkos extension: ICMP echo via the kernel network stack.
///
/// Returns the round-trip time in milliseconds, or the negative errno.
pub fn net_ping(ip: [u8; 4], timeout_ms: u64) -> Result<u64, i64> {
    let packed = u32::from_be_bytes(ip) as u64;
    let result = unsafe { syscall3(NR::rkos_net_ping, packed, timeout_ms, 0) };
    if result < 0 {
        Err(result)
    } else {
        Ok(result as u64)
    }
}

/// Linux `reboot(2)` magic numbers and command (asm-generic).
const LINUX_REBOOT_MAGIC1: u64 = 0xfee1dead;
const LINUX_REBOOT_MAGIC2: u64 = 672274793;
const LINUX_REBOOT_CMD_RESTART: u64 = 0x0123_4567;

/// Ask the kernel for a restart via `reboot(2)`.
///
/// Returns the negative errno when the syscall fails; a successful restart
/// never returns to the caller.
pub fn reboot() -> Result<(), i64> {
    let result = unsafe {
        syscall4(
            NR::reboot,
            LINUX_REBOOT_MAGIC1,
            LINUX_REBOOT_MAGIC2,
            LINUX_REBOOT_CMD_RESTART,
            0,
        )
    };
    if result < 0 {
        Err(result)
    } else {
        Ok(())
    }
}

/// Foreground process exit.
pub fn exit(code: i32) -> ! {
    unsafe {
        syscall3(NR::exit_group, code as u64, 0, 0);
    }
    loop {
        core::hint::spin_loop();
    }
}

/// Exit via `exit(2)` for `_start` paths without a runner.
pub fn halt() -> ! {
    loop {
        core::hint::spin_loop();
    }
}
