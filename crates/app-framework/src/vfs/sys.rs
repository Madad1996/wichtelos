//! Linux-ABI VFS syscalls for the framework.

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

fn lseek(fd: i32, offset: u64, whence: u64) -> i64 {
    unsafe { syscall3(NR::lseek, fd as u64, offset, whence) }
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

/// Read a whole file into a `Vec`.
///
/// The length comes from `lseek(fd, 0, SEEK_END)`: the package layers do not
/// always fill in `st_size`, and `lseek` is authoritative there (see
/// [`File::open`]). Knowing the size up front matters because app heaps are
/// bump allocators without `free`: growing a `Vec` 4 KiB at a time keeps every
/// intermediate buffer alive, so a 1 MiB ROM would transiently allocate ~2 MiB
/// and OOM. With the exact reservation the file fits once.
///
/// `None` on I/O errors, files above the 4 MiB safety cap and allocation
/// failure - this never panics on OOM.
pub fn read_file(path: &str) -> Option<Vec<u8>> {
    const MAX_FILE: usize = 4 * 1024 * 1024;
    let fd = open(path, O_RDONLY, 0)?;
    let mut out = Vec::new();
    // `st_size` is not reliable for every package layer; `lseek(SEEK_END)`
    // is (see `File::open`).
    let end = lseek(fd, 0, 2);
    if end > 0 {
        let size = match usize::try_from(end) {
            Ok(size) if size <= MAX_FILE => size,
            _ => {
                close(fd);
                return None;
            }
        };
        if out.try_reserve_exact(size).is_err() {
            close(fd);
            return None;
        }
        let _ = lseek(fd, 0, 0);
    }
    // Keep the chunk out of the stack frame: a backend that ever overruns
    // the 4 KiB read buffer must not be able to clobber the fd local.
    let mut chunk = alloc::vec![0u8; 4096];
    loop {
        let n = read(fd, &mut chunk);
        if n < 0 {
            rkos_log::logln!("app: read_file {} fd={} read failed at {}: {}", path, fd, out.len(), n);
            close(fd);
            return None;
        }
        if n == 0 {
            break;
        }
        let n = n as usize;
        if out.len().saturating_add(n) > MAX_FILE {
            close(fd);
            return None;
        }
        if out.try_reserve(n).is_err() {
            close(fd);
            return None;
        }
        out.extend_from_slice(&chunk[..n]);
    }
    close(fd);
    Some(out)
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
    // `EEXIST` means the directory is already there: callers use this as
    // "ensure directory", so an existing one is success, not an error.
    const EEXIST: i64 = -17;
    let mut buffer = [0u8; 512];
    let _ = c_path(path, &mut buffer).ok_or(FsError::NotFound)?;
    let ret = unsafe { syscall3(NR::mkdirat, AT_FDCWD as u64, buffer.as_ptr() as u64, 0o755) };
    if ret < 0 && ret != EEXIST {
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

/// A read-only file with random access (`openat` + `lseek` + `read`).
///
/// Used by asset-heavy apps (the Doom WAD is 28 MB and is streamed lump by
/// lump instead of being loaded into the small bump heap).
pub struct File {
    fd: i32,
    len: u64,
}

impl File {
    pub fn open(path: &str) -> Option<Self> {
        let fd = open(path, O_RDONLY, 0)?;
        let (_, mut len) = stat(path).unwrap_or((0, 0));
        if len == 0 {
            // Some read-only package layers report st_size 0 for large files;
            // lseek(SEEK_END) is authoritative.
            let end = lseek(fd, 0, 2);
            if end > 0 {
                len = end as u64;
                let _ = lseek(fd, 0, 0);
            }
        }
        Some(Self { fd, len })
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Read exactly `buf.len()` bytes at `offset`; short reads fail.
    pub fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> bool {
        if lseek(self.fd, offset, 0) < 0 {
            return false;
        }
        let mut done = 0usize;
        while done < buf.len() {
            let n = read(self.fd, &mut buf[done..]);
            if n <= 0 {
                return false;
            }
            done += n as usize;
        }
        true
    }
}

impl Drop for File {
    fn drop(&mut self) {
        close(self.fd);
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
