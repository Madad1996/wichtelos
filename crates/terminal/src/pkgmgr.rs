//! Adapter from the shell filesystem to [`rkos_pkg::manager::PackageFs`].
//!
//! The package manager lives in `rkos-pkg` and only talks to this trait; the
//! shell supplies an implementation over [`crate::fs::ShellFs`]. In the process
//! terminal that is the kernel VFS (`/disk` is a FAT32 mount), so the installed
//! files are the real files on the data disk and `sync` reaches `fsync(2)`.
//!
//! Errors are mapped to the small [`FsError`] set of the package manager; the
//! shell prints its own German messages on top of that.

use alloc::string::String;
use alloc::vec::Vec;

use rkos_pkg::manager::{FsError, PackageFs};

use crate::fs::ShellFs;

/// [`PackageFs`] over the shell's (platform) filesystem.
pub struct ShellPkgFs<'a> {
    fs: &'a mut ShellFs,
}

impl<'a> ShellPkgFs<'a> {
    pub fn new(fs: &'a mut ShellFs) -> Self {
        Self { fs }
    }
}

impl PackageFs for ShellPkgFs<'_> {
    fn exists(&mut self, path: &str) -> bool {
        self.fs.exists(path)
    }

    fn is_dir(&mut self, path: &str) -> bool {
        self.fs.is_dir(path)
    }

    fn file_size(&mut self, path: &str) -> Option<u64> {
        self.fs.size(path)
    }

    fn read(&mut self, path: &str) -> Result<Vec<u8>, FsError> {
        self.fs.read(path).ok_or(FsError::NotFound)
    }

    fn write(&mut self, path: &str, data: &[u8]) -> Result<(), FsError> {
        self.fs.write(path, data).map_err(map_error)
    }

    fn mkdir(&mut self, path: &str) -> Result<(), FsError> {
        self.fs.mkdir(path).map_err(map_error)
    }

    fn remove_file(&mut self, path: &str) -> Result<(), FsError> {
        self.fs.remove(path).map_err(map_error)
    }

    fn remove_dir(&mut self, path: &str) -> Result<(), FsError> {
        self.fs.remove(path).map_err(map_error)
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<(), FsError> {
        self.fs.rename(from, to).map_err(map_error)
    }

    fn list(&mut self, dir: &str) -> Result<Vec<String>, FsError> {
        Ok(self
            .fs
            .list(dir)
            .into_iter()
            .map(|entry| entry.name)
            .collect())
    }

    fn sync(&mut self, path: &str) -> Result<(), FsError> {
        self.fs.sync(path).map_err(map_error)
    }
}

fn map_error(error: crate::ramfs::FsError) -> FsError {
    match error {
        crate::ramfs::FsError::NotFound => FsError::NotFound,
        crate::ramfs::FsError::Exists => FsError::Exists,
        crate::ramfs::FsError::IsADirectory => FsError::IsDirectory,
        crate::ramfs::FsError::NotADirectory => FsError::NotADirectory,
        crate::ramfs::FsError::NoSpace => FsError::NoSpace,
        crate::ramfs::FsError::IsRoot => FsError::Unsupported,
        crate::ramfs::FsError::InvalidPath => FsError::Unsupported,
    }
}
