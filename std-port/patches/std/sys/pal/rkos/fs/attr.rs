//! File metadata types of the rkos PAL (`FileAttr`, `FilePermissions`,
//! `FileType`, `FileTimes`).

use core::hash::{Hash, Hasher};

use crate::fmt;
use crate::io;
use crate::sys::time::SystemTime;
use crate::sys::FromInner;

use super::consts::*;
use super::stat::Stat;

/// Metadata returned by `stat`/`lstat`/`fstat`.
#[derive(Clone, Copy, Debug)]
pub struct FileAttr {
    pub(super) stat: Stat,
}

impl FileAttr {
    pub fn size(&self) -> u64 {
        self.stat.size
    }

    pub fn perm(&self) -> FilePermissions {
        FilePermissions { mode: self.stat.mode }
    }

    pub fn file_type(&self) -> FileType {
        FileType { mode: self.stat.mode }
    }

    pub fn modified(&self) -> io::Result<SystemTime> {
        SystemTime::new(self.stat.mtime.0, self.stat.mtime.1)
    }

    pub fn accessed(&self) -> io::Result<SystemTime> {
        SystemTime::new(self.stat.atime.0, self.stat.atime.1)
    }

    pub fn created(&self) -> io::Result<SystemTime> {
        // rkos has no birth time; `st_ctime` is a status-change time, not a
        // creation time, so report "unsupported" like Linux without statx.
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "creation time is not available for the filesystem",
        ))
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct FilePermissions {
    pub(super) mode: u32,
}

impl FilePermissions {
    pub fn readonly(&self) -> bool {
        self.mode & 0o222 == 0
    }

    pub fn set_readonly(&mut self, readonly: bool) {
        if readonly {
            self.mode &= !0o222;
        } else {
            self.mode |= 0o222;
        }
    }

    pub fn mode(&self) -> u32 {
        self.mode
    }
}

impl FromInner<u32> for FilePermissions {
    fn from_inner(mode: u32) -> FilePermissions {
        FilePermissions { mode }
    }
}

impl fmt::Debug for FilePermissions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "FilePermissions({:#o})", self.mode)
    }
}

#[derive(Copy, Clone, Debug, Default)]
pub struct FileTimes {
    pub(super) accessed: Option<SystemTime>,
    pub(super) modified: Option<SystemTime>,
}

impl FileTimes {
    pub fn set_accessed(&mut self, t: SystemTime) {
        self.accessed = Some(t);
    }

    pub fn set_modified(&mut self, t: SystemTime) {
        self.modified = Some(t);
    }
}

#[derive(Copy, Clone, Eq)]
pub struct FileType {
    pub(super) mode: u32,
}

impl FileType {
    pub fn is_dir(&self) -> bool {
        self.is(S_IFDIR)
    }
    pub fn is_file(&self) -> bool {
        self.is(S_IFREG)
    }
    pub fn is_symlink(&self) -> bool {
        self.is(S_IFLNK)
    }
    pub fn is(&self, mode: u32) -> bool {
        self.masked() == mode
    }
    pub(super) fn masked(&self) -> u32 {
        self.mode & S_IFMT
    }
}

impl PartialEq for FileType {
    fn eq(&self, other: &Self) -> bool {
        self.masked() == other.masked()
    }
}

impl Hash for FileType {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.masked().hash(state);
    }
}

impl fmt::Debug for FileType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let masked = self.masked();
        let kind = if masked == S_IFDIR {
            "dir"
        } else if masked == S_IFREG {
            "file"
        } else if masked == S_IFLNK {
            "symlink"
        } else if masked == S_IFCHR {
            "char"
        } else if masked == S_IFBLK {
            "block"
        } else if masked == S_IFIFO {
            "fifo"
        } else if masked == S_IFSOCK {
            "socket"
        } else {
            "unknown"
        };
        f.debug_struct("FileType").field("kind", &kind).finish()
    }
}
