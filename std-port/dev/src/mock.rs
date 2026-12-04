//! Host implementation of the `rkos-sys` mock dispatcher.
//!
//! The mock is a thin pass-through to the host filesystem (so the PAL can be
//! tested against real files/directories/symlinks) plus a virtual descriptor
//! table that turns Linux `getdents64`/`newfstatat` calls into the byte
//! layouts the PAL parses. It is only compiled on the host (`x86_64`), never
//! inside the AArch64 std build.

use std::collections::BTreeMap;
use std::ffi::{CStr, OsStr};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use rkos_sys::nr;
use rkos_sys::syscall::mock;

use crate::sys::pal::rkos::fs::consts::*;

/// Install the host handler. Idempotent.
pub fn install() {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        *state() = State::default();
        mock::set(handler);
    });
}

struct State {
    fds: BTreeMap<i32, Fd>,
    next_fd: i32,
    cwd: PathBuf,
    dirs: BTreeMap<i32, DirState>,
}

impl Default for State {
    fn default() -> Self {
        Self { fds: BTreeMap::new(), next_fd: 3, cwd: PathBuf::from("/"), dirs: BTreeMap::new() }
    }
}

impl State {
    fn alloc(&mut self, fd: Fd) -> i32 {
        let n = self.next_fd;
        self.next_fd += 1;
        self.fds.insert(n, fd);
        n
    }

    fn resolve(&self, ptr: usize) -> Option<PathBuf> {
        let c = cstr(ptr)?;
        let raw = Path::new(OsStr::from_bytes(c.to_bytes()));
        Some(if raw.is_absolute() { raw.to_path_buf() } else { self.cwd.join(raw) })
    }

    fn resolve_at(&self, dirfd: i32, ptr: usize) -> Option<PathBuf> {
        let c = cstr(ptr)?;
        let raw = Path::new(OsStr::from_bytes(c.to_bytes()));
        if raw.is_absolute() {
            return Some(raw.to_path_buf());
        }
        let base = match self.fds.get(&dirfd) {
            Some(Fd::Dir { path, .. }) => path.clone(),
            _ => self.cwd.clone(),
        };
        Some(base.join(raw))
    }
}

enum Fd {
    File(File),
    Dir { file: File, path: PathBuf },
}

struct DirState {
    entries: Vec<u8>,
    pos: usize,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();

fn state() -> MutexGuard<'static, State> {
    STATE.get_or_init(|| Mutex::new(State::default())).lock().unwrap()
}

fn errno(e: &std::io::Error) -> i64 {
    -(e.raw_os_error().unwrap_or(EIO) as i64)
}

fn cstr(ptr: usize) -> Option<&'static CStr> {
    if ptr == 0 {
        return None;
    }
    // SAFETY: the PAL owns the CString for the duration of the syscall.
    Some(unsafe { CStr::from_ptr(ptr as *const std::ffi::c_char) })
}

fn write_stat(meta: &std::fs::Metadata, out: *mut u8) -> i64 {
    if out.is_null() {
        return -(EFAULT as i64);
    }
    let mut buf = [0u8; 256];
    let put = |buf: &mut [u8; 256], off: usize, bytes: &[u8]| {
        buf[off..off + bytes.len()].copy_from_slice(bytes);
    };
    put(&mut buf, 0, &meta.dev().to_le_bytes());
    put(&mut buf, 8, &meta.ino().to_le_bytes());
    put(&mut buf, 16, &meta.mode().to_le_bytes());
    put(&mut buf, 20, &meta.nlink().to_le_bytes());
    put(&mut buf, 24, &meta.uid().to_le_bytes());
    put(&mut buf, 28, &meta.gid().to_le_bytes());
    put(&mut buf, 32, &meta.rdev().to_le_bytes());
    put(&mut buf, 48, &(meta.size() as i64).to_le_bytes());
    put(&mut buf, 56, &4096u32.to_le_bytes());
    put(&mut buf, 64, &((meta.size() / 512) as i64).to_le_bytes());
    put(&mut buf, 72, &meta.atime().to_le_bytes());
    put(&mut buf, 80, &meta.atime_nsec().to_le_bytes());
    put(&mut buf, 88, &meta.mtime().to_le_bytes());
    put(&mut buf, 96, &meta.mtime_nsec().to_le_bytes());
    put(&mut buf, 104, &meta.ctime().to_le_bytes());
    put(&mut buf, 112, &meta.ctime_nsec().to_le_bytes());
    // SAFETY: the caller provided a 256-byte stat buffer.
    unsafe {
        std::ptr::copy_nonoverlapping(buf.as_ptr(), out, buf.len());
    }
    0
}

fn dirent_record(ino: u64, off: i64, dtype: u8, name: &[u8]) -> Vec<u8> {
    let reclen = (19 + name.len() + 1 + 7) & !7;
    let mut rec = vec![0u8; reclen];
    rec[0..8].copy_from_slice(&ino.to_le_bytes());
    rec[8..16].copy_from_slice(&off.to_le_bytes());
    rec[16..18].copy_from_slice(&(reclen as u16).to_le_bytes());
    rec[18] = dtype;
    rec[19..19 + name.len()].copy_from_slice(name);
    rec
}

fn dtype_of(meta: &std::fs::Metadata) -> u8 {
    let ft = meta.file_type();
    if ft.is_dir() {
        DT_DIR
    } else if ft.is_symlink() {
        DT_LNK
    } else if ft.is_file() {
        DT_REG
    } else {
        DT_UNKNOWN
    }
}

fn dir_snapshot(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut entries = Vec::new();
    let meta = std::fs::metadata(path)?;
    entries.extend_from_slice(&dirent_record(meta.ino(), 1, DT_DIR, b"."));
    entries.extend_from_slice(&dirent_record(0, 2, DT_DIR, b".."));
    for (index, entry) in std::fs::read_dir(path)?.enumerate() {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.as_bytes();
        let (ino, dtype) = match entry.metadata() {
            Ok(m) => (m.ino(), dtype_of(&m)),
            Err(_) => (0, DT_UNKNOWN),
        };
        entries.extend_from_slice(&dirent_record(ino, index as i64 + 3, dtype, name));
    }
    Ok(entries)
}

fn handler(nr: usize, args: [usize; 6]) -> i64 {
    let mut s = state();
    match nr {
        nr::OPENAT => {
            let dirfd = args[0] as i32;
            let Some(path) = (if dirfd == AT_FDCWD { s.resolve(args[1]) } else { s.resolve_at(dirfd, args[1]) }) else { return -(EFAULT as i64) };
            let flags = args[2] as u32;
            let mode = args[3] as u32;
            if path.as_os_str().as_bytes().contains(&0) {
                return -(EINVAL as i64);
            }
            let mut opts = OpenOptions::new();
            match flags & O_ACCMODE {
                O_RDONLY => {
                    opts.read(true);
                }
                O_WRONLY => {
                    opts.write(true);
                }
                O_RDWR => {
                    opts.read(true).write(true);
                }
                _ => return -(EINVAL as i64),
            }
            if flags & O_CREAT != 0 {
                opts.create(true);
            }
            if flags & O_EXCL != 0 {
                opts.create_new(true);
            }
            if flags & O_TRUNC != 0 {
                opts.truncate(true);
            }
            if flags & O_APPEND != 0 {
                opts.append(true);
            }
            if flags & O_CREAT != 0 {
                opts.mode(mode & 0o7777);
            }
            match opts.open(&path) {
                Ok(file) => {
                    let is_dir = file.metadata().map(|m| m.is_dir()).unwrap_or(false);
                    if flags & O_DIRECTORY != 0 && !is_dir {
                        return -(ENOTDIR as i64);
                    }
                    if is_dir {
                        match dir_snapshot(&path) {
                            Ok(entries) => {
                                let n = s.alloc(Fd::Dir { file, path: path.clone() });
                                s.dirs.insert(n, DirState { entries, pos: 0 });
                                n as i64
                            }
                            Err(e) => errno(&e),
                        }
                    } else {
                        s.alloc(Fd::File(file)) as i64
                    }
                }
                Err(e) => errno(&e),
            }
        }
        nr::READ => {
            let fd = args[0] as i32;
            let ptr = args[1] as *mut u8;
            let len = args[2];
            match s.fds.get_mut(&fd) {
                Some(Fd::File(f)) => {
                    // SAFETY: the caller allocated `len` writable bytes.
                    let buf = unsafe { std::slice::from_raw_parts_mut(ptr, len) };
                    match f.read(buf) {
                        Ok(n) => n as i64,
                        Err(e) => errno(&e),
                    }
                }
                Some(Fd::Dir { .. }) => -(EISDIR as i64),
                None => -(EBADF as i64),
            }
        }
        nr::WRITE => {
            let fd = args[0] as i32;
            let ptr = args[1] as *const u8;
            let len = args[2];
            match s.fds.get_mut(&fd) {
                Some(Fd::File(f)) => {
                    // SAFETY: the caller provided `len` readable bytes.
                    let buf = unsafe { std::slice::from_raw_parts(ptr, len) };
                    match f.write(buf) {
                        Ok(n) => n as i64,
                        Err(e) => errno(&e),
                    }
                }
                Some(Fd::Dir { .. }) => -(EISDIR as i64),
                None => -(EBADF as i64),
            }
        }
        nr::CLOSE => {
            let fd = args[0] as i32;
            s.dirs.remove(&fd);
            if s.fds.remove(&fd).is_some() {
                0
            } else {
                -(EBADF as i64)
            }
        }
        nr::LSEEK => {
            let fd = args[0] as i32;
            let off = args[1] as i64;
            let whence = args[2] as u32;
            match s.fds.get_mut(&fd) {
                Some(Fd::File(f)) => {
                    let pos = match whence {
                        SEEK_SET => SeekFrom::Start(off as u64),
                        SEEK_CUR => SeekFrom::Current(off),
                        SEEK_END => SeekFrom::End(off),
                        _ => return -(EINVAL as i64),
                    };
                    match f.seek(pos) {
                        Ok(n) => n as i64,
                        Err(e) => errno(&e),
                    }
                }
                Some(Fd::Dir { .. }) => -(EISDIR as i64),
                None => -(EBADF as i64),
            }
        }
        nr::FSYNC | nr::FDATASYNC => {
            let fd = args[0] as i32;
            match s.fds.get(&fd) {
                Some(Fd::File(f)) => match f.sync_all() {
                    Ok(()) => 0,
                    Err(e) => errno(&e),
                },
                Some(Fd::Dir { .. }) => 0,
                None => -(EBADF as i64),
            }
        }
        nr::FTRUNCATE => {
            let fd = args[0] as i32;
            match s.fds.get(&fd) {
                Some(Fd::File(f)) => match f.set_len(args[1] as u64) {
                    Ok(()) => 0,
                    Err(e) => errno(&e),
                },
                _ => -(EBADF as i64),
            }
        }
        nr::FSTAT => {
            let fd = args[0] as i32;
            match s.fds.get(&fd) {
                Some(Fd::File(f)) | Some(Fd::Dir { file: f, .. }) => match f.metadata() {
                    Ok(m) => write_stat(&m, args[1] as *mut u8),
                    Err(e) => errno(&e),
                },
                None => -(EBADF as i64),
            }
        }
        nr::NEWFSTATAT => {
            let dirfd = args[0] as i32;
            let flags = args[3] as u32;
            let meta = if flags & AT_EMPTY_PATH != 0 {
                match s.fds.get(&dirfd) {
                    Some(Fd::File(f)) | Some(Fd::Dir { file: f, .. }) => f.metadata(),
                    None => return -(EBADF as i64),
                }
            } else {
                let dirfd2 = args[0] as i32;
                let Some(path) = (if dirfd2 == AT_FDCWD { s.resolve(args[1]) } else { s.resolve_at(dirfd2, args[1]) }) else { return -(EFAULT as i64) };
                if flags & AT_SYMLINK_NOFOLLOW != 0 {
                    std::fs::symlink_metadata(&path)
                } else {
                    std::fs::metadata(&path)
                }
            };
            match meta {
                Ok(m) => write_stat(&m, args[2] as *mut u8),
                Err(e) => errno(&e),
            }
        }
        nr::GETDENTS64 => {
            let fd = args[0] as i32;
            let ptr = args[1] as *mut u8;
            let len = args[2];
            // SAFETY: the caller allocated `len` writable bytes.
            let out = unsafe { std::slice::from_raw_parts_mut(ptr, len) };
            let Some(dir) = s.dirs.get_mut(&fd) else { return -(ENOTDIR as i64) };
            let mut written = 0usize;
            while dir.pos + 19 <= dir.entries.len() {
                let start = dir.pos;
                let reclen =
                    u16::from_le_bytes([dir.entries[start + 16], dir.entries[start + 17]]) as usize;
                if reclen < 19 || start + reclen > dir.entries.len() {
                    break;
                }
                if written + reclen > out.len() {
                    if written == 0 {
                        return -(EINVAL as i64);
                    }
                    break;
                }
                out[written..written + reclen]
                    .copy_from_slice(&dir.entries[start..start + reclen]);
                written += reclen;
                dir.pos += reclen;
            }
            written as i64
        }
        nr::MKDIRAT => {
            let dirfd = args[0] as i32;
            let Some(path) = (if dirfd == AT_FDCWD { s.resolve(args[1]) } else { s.resolve_at(dirfd, args[1]) }) else { return -(EFAULT as i64) };
            match std::fs::create_dir(&path) {
                Ok(()) => 0,
                Err(e) => errno(&e),
            }
        }
        nr::UNLINKAT => {
            let dirfd = args[0] as i32;
            let Some(path) = (if dirfd == AT_FDCWD { s.resolve(args[1]) } else { s.resolve_at(dirfd, args[1]) }) else { return -(EFAULT as i64) };
            let r = if args[2] as u32 & AT_REMOVEDIR != 0 {
                std::fs::remove_dir(&path)
            } else {
                std::fs::remove_file(&path)
            };
            match r {
                Ok(()) => 0,
                Err(e) => errno(&e),
            }
        }
        nr::RENAMEAT | 276 /* renameat2 */ => {
            let Some(old) = s.resolve(args[1]) else { return -(EFAULT as i64) };
            let Some(new) = s.resolve(args[3]) else { return -(EFAULT as i64) };
            if nr == 276 {
                let flags = args[4] as u32;
                if flags & RENAME_NOREPLACE != 0 && new.exists() {
                    return -(EEXIST as i64);
                }
            }
            match std::fs::rename(&old, &new) {
                Ok(()) => 0,
                Err(e) => errno(&e),
            }
        }
        nr::READLINKAT => {
            let dirfd = args[0] as i32;
            let Some(path) = (if dirfd == AT_FDCWD { s.resolve(args[1]) } else { s.resolve_at(dirfd, args[1]) }) else { return -(EFAULT as i64) };
            let ptr = args[2] as *mut u8;
            let len = args[3];
            match std::fs::read_link(&path) {
                Ok(target) => {
                    let bytes = target.as_os_str().as_bytes();
                    let n = bytes.len().min(len);
                    // SAFETY: the caller allocated `len` writable bytes.
                    unsafe {
                        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, n);
                    }
                    n as i64
                }
                Err(e) => errno(&e),
            }
        }
        nr::SYMLINKAT => {
            let Some(target) = cstr(args[0]) else { return -(EFAULT as i64) };
            let Some(link) = s.resolve(args[2]) else { return -(EFAULT as i64) };
            let target = Path::new(OsStr::from_bytes(target.to_bytes()));
            match std::os::unix::fs::symlink(target, &link) {
                Ok(()) => 0,
                Err(e) => errno(&e),
            }
        }
        nr::LINKAT => {
            let Some(old) = s.resolve(args[1]) else { return -(EFAULT as i64) };
            let Some(new) = s.resolve(args[3]) else { return -(EFAULT as i64) };
            match std::fs::hard_link(&old, &new) {
                Ok(()) => 0,
                Err(e) => errno(&e),
            }
        }
        nr::CHDIR => {
            let Some(path) = s.resolve(args[0]) else { return -(EFAULT as i64) };
            if !path.is_dir() {
                return -(ENOTDIR as i64);
            }
            s.cwd = path;
            0
        }
        nr::GETCWD => {
            let ptr = args[0] as *mut u8;
            let len = args[1];
            let bytes = s.cwd.as_os_str().as_bytes();
            if len < bytes.len() + 1 {
                return -(ERANGE as i64);
            }
            // SAFETY: the caller allocated `len` writable bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
                *ptr.add(bytes.len()) = 0;
            }
            (bytes.len() + 1) as i64
        }
        nr::IOCTL => 0,
        nr::FCHMOD => {
            let fd = args[0] as i32;
            match s.fds.get(&fd) {
                Some(Fd::File(f)) | Some(Fd::Dir { file: f, .. }) => {
                    match f.set_permissions(std::fs::Permissions::from_mode(args[1] as u32)) {
                        Ok(()) => 0,
                        Err(e) => errno(&e),
                    }
                }
                None => -(EBADF as i64),
            }
        }
        nr::FCHMODAT => {
            let Some(path) = s.resolve(args[1]) else { return -(EFAULT as i64) };
            match std::fs::set_permissions(&path, std::fs::Permissions::from_mode(args[2] as u32)) {
                Ok(()) => 0,
                Err(e) => errno(&e),
            }
        }
        nr::DUP => {
            let fd = args[0] as i32;
            match s.fds.get(&fd) {
                Some(Fd::File(f)) => match f.try_clone() {
                    Ok(f) => s.alloc(Fd::File(f)) as i64,
                    Err(e) => errno(&e),
                },
                Some(Fd::Dir { file: f, path: dirpath }) => match f.try_clone() {
                    Ok(f) => {
                        let entries = s.dirs.get(&fd).map(|d| d.entries.clone()).unwrap_or_default();
                        let dirpath = dirpath.clone();
                        let n = s.alloc(Fd::Dir { file: f, path: dirpath });
                        s.dirs.insert(n, DirState { entries, pos: 0 });
                        n as i64
                    }
                    Err(e) => errno(&e),
                },
                None => -(EBADF as i64),
            }
        }
        _ => -(ENOSYS as i64),
    }
}
