//! `Dir`, `ReadDir` and `DirEntry`: directory handles and `getdents64`
//! iteration (`openat` + `*at` syscalls, no libc `DIR*`).

use crate::ffi::{CStr, CString, OsStr, OsString};
use crate::fmt;
use crate::io;
use crate::path::{Path, PathBuf};
use crate::sync::Arc;
use crate::sys::helpers::run_path_with_cstr;

use rkos_sys::fs as sysfs;

use super::attr::{FileAttr, FileType};
use super::consts::*;
use super::dirent;
use super::errno::cvt;
use super::file::{File, RawFd};
use super::open_options::OpenOptions;
use super::ops;

pub struct Dir(pub(super) RawFd);

impl Dir {
    pub fn open(path: &Path, opts: &OpenOptions) -> io::Result<Self> {
        run_path_with_cstr(path, &|path| Self::open_c(path, opts))
    }

    pub fn open_for_traversal(path: &Path) -> io::Result<Self> {
        run_path_with_cstr(path, &|path| {
            let flags = O_RDONLY | O_DIRECTORY | O_CLOEXEC;
            let fd = cvt(sysfs::openat(AT_FDCWD, path, flags, 0))?;
            Ok(Self(fd))
        })
    }

    pub fn duplicate(&self) -> io::Result<Self> {
        cvt(sysfs::dup(self.fd())).map(Self)
    }

    pub fn open_file(&self, path: &Path, opts: &OpenOptions) -> io::Result<File> {
        run_path_with_cstr(path, &|path| self.open_file_c(path, opts, 0)).map(File::from_raw)
    }

    pub fn open_dir(&self, path: &Path, opts: &OpenOptions) -> io::Result<Self> {
        run_path_with_cstr(path, &|path| self.open_dir_c(path, opts))
    }

    pub fn create_dir(&self, path: &Path) -> io::Result<()> {
        run_path_with_cstr(path, &|path| cvt(sysfs::mkdirat(self.fd(), path, 0o777)))
    }

    pub fn remove_file(&self, path: &Path) -> io::Result<()> {
        run_path_with_cstr(path, &|path| cvt(sysfs::unlinkat(self.fd(), path, 0)))
    }

    pub fn remove_dir(&self, path: &Path) -> io::Result<()> {
        run_path_with_cstr(path, &|path| cvt(sysfs::unlinkat(self.fd(), path, AT_REMOVEDIR)))
    }

    pub fn rename(&self, from: &Path, to_dir: &Self, to: &Path) -> io::Result<()> {
        run_path_with_cstr(from, &|from| {
            run_path_with_cstr(to, &|to| {
                cvt(sysfs::renameat(self.fd(), from, to_dir.fd(), to))
            })
        })
    }

    pub fn metadata(&self, path: &Path) -> io::Result<FileAttr> {
        ops::stat_at(self.fd(), path, true)
    }

    pub fn symlink_metadata(&self, path: &Path) -> io::Result<FileAttr> {
        ops::stat_at(self.fd(), path, false)
    }

    pub fn self_metadata(&self) -> io::Result<FileAttr> {
        let mut buf = [0u8; 256];
        cvt(sysfs::fstat(self.fd(), buf.as_mut_ptr()))?;
        super::stat::decode(&buf)
            .map(|stat| FileAttr { stat })
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "short stat buffer"))
    }

    pub(crate) fn fd(&self) -> RawFd {
        self.0
    }

    fn open_c(path: &CStr, opts: &OpenOptions) -> io::Result<Self> {
        let flags = opts.open_flags()? | O_DIRECTORY;
        cvt(sysfs::openat(AT_FDCWD, path, flags, opts.mode)).map(Self)
    }

    fn open_dir_c(&self, path: &CStr, opts: &OpenOptions) -> io::Result<Self> {
        self.open_file_c(path, opts, O_DIRECTORY).map(Self)
    }

    /// Open relative to this directory; returns an `OwnedFd` (converted to the
    /// right wrapper by the caller).
    fn open_file_c(&self, path: &CStr, opts: &OpenOptions, extra_flags: u32) -> io::Result<RawFd> {
        let flags = opts.open_flags()? | extra_flags;
        cvt(sysfs::openat(self.fd(), path, flags, opts.mode))
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = sysfs::close(self.0);
    }
}

impl fmt::Debug for Dir {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dir").field("fd", &self.fd()).finish()
    }
}

// The dispatch layer implements `AsFd`/`FromRawFd` for `std::fs::Dir` by
// reaching into `Dir.0`; those impls live in `std/os/fd/owned.rs` (same
// module as the type) and are covered by `IntoRawFd` above.

pub struct DirBuilder {
    mode: u32,
}

impl DirBuilder {
    pub fn new() -> DirBuilder {
        DirBuilder { mode: 0o777 }
    }

    pub fn mkdir(&self, p: &Path) -> io::Result<()> {
        run_path_with_cstr(p, &|p| cvt(sysfs::mkdirat(AT_FDCWD, p, self.mode)))
    }

    pub fn set_mode(&mut self, mode: u32) {
        self.mode = mode;
    }
}

impl fmt::Debug for DirBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DirBuilder").field("mode", &self.mode).finish()
    }
}

struct InnerReadDir {
    dir: Dir,
    root: PathBuf,
}

pub struct ReadDir {
    inner: Arc<InnerReadDir>,
    buf: Vec<u8>,
    filled: usize,
    pos: usize,
    end: bool,
}

impl ReadDir {
    pub(super) fn new(dir: Dir, root: PathBuf) -> Self {
        Self { inner: Arc::new(InnerReadDir { dir, root }), buf: vec![0; 4096], filled: 0, pos: 0, end: false }
    }

    /// A new handle for the directory this `ReadDir` is reading.
    ///
    /// Reopened by path (the kernel has no race-free `dirfd`/`openat(".")`
    /// handle duplication yet); the iterator itself keeps its own descriptor.
    pub fn dir(&self) -> io::Result<Dir> {
        let mut options = OpenOptions::new();
        options.read(true);
        Dir::open(&self.inner.root, &options)
    }

    fn refill(&mut self) -> io::Result<bool> {
        if self.end {
            return Ok(false);
        }
        let n = cvt(sysfs::getdents64(self.inner.dir.fd(), &mut self.buf))?;
        if n == 0 {
            self.end = true;
            self.filled = 0;
            self.pos = 0;
            return Ok(false);
        }
        self.filled = n;
        self.pos = 0;
        Ok(true)
    }
}

impl Iterator for ReadDir {
    type Item = io::Result<DirEntry>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.pos < self.filled {
                match dirent::parse(&self.buf[..self.filled], self.pos) {
                    Some((record, next)) => {
                        self.pos = next;
                        if dirent::is_dot(record.name) {
                            continue;
                        }
                        return Some(Ok(DirEntry {
                            dir: Arc::clone(&self.inner),
                            name: CString::new(record.name).ok()?,
                            ino: record.ino,
                            dtype: record.dtype,
                        }));
                    }
                    None => {
                        // Malformed/truncated tail: drop it and refill.
                        self.pos = self.filled;
                    }
                }
            }
            match self.refill() {
                Ok(true) => continue,
                Ok(false) => return None,
                Err(error) => {
                    self.end = true;
                    return Some(Err(error));
                }
            }
        }
    }
}

impl fmt::Debug for ReadDir {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadDir").field("path", &self.inner.root).finish()
    }
}

pub struct DirEntry {
    dir: Arc<InnerReadDir>,
    name: CString,
    ino: u64,
    dtype: u8,
}

impl DirEntry {
    pub fn path(&self) -> PathBuf {
        self.dir.root.join(self.file_name_os_str())
    }

    pub fn file_name(&self) -> OsString {
        self.file_name_os_str().to_os_string()
    }

    pub fn file_name_os_str(&self) -> &OsStr {
        unsafe { OsStr::from_encoded_bytes_unchecked(self.name.as_bytes()) }
    }

    pub fn metadata(&self) -> io::Result<FileAttr> {
        ops::stat_at(
            self.dir.dir.fd(),
            Path::new(self.file_name_os_str()),
            false,
        )
    }

    pub fn file_type(&self) -> io::Result<FileType> {
        let mode = match self.dtype {
            DT_CHR => S_IFCHR,
            DT_FIFO => S_IFIFO,
            DT_LNK => S_IFLNK,
            DT_REG => S_IFREG,
            DT_SOCK => S_IFSOCK,
            DT_DIR => S_IFDIR,
            DT_BLK => S_IFBLK,
            _ => return self.metadata().map(|attr| attr.file_type()),
        };
        Ok(FileType { mode })
    }

    pub fn ino(&self) -> u64 {
        self.ino
    }
}

impl fmt::Debug for DirEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DirEntry")
            .field("name", &self.file_name_os_str())
            .field("ino", &self.ino)
            .finish()
    }
}

