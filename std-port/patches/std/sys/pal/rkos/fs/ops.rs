//! Free functions of the rkos `fs` PAL (the `imp::` surface of
//! `std/sys/fs/mod.rs`).

use crate::ffi::{CStr, OsStr};
use crate::io;
use crate::path::{Component, Path, PathBuf};
use crate::sys::helpers::run_path_with_cstr;

use rkos_sys::fs as sysfs;
use rkos_sys::syscall;

use super::attr::{FileAttr, FilePermissions, FileTimes};
use super::consts::*;
use super::dir::{Dir, ReadDir};
use super::errno::{cvt, enosys, error};
use super::file::File;
use super::open_options::OpenOptions;
use super::stat as stat_parser;

fn decode_stat(buf: &[u8; 256]) -> io::Result<FileAttr> {
    stat_parser::decode(buf)
        .map(|stat| FileAttr { stat })
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "short stat buffer"))
}

fn stat_c(dirfd: i32, path: &CStr, follow: bool) -> io::Result<FileAttr> {
    let mut buf = [0u8; 256];
    let flags = if follow { 0 } else { AT_SYMLINK_NOFOLLOW };
    cvt(sysfs::newfstatat(dirfd, path, buf.as_mut_ptr(), flags))?;
    decode_stat(&buf)
}

pub(super) fn stat_at(dirfd: i32, path: &Path, follow: bool) -> io::Result<FileAttr> {
    run_path_with_cstr(path, &|path| stat_c(dirfd, path, follow))
}

fn path_stat(path: &Path, follow: bool) -> io::Result<FileAttr> {
    stat_at(AT_FDCWD, path, follow)
}

fn path_unlink(path: &Path) -> io::Result<()> {
    run_path_with_cstr(path, &|path| cvt(sysfs::unlinkat(AT_FDCWD, path, 0)))
}

fn path_rmdir(path: &Path) -> io::Result<()> {
    run_path_with_cstr(path, &|path| cvt(sysfs::unlinkat(AT_FDCWD, path, AT_REMOVEDIR)))
}

pub fn readdir(path: &Path) -> io::Result<ReadDir> {
    let dir = Dir::open_for_traversal(path)?;
    Ok(ReadDir::new(dir, path.to_path_buf()))
}

pub fn unlink(p: &Path) -> io::Result<()> {
    path_unlink(p)
}

pub fn rmdir(p: &Path) -> io::Result<()> {
    path_rmdir(p)
}

pub fn rename(old: &Path, new: &Path) -> io::Result<()> {
    run_path_with_cstr(old, &|old| {
        run_path_with_cstr(new, &|new| cvt(sysfs::renameat(AT_FDCWD, old, AT_FDCWD, new)))
    })
}

/// `renameat2(RENAME_NOREPLACE)`; returns `ENOSYS` until the kernel
/// dispatches syscall 276.
pub fn rename_noreplace(old: &Path, new: &Path) -> io::Result<()> {
    // `renameat2` is syscall 276; `rkos_sys` has no typed wrapper yet, and the
    // kernel does not dispatch it (ENOSYS). Send the correct five arguments so
    // the call works as soon as the kernel implements it.
    run_path_with_cstr(old, &|old| {
        run_path_with_cstr(new, &|new| {
            let ret = unsafe {
                syscall::syscall6(
                    276,
                    AT_FDCWD as i64 as usize,
                    old.as_ptr() as usize,
                    AT_FDCWD as i64 as usize,
                    new.as_ptr() as usize,
                    RENAME_NOREPLACE as usize,
                    0,
                )
            };
            cvt(syscall::cvt_unit(ret))
        })
    })
}

pub fn set_perm(p: &Path, perm: FilePermissions) -> io::Result<()> {
    run_path_with_cstr(p, &|p| cvt(sysfs::fchmodat(AT_FDCWD, p, perm.mode(), 0)))
}

pub fn set_perm_nofollow(p: &Path, perm: FilePermissions) -> io::Result<()> {
    // The kernel does not implement `fchmodat` at all yet; report ENOSYS
    // instead of silently following the link.
    run_path_with_cstr(p, &|p| {
        cvt(sysfs::fchmodat(AT_FDCWD, p, perm.mode(), AT_SYMLINK_NOFOLLOW))
    })
}

fn readlink_c(c_path: &CStr) -> io::Result<PathBuf> {
    let mut buf = vec![0u8; 256];
    loop {
        match sysfs::readlinkat(AT_FDCWD, c_path, &mut buf) {
            Ok(n) => {
                let bytes = &buf[..n];
                return Ok(PathBuf::from(unsafe {
                    OsStr::from_encoded_bytes_unchecked(bytes)
                }));
            }
            Err(errno) if errno.raw() == ERANGE && buf.len() < 65536 => {
                let len = buf.len() * 2;
                buf.resize(len, 0);
            }
            Err(errno) => return Err(error(errno)),
        }
    }
}

pub fn readlink(path: &Path) -> io::Result<PathBuf> {
    run_path_with_cstr(path, &readlink_c)
}

pub fn symlink(original: &Path, link: &Path) -> io::Result<()> {
    run_path_with_cstr(original, &|original| {
        run_path_with_cstr(link, &|link| cvt(sysfs::symlinkat(original, AT_FDCWD, link)))
    })
}

pub fn link(original: &Path, link: &Path) -> io::Result<()> {
    run_path_with_cstr(original, &|original| {
        run_path_with_cstr(link, &|link| {
            cvt(sysfs::linkat(AT_FDCWD, original, AT_FDCWD, link, 0))
        })
    })
}

pub fn stat(p: &Path) -> io::Result<FileAttr> {
    path_stat(p, true)
}

pub fn lstat(p: &Path) -> io::Result<FileAttr> {
    path_stat(p, false)
}

pub fn exists(path: &Path) -> io::Result<bool> {
    match path_stat(path, false) {
        Ok(_) => Ok(true),
        Err(err) if err.raw_os_error() == Some(ENOENT) => Ok(false),
        Err(err) => Err(err),
    }
}

pub fn set_times(_p: &Path, _times: FileTimes) -> io::Result<()> {
    // No `utimensat` in the kernel yet.
    Err(enosys())
}

pub fn set_times_nofollow(_p: &Path, _times: FileTimes) -> io::Result<()> {
    Err(enosys())
}

// Resolve `path` to an absolute path without `.`/`..`/symlinks.
///
/// rkos has no `realpath` syscall; the resolver walks each component with
/// `lstat` and splices symlink targets back into the work list (Linux
/// `MAXSYMLINKS` behaviour). Missing kernel syscalls surface as `ENOSYS`.
pub fn canonicalize(path: &Path) -> io::Result<PathBuf> {
    let input = path.to_path_buf();
    if input.as_os_str().is_empty() {
        return Err(error(rkos_sys::errno::Errno::ENOENT));
    }
    let absolute = if input.is_absolute() { input } else { current_dir()?.join(input) };
    resolve_lexical(absolute, 0)
}

fn resolve_lexical(input: PathBuf, depth: u32) -> io::Result<PathBuf> {
    if depth > 40 {
        return Err(error(rkos_sys::errno::Errno::from_raw(ELOOP)));
    }
    let mut components = Vec::new();
    for component in input.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => {}
            Component::CurDir => {}
            Component::ParentDir => components.push(OsStr::new("..")),
            Component::Normal(part) => components.push(part),
        }
    }

    let mut out = PathBuf::from("/");
    let mut index = 0;
    while index < components.len() {
        let part = components[index];
        index += 1;
        if part == OsStr::new("..") {
            out.pop();
            continue;
        }
        let candidate = out.join(part);
        let attr = path_stat(&candidate, false)?;
        if attr.file_type().is_symlink() {
            let target = run_path_with_cstr(&candidate, &readlink_c)?;
            let mut next = if target.is_absolute() { target } else { out.join(target) };
            for rest in &components[index..] {
                next.push(rest);
            }
            return resolve_lexical(next, depth + 1);
        }
        out = candidate;
    }
    Ok(out)
}

/// Read the kernel's current working directory.
pub fn current_dir() -> io::Result<PathBuf> {
    let mut buf = vec![0u8; 256];
    loop {
        match sysfs::getcwd(&mut buf) {
            Ok(n) => {
                let bytes = &buf[..n.saturating_sub(1)];
                return Ok(PathBuf::from(unsafe { OsStr::from_encoded_bytes_unchecked(bytes) }));
            }
            Err(errno) if errno.raw() == ERANGE && buf.len() < 65536 => {
                let len = buf.len() * 2;
                buf.resize(len, 0);
            }
            Err(errno) => return Err(error(errno)),
        }
    }
}

/// Change the current working directory.
pub fn set_current_dir(path: &Path) -> io::Result<()> {
    run_path_with_cstr(path, &|path| cvt(sysfs::chdir(path)))
}

/// `/tmp` is a RAM filesystem in the rkos VFS.
pub fn temp_dir() -> PathBuf {
    PathBuf::from("/tmp")
}

pub fn copy(from: &Path, to: &Path) -> io::Result<u64> {
    let mut read_options = OpenOptions::new();
    read_options.read(true);
    let mut reader = File::open(from, &read_options)?;
    let attr = reader.file_attr()?;
    if !attr.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the source path is neither a regular file nor a symlink to a regular file",
        ));
    }
    let mut write_options = OpenOptions::new();
    write_options.write(true);
    write_options.create(true);
    write_options.truncate(true);
    let writer = File::open(to, &write_options)?;
    let mut buf = [0u8; 8192];
    let mut written = 0u64;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let mut offset = 0;
        while offset < n {
            let n = writer.write(&buf[offset..n])?;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "failed to write whole buffer"));
            }
            offset += n;
            written += n as u64;
        }
    }
    writer.set_permissions(attr.perm())?;
    Ok(written)
}

pub fn remove_dir_all(path: &Path) -> io::Result<()> {
    let attr = path_stat(path, false)?;
    if attr.file_type().is_symlink() {
        return path_unlink(path);
    }
    remove_dir_all_recursive(path)
}

fn remove_dir_all_recursive(path: &Path) -> io::Result<()> {
    for entry in readdir(path)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_dir() && !file_type.is_symlink() {
            remove_dir_all_recursive(&entry.path())?;
        } else {
            path_unlink(&entry.path())?;
        }
    }
    path_rmdir(path)
}
